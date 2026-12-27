use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::rc::Rc;
use std::str::FromStr;

use libredox::{flag, Fd};
use redox_scheme::scheme::{IntoTag, Op, SchemeResponse, SchemeState, SchemeSync};
use redox_scheme::{CallerCtx, RequestKind, Response, SignalBehavior, Socket};
#[expect(clippy::single_component_path_imports)]
use smoltcp;
use smoltcp::iface::{
    Config, Interface as SmoltcpInterface, PollIngressSingleResult, PollResult,
};
use smoltcp::phy::Tracer;
use smoltcp::socket::AnySocket;
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpListenEndpoint, Ipv4Address,
};
use syscall::data::TimeSpec;
use syscall::{self, Error as SyscallError};

use self::icmp::IcmpScheme;
use self::ip::IpScheme;
use self::netcfg::NetCfgScheme;
use self::tcp::TcpScheme;
use self::udp::UdpScheme;
use crate::error::{Error, Result};
use crate::link::ethernet::EthernetLink;
use crate::link::loopback::LoopbackDevice;
use crate::link::{DeviceList, LinkDevice};
use crate::router::route_table::{RouteTable, Rule};
use crate::router::{DhcpDevice, Router};
use crate::scheme::smoltcp::iface::SocketSet as SmoltcpSocketSet;
use crate::scheme::socket::{Handle, SchemeSocket, SocketScheme};

mod icmp;
mod ip;
mod netcfg;
mod socket;
mod tcp;
mod udp;

type SocketSet = SmoltcpSocketSet<'static>;
type Interface = Rc<RefCell<SmoltcpInterface>>;

const MAX_DURATION: Duration = Duration::from_micros(u64::MAX);
const MIN_DURATION: Duration = Duration::from_micros(0);

fn getcfg(key: &str) -> Result<String> {
    let mut value = String::new();
    let mut file = File::open(format!("/etc/net/{key}"))?;
    file.read_to_string(&mut value)?;
    Ok(value.trim().to_string())
}

/// Link names, in the order adapters are found. netcfg has a node for each.
const LINK_NAMES: [&str; 4] = ["eth0", "eth1", "eth2", "eth3"];
/// How often to look for adapters that came or went (USB).
const ADAPTER_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// A network adapter (a `network.*` scheme) in use.
struct Adapter {
    scheme: String,
    link: &'static str,
}

/// Lists the `network.*` schemes in the namespace.
fn list_network_schemes(namespace: &Fd) -> libredox::error::Result<Vec<String>> {
    let root = namespace.openat("/scheme", flag::O_DIRECTORY | flag::O_CLOEXEC, 0)?;
    let dir = root.openat("", flag::O_DIRECTORY | flag::O_RDONLY | flag::O_CLOEXEC, 0)?;
    let mut names = Vec::new();
    let mut buf = [0u8; 4096];
    let mut opaque = 0;
    loop {
        let len = libredox::call::getdents(dir.raw(), &mut buf, opaque)?;
        if len == 0 {
            break;
        }
        for entry in syscall::dirent::DirentIter::new(&buf[..len]) {
            let Ok((header, name)) = entry else { break };
            opaque = header.next_opaque_id;
            // Records are padded: the name ends at the first NUL.
            let name = name.split(|&b| b == 0).next().unwrap_or_default();
            if let Ok(name) = std::str::from_utf8(name) {
                if name.starts_with("network") {
                    names.push(name.to_string());
                }
            }
        }
    }
    Ok(names)
}

/// Opens an adapter through the namespace and reads its MAC address.
fn open_adapter(namespace: &Fd, scheme: &str) -> libredox::error::Result<(Fd, EthernetAddress)> {
    let root = namespace.openat(
        &format!("/scheme/{scheme}"),
        flag::O_DIRECTORY | flag::O_CLOEXEC,
        0,
    )?;
    let network = root.openat("", flag::O_RDWR | flag::O_NONBLOCK | flag::O_CLOEXEC, 0)?;
    let mac_file = root.openat("mac", flag::O_RDONLY | flag::O_CLOEXEC, 0)?;
    let mut mac = [0u8; 6];
    if mac_file.read(&mut mac)? != mac.len() {
        return Err(libredox::error::Error::new(syscall::EINVAL)); // short MAC address
    }
    Ok((network, EthernetAddress::from_bytes(&mac)))
}

pub struct Smolnetd {
    router_device: Tracer<Router>,
    iface: Interface,
    time_file: File,

    devices: Rc<RefCell<DeviceList>>,
    route_table: Rc<RefCell<RouteTable>>,
    dhcp_device: DhcpDevice,
    /// A handle on the namespace netstack started in, kept to find adapters
    /// that appear later (USB): netstack itself moves to a null namespace.
    namespace: Option<Fd>,
    adapters: Vec<Adapter>,
    /// Link names given out so far: an adapter that comes back keeps its name.
    link_names: Vec<(String, &'static str)>,
    /// Adapters opened since the caller last asked (to watch their events).
    new_adapter_fds: Vec<usize>,
    /// Adapters that failed to open, so the failure is reported once.
    failed_adapters: Vec<String>,
    listing_failed: bool,
    last_adapter_scan: std::time::Instant,

    socket_set: Rc<RefCell<SocketSet>>,
    timer: ::std::time::Instant,
    /// The time event armed on the time file, in milliseconds since
    /// `timer`. A handle has one: each write replaces the deadline before.
    wakeup: Option<u64>,

    ip_scheme: IpScheme,
    udp_scheme: UdpScheme,
    tcp_scheme: TcpScheme,
    icmp_scheme: IcmpScheme,
    netcfg_scheme: NetCfgScheme,
}

impl Smolnetd {
    pub const SOCKET_BUFFER_SIZE: usize = 128; //packets
    pub const MIN_CHECK_TIMEOUT: Duration = Duration::from_millis(10);
    pub const MAX_CHECK_TIMEOUT: Duration = Duration::from_millis(500);

    #[expect(clippy::too_many_arguments, reason = "all needed")]
    pub fn new(
        namespace: Option<Fd>,
        ip_file: Socket,
        udp_file: Socket,
        tcp_file: Socket,
        icmp_file: Socket,
        time_file: Fd,
        netcfg_file: Socket,
    ) -> Result<Smolnetd> {
        let protocol_addrs = vec![
            //This is a placeholder IP for DHCP
            IpCidr::new(IpAddress::v4(0, 0, 0, 0), 8),
            IpCidr::new(IpAddress::v4(127, 0, 0, 1), 8),
        ];

        let default_gw = Ipv4Address::from_str(getcfg("ip_router").unwrap().trim())
            .expect("Can't parse the 'ip_router' cfg.");

        let devices = Rc::new(RefCell::new(DeviceList::default()));
        let route_table = Rc::new(RefCell::new(RouteTable::default()));
        let dhcp_device = DhcpDevice::default();
        let mut network_device = Tracer::new(
            Router::new(
                Rc::clone(&devices),
                Rc::clone(&route_table),
                Rc::clone(&dhcp_device),
            ),
            |_timestamp, printer| trace!("{}", printer),
        );

        let config = Config::new(HardwareAddress::Ip);
        // The same clock as `poll`: zero at start.
        let mut iface = SmoltcpInterface::new(config, &mut network_device, Instant::ZERO);
        iface.update_ip_addrs(|ip_addrs| ip_addrs.extend(protocol_addrs));
        iface
            .routes_mut()
            .add_default_ipv4_route(default_gw)
            .expect("Failed to add default gateway");

        let iface = Rc::new(RefCell::new(iface));
        let socket_set = Rc::new(RefCell::new(SocketSet::new(vec![])));

        let loopback = LoopbackDevice::default();
        route_table.borrow_mut().insert_rule(Rule::new(
            "127.0.0.0/8".parse().unwrap(),
            None,
            Rc::clone(loopback.name()),
            "127.0.0.1".parse().unwrap(),
        ));

        devices.borrow_mut().push(loopback);

        let mut smolnetd = Smolnetd {
            iface: Rc::clone(&iface),
            router_device: network_device,
            socket_set: Rc::clone(&socket_set),
            timer: ::std::time::Instant::now(),
            wakeup: None,
            time_file: unsafe { File::from_raw_fd(time_file.into_raw() as RawFd) },
            devices: Rc::clone(&devices),
            route_table: Rc::clone(&route_table),
            dhcp_device: Rc::clone(&dhcp_device),
            namespace,
            adapters: Vec::new(),
            link_names: Vec::new(),
            new_adapter_fds: Vec::new(),
            failed_adapters: Vec::new(),
            listing_failed: false,
            last_adapter_scan: std::time::Instant::now(),
            ip_scheme: IpScheme::new(
                "ip",
                Rc::clone(&iface),
                Rc::clone(&route_table),
                Rc::clone(&socket_set),
                ip_file,
            )?,
            udp_scheme: UdpScheme::new(
                "udp",
                Rc::clone(&iface),
                Rc::clone(&route_table),
                Rc::clone(&socket_set),
                udp_file,
            )?,
            tcp_scheme: TcpScheme::new(
                "tcp",
                Rc::clone(&iface),
                Rc::clone(&route_table),
                Rc::clone(&socket_set),
                tcp_file,
            )?,
            icmp_scheme: IcmpScheme::new(
                "icmp",
                Rc::clone(&iface),
                Rc::clone(&route_table),
                Rc::clone(&socket_set),
                icmp_file,
            )?,
            netcfg_scheme: NetCfgScheme::new(
                Rc::clone(&iface),
                netcfg_file,
                Rc::clone(&route_table),
                Rc::clone(&devices),
                dhcp_device,
                Rc::clone(&socket_set),
            )?,
        };
        smolnetd.scan_adapters();
        if smolnetd.adapters.is_empty() {
            warn!("no network adapter yet; will keep looking");
        }
        Ok(smolnetd)
    }

    /// Adapters opened since the last call: the caller watches their events.
    pub fn take_new_adapter_fds(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.new_adapter_fds)
    }

    /// Picks up adapters that appeared and drops those that went away.
    fn scan_adapters(&mut self) {
        self.last_adapter_scan = std::time::Instant::now();
        let Some(namespace) = self.namespace.as_ref() else {
            return;
        };
        let present = match list_network_schemes(namespace) {
            Ok(present) => present,
            Err(err) => {
                if !self.listing_failed {
                    warn!("cannot list network adapters: {err}");
                    self.listing_failed = true;
                }
                return;
            }
        };
        self.listing_failed = false;

        // Gone from the namespace, or failed: a replugged USB adapter gets a
        // new driver under the same scheme name, which is opened again below.
        let gone: Vec<usize> = {
            let devices = self.devices.borrow();
            (0..self.adapters.len())
                .filter(|&i| {
                    !present.contains(&self.adapters[i].scheme)
                        || devices
                            .get(self.adapters[i].link)
                            .is_some_and(|dev| dev.is_dead())
                })
                .collect()
        };
        for i in gone.into_iter().rev() {
            self.remove_adapter(i);
        }

        for scheme in present {
            if self.adapters.iter().any(|a| a.scheme == scheme) {
                continue;
            }
            let link = match self.link_names.iter().find(|(s, _)| *s == scheme) {
                Some(&(_, link)) => link,
                None => {
                    let Some(&link) = LINK_NAMES
                        .iter()
                        .find(|name| !self.link_names.iter().any(|(_, l)| l == *name))
                    else {
                        continue; // no names left
                    };
                    self.link_names.push((scheme.clone(), link));
                    link
                }
            };
            let namespace = self.namespace.as_ref().expect("checked above");
            match open_adapter(namespace, &scheme) {
                Ok((network, mac)) => {
                    info!("adapter {scheme} is {link} ({mac})");
                    self.failed_adapters.retain(|s| *s != scheme);
                    self.new_adapter_fds.push(network.raw());
                    let mut dev = EthernetLink::new(link, unsafe {
                        File::from_raw_fd(network.into_raw() as RawFd)
                    });
                    dev.set_mac_address(mac);
                    self.devices.borrow_mut().push(dev);
                    self.adapters.push(Adapter { scheme, link });
                }
                // Perhaps still starting: retried at the next scan.
                Err(err) => {
                    if !self.failed_adapters.contains(&scheme) {
                        warn!("cannot open {scheme}: {err}; will retry");
                        self.failed_adapters.push(scheme);
                    }
                }
            }
        }
    }

    fn remove_adapter(&mut self, index: usize) {
        let adapter = self.adapters.remove(index);
        info!("adapter {} ({}) went away", adapter.scheme, adapter.link);
        if let Some(dev) = self.devices.borrow_mut().remove(adapter.link) {
            if let Some(addr) = dev.ip_address() {
                self.iface
                    .borrow_mut()
                    .update_ip_addrs(|addrs| addrs.retain(|a| *a != addr));
            }
        }
        let mut route_table = self.route_table.borrow_mut();
        route_table.remove_dev(adapter.link);
        if let Some(default) = route_table.default_rule() {
            netcfg::prefer_src_addr(&self.iface, default.src);
        }
        let mut dhcp_device = self.dhcp_device.borrow_mut();
        if dhcp_device.as_deref() == Some(adapter.link) {
            *dhcp_device = None;
        }
    }

    pub fn on_network_scheme_event(&mut self) -> Result<()> {
        let timeout = self.poll()?;
        self.request_wakeup(timeout)
    }

    pub fn on_ip_scheme_event(&mut self) -> Result<()> {
        self.ip_scheme.on_scheme_event()?;
        let timeout = self.poll()?;
        self.request_wakeup(timeout)
    }

    pub fn on_udp_scheme_event(&mut self) -> Result<()> {
        self.udp_scheme.on_scheme_event()?;
        let timeout = self.poll()?;
        self.request_wakeup(timeout)
    }

    pub fn on_tcp_scheme_event(&mut self) -> Result<()> {
        self.tcp_scheme.on_scheme_event()?;
        let timeout = self.poll()?;
        self.request_wakeup(timeout)
    }

    pub fn on_icmp_scheme_event(&mut self) -> Result<()> {
        self.icmp_scheme.on_scheme_event()?;
        let timeout = self.poll()?;
        self.request_wakeup(timeout)
    }

    pub fn on_time_event(&mut self) -> Result<()> {
        if self.last_adapter_scan.elapsed() >= ADAPTER_SCAN_INTERVAL {
            self.scan_adapters();
        }
        // The armed deadline fired, even if this clock reads a millisecond
        // short of it: never let it stand for the next one, or the time
        // events would stop.
        self.wakeup = None;
        let timeout = self.poll()?;
        self.request_wakeup(timeout)?;
        //TODO: Fix network scheme to ensure events are not missed
        self.on_network_scheme_event()
    }

    pub fn on_netcfg_scheme_event(&mut self) -> Result<()> {
        self.netcfg_scheme.on_scheme_event()?;
        Ok(())
    }

    /// Makes sure a time event comes within `timeout` (the next deadline
    /// of the sockets, such as a delayed ACK or a retransmission). Only the
    /// time event scheduled the next one, and the other events dropped
    /// their poll's deadline: a deadline that came up between time events
    /// waited for the one already scheduled, up to MAX_CHECK_TIMEOUT. The
    /// first delayed ACK of a connection took about 280 ms on loopback, a
    /// TLS handshake 500 ms. The time file holds one deadline, so this
    /// only arms one when the armed one would come too late.
    fn request_wakeup(&mut self, timeout: Duration) -> Result<()> {
        let now = self.timer.elapsed().as_millis() as u64;
        let due = now + timeout.total_millis();
        // A later deadline is replaced by this one; one already passed may
        // have fired (its event not read yet), so it is armed again too.
        if self.wakeup.is_some_and(|armed| armed > now && armed <= due) {
            return Ok(());
        }
        self.schedule_time_event(timeout)?;
        self.wakeup = Some(due);
        Ok(())
    }

    fn schedule_time_event(&mut self, timeout: Duration) -> Result<()> {
        let mut time = TimeSpec::default();
        if self.time_file.read(&mut time)? < size_of::<TimeSpec>() {
            return Err(Error::from_syscall_error(
                syscall::Error::new(syscall::EBADF),
                "Can't read current time",
            ));
        }
        let mut time_ms = time.tv_sec * 1000i64 + i64::from(time.tv_nsec) / 1_000_000i64;
        time_ms += timeout.total_millis() as i64;
        time.tv_sec = time_ms / 1000;
        time.tv_nsec = ((time_ms % 1000) * 1_000_000) as i32;
        self.time_file
            .write_all(&time)
            .map_err(|e| Error::from_io_error(e, "Failed to write to time file"))?;
        Ok(())
    }

    fn poll(&mut self) -> Result<Duration> {
        let timeout = {
            let mut iter_limit = 10usize;
            let mut iface = self.iface.borrow_mut();
            let mut socket_set = self.socket_set.borrow_mut();

            loop {
                // Time since start. Not `Instant::from(self.timer)`: since
                // smoltcp 0.14 that converts against a reference taken at
                // the first conversion, which for the fixed start instant
                // is always zero. The clock stood still, and no TCP timer
                // (retransmission, delayed ACK, keep-alive) ever fired.
                let timestamp = Instant::from_micros(self.timer.elapsed().as_micros() as i64);
                if iter_limit == 0 {
                    break MIN_DURATION;
                }
                iter_limit -= 1;

                self.router_device.get_mut().poll(timestamp);

                // One packet at a time, with the TCP listeners refilled in
                // between: a listening socket that took a SYN listens no
                // more, and a second SYN in the same poll (loopback clients
                // connecting at once) was refused before the refill after
                // the poll.
                iface.poll_maintenance(timestamp);
                while iface.poll_ingress_single(timestamp, &mut self.router_device, &mut socket_set)
                    != PollIngressSingleResult::None
                {
                    self.tcp_scheme.refill_listeners_in(&mut socket_set);
                }
                while iface.poll_egress(timestamp, &mut self.router_device, &mut socket_set)
                    != PollResult::None
                {}

                self.router_device.get_mut().dispatch(timestamp);

                if !self.router_device.get_ref().can_recv() {
                    match iface.poll_delay(timestamp, &socket_set) {
                        Some(delay) if delay == Duration::ZERO => {}
                        Some(delay) => break ::std::cmp::min(MAX_DURATION, delay),
                        None => break MAX_DURATION,
                    };
                }
            }
        };

        self.notify_sockets()?;

        Ok(::std::cmp::min(
            ::std::cmp::max(Smolnetd::MIN_CHECK_TIMEOUT, timeout),
            Smolnetd::MAX_CHECK_TIMEOUT,
        ))
    }

    fn notify_sockets(&mut self) -> Result<()> {
        self.ip_scheme.notify_sockets()?;
        self.udp_scheme.notify_sockets()?;
        self.tcp_scheme.notify_sockets()?;
        self.icmp_scheme.notify_sockets()
    }
}

fn post_fevent(socket: &Socket, id: usize, flags: usize) -> syscall::error::Result<()> {
    let fevent_response = Response::post_fevent(id, flags);
    match socket.write_response(fevent_response, SignalBehavior::Restart) {
        Ok(true) => Ok(()), // Write response success
        Ok(false) => Err(syscall::error::Error::new(syscall::EAGAIN)), // Write response failed, retry.
        Err(err) => Err(err),                                          // Error writing response
    }
}

fn parse_endpoint(socket: &str) -> IpListenEndpoint {
    let mut socket_parts = socket.split(':');
    let host = Ipv4Address::from_str(socket_parts.next().unwrap_or(""))
        .ok()
        .filter(|addr| !addr.is_unspecified())
        .map(IpAddress::Ipv4);

    let port = socket_parts
        .next()
        .unwrap_or("")
        .parse::<u16>()
        .unwrap_or(0);
    IpListenEndpoint { addr: host, port }
}

struct WaitHandle {
    until: Option<TimeSpec>,
    cancelling: bool,
    packet: (Op, CallerCtx),
}

type WaitQueue = Vec<WaitHandle>;

pub struct SchemeWrapper<SocketT>
where
    SocketT: SchemeSocket + AnySocket<'static>,
{
    scheme: socket::SocketScheme<SocketT>,
    state: SchemeState,
    wait_queue: WaitQueue,
}
impl<SocketT> SchemeWrapper<SocketT>
where
    SocketT: SchemeSocket + AnySocket<'static>,
{
    pub fn new(
        name: &str,
        iface: Interface,
        route_table: Rc<RefCell<RouteTable>>,
        socket_set: Rc<RefCell<SocketSet>>,
        scheme_file: Socket,
    ) -> Result<Self> {
        Ok(Self {
            scheme: SocketScheme::<SocketT>::new(name, iface, route_table, socket_set, scheme_file)
                .map_err(|e| {
                    Error::from_syscall_error(e, format!("failed to initialize {name} scheme"))
                })?,
            state: SchemeState::new(),
            wait_queue: Vec::new(),
        })
    }
    pub fn on_scheme_event(&mut self) -> Result<Option<()>> {
        let result = loop {
            let request = match self
                .scheme
                .scheme_file
                .next_request(SignalBehavior::Restart)
            {
                Ok(Some(req)) => req,
                Ok(None) => {
                    break Some(());
                }
                Err(error)
                    if error.errno == syscall::EWOULDBLOCK || error.errno == syscall::EAGAIN =>
                {
                    break None;
                }
                Err(other) => {
                    return Err(Error::from_syscall_error(
                        other,
                        "failed to receive new request",
                    ))
                }
            };

            let req = match request.kind() {
                RequestKind::Call(c) => c,
                RequestKind::SendFd(req) => {
                    let resp = Response::err(syscall::EOPNOTSUPP, req);
                    self.scheme
                        .scheme_file
                        .write_response(resp, SignalBehavior::Restart)
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                    continue;
                }
                RequestKind::RecvFd(req) => {
                    let resp = Response::err(syscall::EOPNOTSUPP, req);
                    self.scheme
                        .scheme_file
                        .write_response(resp, SignalBehavior::Restart)
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                    continue;
                }
                RequestKind::OnClose { id } => {
                    self.scheme.on_close(id);
                    continue;
                }
                RequestKind::Cancellation(req) => {
                    if let Some(idx) = self
                        .wait_queue
                        .iter()
                        .position(|q| q.packet.0.req_id() == req.id)
                    {
                        self.wait_queue[idx].cancelling = true;
                    }
                    continue;
                }
                RequestKind::MsyncMsg | RequestKind::MunmapMsg | RequestKind::MmapMsg => {
                    unreachable!()
                }
                RequestKind::OnDetach { .. } => {
                    continue;
                }
            };
            let caller = req.caller();
            let mut op = match req.op() {
                Ok(op) => op,
                Err(req) => {
                    self.scheme
                        .scheme_file
                        .write_response(
                            Response::err(syscall::EOPNOTSUPP, req),
                            SignalBehavior::Restart,
                        )
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                    continue;
                }
            };
            let resp = match op.handle_sync_dont_consume(&caller, &mut self.scheme, &mut self.state)
            {
                SchemeResponse::Opened(Err(SyscallError {
                    errno: syscall::EWOULDBLOCK,
                }))
                | SchemeResponse::Regular(Err(SyscallError {
                    errno: syscall::EWOULDBLOCK,
                })) if !op.is_explicitly_nonblock() => {
                    match self.scheme.handle_block(&op) {
                        Ok(timeout) => {
                            self.wait_queue.push(WaitHandle {
                                until: timeout,
                                cancelling: false,
                                packet: (op, caller),
                            });
                        }
                        Err(err) => {
                            let _ = self
                                .scheme
                                .scheme_file
                                .write_response(
                                    Response::err(err.errno, op),
                                    SignalBehavior::Restart,
                                )
                                .map_err(|e| {
                                    Error::from_syscall_error(e, "failed to write response")
                                })?;
                            return Err(Error::from_syscall_error(
                                err,
                                "Can't handle blocked socket",
                            ));
                        }
                    }
                    continue;
                }
                SchemeResponse::Regular(r) => Response::new(r, op),
                SchemeResponse::Opened(o) => Response::open_dup_like(o, op),
                SchemeResponse::RegularAndNotifyOnDetach(status) => {
                    Response::new_notify_on_detach(status, op)
                }
            };
            let _ = self
                .scheme
                .scheme_file
                .write_response(resp, SignalBehavior::Restart)
                .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
        };
        Ok(result)
    }

    pub fn refill_listeners_in(&mut self, socket_set: &mut SocketSet) {
        self.scheme.refill_listeners_in(socket_set);
    }

    #[expect(clippy::useless_conversion, reason = "cur_time.tv_nsec is i32 on i586")]
    pub fn notify_sockets(&mut self) -> Result<()> {
        let cur_time = libredox::call::clock_gettime(flag::CLOCK_MONOTONIC)
            .map_err(|e| Error::from_syscall_error(e.into(), "Can't get time"))?;

        self.scheme.reap_lingering();
        self.scheme.refill_listeners();

        // Notify non-blocking sockets
        let scheme = &mut self.scheme;
        let state = &mut self.state;

        for (&fd, handle) in scheme.handles.iter_mut() {
            let Handle::File(file) = handle else {
                continue;
            };
            let events = {
                let mut socket_set = scheme.socket_set.borrow_mut();
                let ready = socket::backlog_ready::<SocketT>(
                    &scheme.backlog,
                    &mut socket_set,
                    file.socket_handle(),
                );
                file.events(&mut socket_set, ready)
            };
            if events > 0 {
                post_fevent(&scheme.scheme_file, fd, events)
                    .map_err(|e| Error::from_syscall_error(e, "failed to post fevent"))?;
            }
        }
        // Wake up blocking queue
        let queue = &mut self.wait_queue;
        let mut i = 0;
        while i < queue.len() {
            let handle = &mut queue[i];
            let (op, caller) = &mut handle.packet;
            let res = op.handle_sync_dont_consume(caller, scheme, state);

            match res {
                SchemeResponse::Opened(Err(SyscallError {
                    errno: syscall::EWOULDBLOCK,
                }))
                | SchemeResponse::Regular(Err(SyscallError {
                    errno: syscall::EWOULDBLOCK,
                })) if !op.is_explicitly_nonblock() => {
                    if handle.cancelling {
                        let (op, _) = queue.swap_remove(i).packet;
                        scheme
                            .scheme_file
                            .write_response(
                                Response::err(syscall::ECANCELED, op),
                                SignalBehavior::Restart,
                            )
                            .map_err(|e| {
                                Error::from_syscall_error(e, "failed to write response")
                            })?;
                        continue;
                    }
                    match handle.until {
                        Some(until)
                            if (until.tv_sec < cur_time.tv_sec
                                || (until.tv_sec == cur_time.tv_sec
                                    && i64::from(until.tv_nsec) < cur_time.tv_nsec.into())) =>
                        {
                            // A read or write past SO_RCVTIMEO or
                            // SO_SNDTIMEO: EAGAIN, as POSIX says.
                            let (op, _) = queue.swap_remove(i).packet;
                            let _ = scheme
                                .scheme_file
                                .write_response(
                                    Response::err(syscall::EAGAIN, op),
                                    SignalBehavior::Restart,
                                )
                                .map_err(|e| {
                                    Error::from_syscall_error(e, "failed to write response")
                                })?;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
                SchemeResponse::Regular(r) => {
                    let (op, _) = queue.swap_remove(i).packet;
                    let _ = scheme
                        .scheme_file
                        .write_response(Response::new(r, op), SignalBehavior::Restart)
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                }
                SchemeResponse::Opened(o) => {
                    let (op, _) = queue.swap_remove(i).packet;
                    let _ = scheme
                        .scheme_file
                        .write_response(Response::open_dup_like(o, op), SignalBehavior::Restart)
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                }
                SchemeResponse::RegularAndNotifyOnDetach(status) => {
                    let (op, _) = queue.swap_remove(i).packet;
                    let _ = scheme
                        .scheme_file
                        .write_response(
                            Response::new_notify_on_detach(status, op),
                            SignalBehavior::Restart,
                        )
                        .map_err(|e| Error::from_syscall_error(e, "failed to write response"))?;
                }
            }
        }

        Ok(())
    }
}
