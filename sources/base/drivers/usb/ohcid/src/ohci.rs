//! USB device management on top of the OHCI controller: enumeration, descriptors,
//! configuration, endpoint transfers and class driver spawning.

use std::collections::{BTreeMap, VecDeque};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

use common::dma::Dma;
use log::{debug, error, info, trace, warn};
use syscall::error::{
    Error, Result, EAGAIN, EBADF, EBADFD, EBADMSG, EINVAL, EIO, ENODEV, ENOENT, ENOMEM,
    EOPNOTSUPP, EPIPE, EWOULDBLOCK, EXDEV,
};
use xhcid_interface::smallvec::SmallVec;
use xhcid_interface::{
    usb, ConfDesc, ConfigureEndpointsReq, DevDesc, EndpDesc, EndpointStatus, EndpointTy, IfDesc,
    PortId, PortTransferStatus, PortTransferStatusKind, UnknownDesc, XhciEndpCtlDirection,
};

use crate::drivers::DriversConfig;
use crate::hcd::{
    cc, CtrlData, Dir, EpKind, HostController, Speed, Tt, XferResult, CONTROL_TIMEOUT,
};

/// State of the ctl/data file protocol of one endpoint (same as xhcid).
#[derive(Clone, Copy, Debug)]
pub enum EndpIfState {
    Init,
    WaitingForDataPipe {
        direction: XhciEndpCtlDirection,
        bytes_transferred: u32,
        bytes_to_transfer: u32,
    },
    WaitingForStatus,
    WaitingForTransferResult(PortTransferStatus),
}

pub struct EndpointState<H: HostController> {
    /// Endpoint descriptor, `None` for the default control endpoint.
    pub desc: Option<EndpDesc>,
    pub if_state: EndpIfState,
    hw: Option<H::Endpoint>,
    pending: Option<H::Pending>,
    buf: Option<Dma<[u8]>>,
    /// Running isochronous IN stream and its received packets, as records of
    /// `[length: u16 LE][flags: u16 LE][data]` (see `Ohci::iso_read`).
    iso: Option<H::IsoStream>,
    iso_queue: VecDeque<u8>,
}

impl<H: HostController> EndpointState<H> {
    fn new(desc: Option<EndpDesc>) -> Self {
        Self {
            desc,
            if_state: EndpIfState::Init,
            hw: None,
            pending: None,
            buf: None,
            iso: None,
            iso_queue: VecDeque::new(),
        }
    }
}

pub struct Device<H: HostController> {
    pub address: u8,
    pub speed: Speed,
    /// Transaction translator of a full/low speed device behind a high speed hub.
    pub tt: Option<Tt>,
    ep0: H::Endpoint,
    pub dev_desc: DevDesc,
    /// Selected configuration value, if SET_CONFIGURATION was done.
    pub config: Option<u8>,
    pub endpoints: BTreeMap<u8, EndpointState<H>>,
}

struct RootPort {
    connected_since: Option<Instant>,
    failures: u8,
}

pub struct Ohci<H: HostController> {
    pub hc: H,
    pub scheme_name: String,
    pub devices: BTreeMap<PortId, Device<H>>,
    addresses: [bool; 128],
    drivers_config: DriversConfig,
    drivers: BTreeMap<PortId, Vec<process::Child>>,
    root_ports: Vec<RootPort>,
    /// Set whenever a scheme request had to be deferred (EWOULDBLOCK).
    pub would_block: bool,
}

fn setup_bytes(setup: &usb::Setup) -> [u8; 8] {
    let (kind, request, value, index, length) =
        (setup.kind, setup.request, setup.value, setup.index, setup.length);
    let mut b = [0u8; 8];
    b[0] = kind;
    b[1] = request;
    b[2..4].copy_from_slice(&value.to_le_bytes());
    b[4..6].copy_from_slice(&index.to_le_bytes());
    b[6..8].copy_from_slice(&length.to_le_bytes());
    b
}

/// Runs a control transfer and maps the condition code to an error.
fn control_on<H: HostController>(
    hc: &mut H,
    ep0: &mut H::Endpoint,
    setup: usb::Setup,
    data: CtrlData<'_>,
) -> Result<usize> {
    let bytes = setup_bytes(&setup);
    let res = hc.control(ep0, bytes, data, CONTROL_TIMEOUT)?;
    match res.cc {
        cc::NO_ERROR | cc::DATA_UNDERRUN => Ok(res.bytes),
        cc::STALL => {
            debug!("control request {:02x?} stalled", bytes);
            Err(Error::new(EPIPE))
        }
        code => {
            warn!(
                "control request {:02x?} failed: {} ({})",
                bytes,
                cc::name(code),
                code
            );
            Err(Error::new(EIO))
        }
    }
}

fn get_descriptor<H: HostController>(
    hc: &mut H,
    ep0: &mut H::Endpoint,
    kind: usb::DescriptorKind,
    index: u8,
    language: u16,
    buf: &mut [u8],
) -> Result<usize> {
    let setup = usb::Setup::get_descriptor(kind, index, language, buf.len() as u16);
    control_on(hc, ep0, setup, CtrlData::In(buf))
}

fn transfer_status(res: &XferResult, requested: usize) -> PortTransferStatus {
    let kind = match res.cc {
        cc::NO_ERROR if res.bytes < requested => PortTransferStatusKind::ShortPacket,
        cc::NO_ERROR => PortTransferStatusKind::Success,
        cc::DATA_UNDERRUN => PortTransferStatusKind::ShortPacket,
        cc::STALL => PortTransferStatusKind::Stalled,
        _ => PortTransferStatusKind::Unknown,
    };
    PortTransferStatus {
        kind,
        bytes_transferred: res.bytes as u32,
    }
}

/// Is `port` a device behind (a hub on) `ancestor`?
fn is_descendant(port: &PortId, ancestor: &PortId) -> bool {
    if port.root_hub_port_num != ancestor.root_hub_port_num
        || port.hub_depth() <= ancestor.hub_depth()
    {
        return false;
    }
    let bits = u32::from(ancestor.hub_depth()) * 4;
    let mask = if bits >= 32 { !0 } else { (1u32 << bits) - 1 };
    port.route_string & mask == ancestor.route_string
}

/// Any descriptor found in a configuration descriptor's data.
#[derive(Debug)]
enum AnyDescriptor {
    Config(usb::ConfigDescriptor),
    Interface(usb::InterfaceDescriptor),
    Endpoint(usb::EndpointDescriptor),
    Unknown(Vec<u8>),
}

impl AnyDescriptor {
    fn parse(bytes: &[u8]) -> Option<(Self, usize)> {
        if bytes.len() < 2 {
            return None;
        }
        let len = usize::from(bytes[0]);
        let kind = bytes[1];
        if len < 2 || bytes.len() < len {
            return None;
        }
        let desc = &bytes[..len];
        fn read<T: Copy + Default + xhcid_interface::plain::Plain>(desc: &[u8]) -> T {
            // Copy into a default value so that short descriptors are zero padded.
            let mut value = T::default();
            let dst = unsafe { xhcid_interface::plain::as_mut_bytes(&mut value) };
            let n = dst.len().min(desc.len());
            dst[..n].copy_from_slice(&desc[..n]);
            value
        }
        Some((
            match kind {
                2 => Self::Config(read(desc)),
                4 => Self::Interface(read(desc)),
                5 => Self::Endpoint(read(desc)),
                _ => Self::Unknown(desc.to_vec()),
            },
            len,
        ))
    }
}

impl<H: HostController> Ohci<H> {
    pub fn new(hc: H, scheme_name: String, drivers_config: DriversConfig) -> Self {
        let root_ports = (0..hc.ports())
            .map(|_| RootPort {
                connected_since: None,
                failures: 0,
            })
            .collect();
        let mut addresses = [false; 128];
        addresses[0] = true;
        Self {
            hc,
            scheme_name,
            devices: BTreeMap::new(),
            addresses,
            drivers_config,
            drivers: BTreeMap::new(),
            root_ports,
            would_block: false,
        }
    }

    pub fn port_exists(&self, port: &PortId) -> bool {
        port.root_hub_port_num >= 1 && port.root_hub_port_num <= self.hc.ports()
    }

    // --- root hub ---

    /// Checks the root hub ports for connects and disconnects. Newly connected devices are
    /// enumerated after a 100 ms debounce interval (USB 2.0 7.1.7.3).
    pub fn poll_root_ports(&mut self) {
        if !self.hc.check_health() {
            return;
        }
        for port in 1..=self.hc.ports() {
            let idx = usize::from(port - 1);
            let status = self.hc.port_status(port);
            let id = PortId {
                root_hub_port_num: port,
                route_string: 0,
            };
            if status.any_change() {
                info!(
                    "root port {} change: {}",
                    port,
                    self.hc.port_status_str(&status)
                );
                self.hc.port_clear_change(port, &status);
                if status.connect_change {
                    // A new connection (or a bounce) restarts debouncing.
                    self.root_ports[idx].connected_since = None;
                    self.root_ports[idx].failures = 0;
                    if self.devices.contains_key(&id) {
                        info!("root port {}: connection changed, detaching device", port);
                        self.detach(id);
                    }
                }
            }

            let attached = self.devices.contains_key(&id);
            if !status.connected {
                self.root_ports[idx].connected_since = None;
                self.root_ports[idx].failures = 0;
                if attached {
                    info!("root port {}: device disconnected", port);
                    self.detach(id);
                }
                continue;
            }
            if attached {
                if !status.enabled {
                    warn!(
                        "root port {} was disabled by the controller: {}",
                        port,
                        self.hc.port_status_str(&status)
                    );
                }
                continue;
            }
            if self.root_ports[idx].failures >= 3 {
                continue;
            }
            let since = *self.root_ports[idx]
                .connected_since
                .get_or_insert_with(Instant::now);
            if since.elapsed() < Duration::from_millis(100) {
                continue;
            }

            info!("root port {}: device connected, resetting port", port);
            let result = self
                .hc
                .reset_port(port)
                .and_then(|speed| self.attach_with_speed(id, speed));
            match result {
                Ok(()) => {
                    self.root_ports[idx].failures = 0;
                }
                Err(err) if err.errno == EXDEV => {
                    info!("root port {}: device handed over to the companion controller", port);
                    self.root_ports[idx].connected_since = None;
                }
                Err(err) => {
                    self.root_ports[idx].failures += 1;
                    error!(
                        "root port {}: enumeration failed (attempt {}): {}",
                        port, self.root_ports[idx].failures, err
                    );
                    // Retry after another debounce interval.
                    self.root_ports[idx].connected_since = Some(Instant::now());
                }
            }
        }
    }

    // --- enumeration ---

    fn alloc_address(&mut self) -> Result<u8> {
        let addr = (1..128).find(|a| !self.addresses[*a]).ok_or_else(|| {
            error!("no free USB addresses");
            Error::new(ENOMEM)
        })?;
        self.addresses[addr] = true;
        Ok(addr as u8)
    }

    /// Attach request from the scheme (usbhubd), or for root ports.
    pub fn attach(&mut self, port: PortId) -> Result<()> {
        if self.devices.contains_key(&port) {
            debug!("port {} already attached", port);
            return Err(Error::new(EAGAIN));
        }
        if !self.port_exists(&port) {
            return Err(Error::new(ENOENT));
        }
        let speed = match port.parent() {
            None => {
                let status = self.hc.port_status(port.root_hub_port_num);
                if !status.connected {
                    return Err(Error::new(ENODEV));
                }
                if !status.enabled {
                    // Not reset yet (e.g. attach requested through the scheme).
                    self.hc.reset_port(port.root_hub_port_num)?
                } else {
                    status.speed
                }
            }
            Some((parent, hub_port)) => {
                // Ask the parent hub about the speed of the device (USB 2.0 11.24.2.7).
                let parent_dev = self.devices.get_mut(&parent).ok_or_else(|| {
                    warn!("attach of {}: parent hub {} not attached", port, parent);
                    Error::new(ENOENT)
                })?;
                let mut status = [0u8; 4];
                let setup = usb::Setup {
                    kind: 0b1010_0011, // device-to-host, class, other
                    request: usb::SetupReq::GetStatus as u8,
                    value: 0,
                    index: u16::from(hub_port),
                    length: 4,
                };
                control_on(
                    &mut self.hc,
                    &mut parent_dev.ep0,
                    setup,
                    CtrlData::In(&mut status),
                )?;
                let wstatus = u16::from_le_bytes([status[0], status[1]]);
                info!(
                    "hub {} port {} status {:#06x} change {:#06x}",
                    parent,
                    hub_port,
                    wstatus,
                    u16::from_le_bytes([status[2], status[3]])
                );
                if wstatus & 1 == 0 {
                    return Err(Error::new(ENODEV));
                }
                if wstatus & (1 << 9) != 0 {
                    Speed::Low
                } else if wstatus & (1 << 10) != 0 {
                    Speed::High
                } else {
                    Speed::Full
                }
            }
        };
        self.attach_with_speed(port, speed)
    }

    /// The transaction translator a device of `speed` on `port` is reached through.
    fn tt_for(&self, port: PortId, speed: Speed) -> Option<Tt> {
        let (parent, hub_port) = port.parent()?;
        let hub = self.devices.get(&parent)?;
        if hub.speed == Speed::High && speed != Speed::High {
            Some(Tt {
                hub_address: hub.address,
                hub_port,
            })
        } else {
            hub.tt
        }
    }

    fn attach_with_speed(&mut self, port: PortId, speed: Speed) -> Result<()> {
        if self.devices.contains_key(&port) {
            return Err(Error::new(EAGAIN));
        }
        let tt = self.tt_for(port, speed);
        info!(
            "port {}: enumerating {} device{}",
            port,
            speed.name(),
            tt.map(|tt| format!(" (TT of hub {} port {})", tt.hub_address, tt.hub_port))
                .unwrap_or_default()
        );
        // High speed control endpoints always have a max packet size of 64.
        let mps0 = if speed == Speed::High { 64 } else { 8 };
        let mut ep0 = self
            .hc
            .create_endpoint(EpKind::Control, 0, 0, None, speed, tt, mps0, 0)?;
        let address = match self.alloc_address() {
            Ok(a) => a,
            Err(err) => {
                self.hc.destroy_endpoint(ep0, None);
                return Err(err);
            }
        };
        match self.enumerate(port, &mut ep0, address) {
            Ok(dev_desc) => {
                let mut endpoints = BTreeMap::new();
                endpoints.insert(0, EndpointState::new(None));
                self.devices.insert(
                    port,
                    Device {
                        address,
                        speed,
                        tt,
                        ep0,
                        dev_desc,
                        config: None,
                        endpoints,
                    },
                );
                info!("port {}: device attached at address {}", port, address);
                if let Err(err) = self.spawn_drivers(port) {
                    error!("port {}: failed to spawn drivers: {}", port, err);
                }
                Ok(())
            }
            Err(err) => {
                error!("port {}: enumeration failed: {}", port, err);
                self.hc.destroy_endpoint(ep0, None);
                self.addresses[usize::from(address)] = false;
                Err(err)
            }
        }
    }

    fn enumerate(&mut self, port: PortId, ep0: &mut H::Endpoint, address: u8) -> Result<DevDesc> {
        let hc = &mut self.hc;

        // First 8 bytes of the device descriptor at address 0 to learn bMaxPacketSize0.
        let mut desc8 = [0u8; 8];
        let mut attempt = 0;
        let n = loop {
            attempt += 1;
            match get_descriptor(hc, ep0, usb::DescriptorKind::Device, 0, 0, &mut desc8) {
                Ok(n) if n >= 8 => break n,
                Ok(n) => {
                    warn!("port {}: short device descriptor ({} bytes)", port, n);
                    if attempt >= 3 {
                        return Err(Error::new(EIO));
                    }
                }
                Err(err) => {
                    warn!(
                        "port {}: GET_DESCRIPTOR(device, 8) attempt {} failed: {}",
                        port, attempt, err
                    );
                    if attempt >= 3 {
                        return Err(err);
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        };
        let mps0 = match desc8[7] {
            8 | 16 | 32 | 64 => u16::from(desc8[7]),
            other => {
                warn!("port {}: invalid bMaxPacketSize0 {}, using 8", port, other);
                8
            }
        };
        info!(
            "port {}: device descriptor head {:02x?} ({} bytes): USB {:x}.{:02x}, class {:#x}, max packet size {}",
            port,
            desc8,
            n,
            desc8[3],
            desc8[2],
            desc8[4],
            mps0
        );

        control_on(
            hc,
            ep0,
            usb::Setup::set_address(u16::from(address)),
            CtrlData::None,
        )
        .inspect_err(|err| error!("port {}: SET_ADDRESS({}) failed: {}", port, address, err))?;
        // SET_ADDRESS recovery interval is 2 ms (USB 2.0 9.2.6.3); be generous.
        thread::sleep(Duration::from_millis(10));
        hc.set_address(ep0, address, mps0);
        debug!("port {}: address {} set", port, address);

        let mut raw = usb::DeviceDescriptor::default();
        let raw_bytes = unsafe { xhcid_interface::plain::as_mut_bytes(&mut raw) };
        let n = get_descriptor(hc, ep0, usb::DescriptorKind::Device, 0, 0, raw_bytes)?;
        if n < 18 {
            error!("port {}: device descriptor too short ({} bytes)", port, n);
            return Err(Error::new(EIO));
        }
        let (vendor, product, usb_ver, release, configurations) =
            (raw.vendor, raw.product, raw.usb, raw.release, raw.configurations);
        info!(
            "port {}: device {:04x}:{:04x} USB {:x}.{:02x} release {:x}.{:02x} class {:#x}.{:#x}.{:#x} ep0 mps {} configs {}",
            port,
            vendor,
            product,
            usb_ver >> 8,
            usb_ver & 0xFF,
            release >> 8,
            release & 0xFF,
            raw.class,
            raw.sub_class,
            raw.protocol,
            raw.packet_size,
            configurations
        );

        // Strings are informational; failures are not fatal.
        let lang_id = if raw.manufacturer_str > 0 || raw.product_str > 0 || raw.serial_str > 0 {
            let mut buf = [0u8; 255];
            match get_descriptor(hc, ep0, usb::DescriptorKind::String, 0, 0, &mut buf) {
                Ok(n) if n >= 4 => {
                    let end = n.min(usize::from(buf[0])).max(2);
                    let ids: Vec<u16> = buf[2..end]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    if ids.contains(&0x409) {
                        0x409
                    } else {
                        ids.first().copied().unwrap_or(0)
                    }
                }
                Ok(_) => 0,
                Err(err) => {
                    warn!("port {}: failed to read language IDs: {}", port, err);
                    0
                }
            }
        } else {
            0
        };
        let string = |hc: &mut H, ep0: &mut H::Endpoint, index: u8| -> Option<String> {
            if index == 0 {
                return None;
            }
            let mut buf = [0u8; 255];
            match get_descriptor(hc, ep0, usb::DescriptorKind::String, index, lang_id, &mut buf) {
                Ok(n) if n >= 2 => {
                    let len = n.min(usize::from(buf[0]));
                    let units: Vec<u16> = buf[2..len.max(2)]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    Some(String::from_utf16_lossy(&units))
                }
                Ok(_) => None,
                Err(err) => {
                    warn!("port {}: failed to read string {}: {}", port, index, err);
                    None
                }
            }
        };
        let manufacturer_str = string(hc, ep0, raw.manufacturer_str);
        let product_str = string(hc, ep0, raw.product_str);
        let serial_str = string(hc, ep0, raw.serial_str);
        info!(
            "port {}: manufacturer {:?} product {:?} serial {:?}",
            port, manufacturer_str, product_str, serial_str
        );

        let mut config_descs = SmallVec::new();
        for index in 0..configurations {
            let mut head = [0u8; 9];
            let n = get_descriptor(hc, ep0, usb::DescriptorKind::Configuration, index, 0, &mut head)?;
            if n < 9 {
                error!("port {}: config descriptor {} too short", port, index);
                return Err(Error::new(EIO));
            }
            let total = usize::from(u16::from_le_bytes([head[2], head[3]]))
                .clamp(9, H::MAX_CONTROL_BYTES);
            let mut data = vec![0u8; total];
            let n = get_descriptor(hc, ep0, usb::DescriptorKind::Configuration, index, 0, &mut data)?;
            data.truncate(n);
            debug!("port {}: config descriptor {}: {:02x?}", port, index, data);
            let conf = Self::parse_config(port, &data, |i| string(hc, ep0, i))?;
            info!(
                "port {}: configuration {} value {} attributes {:#x} max power {} mA, {} interface(s)",
                port,
                index,
                conf.configuration_value,
                conf.attributes,
                u32::from(conf.max_power) * 2,
                conf.interface_descs.len()
            );
            for ifdesc in conf.interface_descs.iter() {
                info!(
                    "port {}:   interface {} alt {} class {:#x}.{:#x}.{:#x}, {} endpoint(s)",
                    port,
                    ifdesc.number,
                    ifdesc.alternate_setting,
                    ifdesc.class,
                    ifdesc.sub_class,
                    ifdesc.protocol,
                    ifdesc.endpoints.len()
                );
                for ep in ifdesc.endpoints.iter() {
                    info!(
                        "port {}:     endpoint {:#04x} {:?} max packet {} interval {}",
                        port,
                        ep.address,
                        ep.ty(),
                        ep.max_packet_size,
                        ep.interval
                    );
                }
            }
            config_descs.push(conf);
        }

        Ok(DevDesc {
            kind: raw.kind,
            usb: usb_ver,
            class: raw.class,
            sub_class: raw.sub_class,
            protocol: raw.protocol,
            packet_size: raw.packet_size,
            vendor,
            product,
            release,
            manufacturer_str,
            product_str,
            serial_str,
            config_descs,
        })
    }

    /// Parses a full configuration descriptor the same way xhcid does.
    fn parse_config(
        port: PortId,
        data: &[u8],
        mut string: impl FnMut(u8) -> Option<String>,
    ) -> Result<ConfDesc> {
        let mut i = 0;
        let mut descriptors = Vec::new();
        while let Some((desc, len)) = AnyDescriptor::parse(&data[i..]) {
            descriptors.push(desc);
            i += len;
        }
        let config = match descriptors.first() {
            Some(AnyDescriptor::Config(c)) => *c,
            _ => {
                error!("port {}: configuration descriptor missing", port);
                return Err(Error::new(EIO));
            }
        };

        let mut interface_descs = SmallVec::new();
        let mut unknown_descs = SmallVec::new();
        let mut cur_iface: Option<usb::InterfaceDescriptor> = None;
        let mut endpoints = SmallVec::<[EndpDesc; 4]>::new();
        let mut iface_unknown = SmallVec::<[UnknownDesc; 1]>::new();

        let finish_iface = |iface: usb::InterfaceDescriptor,
                                endpoints: SmallVec<[EndpDesc; 4]>,
                                unknown: SmallVec<[UnknownDesc; 1]>,
                                out: &mut SmallVec<[IfDesc; 1]>| {
            out.push(IfDesc {
                kind: iface.kind,
                number: iface.number,
                alternate_setting: iface.alternate_setting,
                class: iface.class,
                sub_class: iface.sub_class,
                protocol: iface.protocol,
                // Like xhcid, interface strings are not fetched (broken on some devices).
                interface_str: None,
                endpoints,
                unknown_descs: unknown,
            });
        };

        for desc in descriptors.into_iter().skip(1) {
            match desc {
                AnyDescriptor::Interface(idesc) => {
                    if let Some(prev) = cur_iface.take() {
                        finish_iface(
                            prev,
                            std::mem::take(&mut endpoints),
                            std::mem::take(&mut iface_unknown),
                            &mut interface_descs,
                        );
                    }
                    cur_iface = Some(idesc);
                }
                AnyDescriptor::Endpoint(e) => {
                    endpoints.push(EndpDesc {
                        kind: e.kind,
                        address: e.address,
                        attributes: e.attributes,
                        max_packet_size: e.max_packet_size,
                        interval: e.interval,
                        ssc: None,
                        sspc: None,
                    });
                }
                AnyDescriptor::Unknown(bytes) => {
                    let unknown = UnknownDesc {
                        len: bytes[0],
                        kind: bytes[1],
                        all_bytes: bytes,
                    };
                    if cur_iface.is_some() {
                        iface_unknown.push(unknown);
                    } else {
                        unknown_descs.push(unknown);
                    }
                }
                AnyDescriptor::Config(_) => {
                    warn!("port {}: nested configuration descriptor ignored", port);
                }
            }
        }
        if let Some(prev) = cur_iface.take() {
            finish_iface(prev, endpoints, iface_unknown, &mut interface_descs);
        }

        let configuration_str = config.configuration_str;
        Ok(ConfDesc {
            kind: config.kind,
            configuration_value: config.configuration_value,
            configuration: string(configuration_str),
            attributes: config.attributes,
            max_power: config.max_power,
            interface_descs,
            unknown_descs,
        })
    }

    /// After a system suspend the controller has lost its registers and the devices their
    /// configuration: detach everything (killing the class drivers), restart the controller
    /// and let root port polling enumerate the devices again.
    pub fn restart_after_resume(&mut self) -> Result<()> {
        // Firmware may have kept the schedule running. Do not free a
        // single TD, isochronous ring or data buffer until DMA is idle.
        self.hc.quiesce()?;
        let roots: Vec<PortId> = self
            .devices
            .keys()
            .filter(|p| p.route_string == 0)
            .copied()
            .collect();
        info!("system resumed: detaching {} root devices and restarting", roots.len());
        for port in roots {
            self.detach(port);
        }
        for port in self.root_ports.iter_mut() {
            port.connected_since = None;
            port.failures = 0;
        }
        self.hc.restart()
    }

    // --- detach ---

    /// Detaches a device and everything behind it. Returns whether something was attached.
    pub fn detach(&mut self, port: PortId) -> bool {
        let descendants: Vec<PortId> = self
            .devices
            .keys()
            .filter(|p| is_descendant(p, &port))
            .copied()
            .collect();
        // Deepest first.
        for child in descendants.into_iter().rev() {
            self.detach_one(child);
        }
        self.detach_one(port)
    }

    fn detach_one(&mut self, port: PortId) -> bool {
        if let Some(children) = self.drivers.remove(&port) {
            for mut child in children {
                info!("port {}: killing driver process {}", port, child.id());
                if let Err(err) = child.kill() {
                    warn!("failed to kill driver process {}: {}", child.id(), err);
                }
                let _ = child.try_wait();
            }
        }
        let Some(dev) = self.devices.remove(&port) else {
            debug!("detach of {}: nothing attached", port);
            return false;
        };
        for (_, mut ep) in dev.endpoints {
            if let Some(hw) = ep.hw.take() {
                self.hc.destroy_endpoint(hw, ep.pending.take());
            }
            if let Some(stream) = ep.iso.take() {
                self.hc.iso_stop(stream);
            }
        }
        self.hc.destroy_endpoint(dev.ep0, None);
        self.addresses[usize::from(dev.address)] = false;
        info!("port {}: device at address {} detached", port, dev.address);
        true
    }

    // --- requests ---

    /// A control request on the default pipe of an attached device.
    pub fn device_request(&mut self, port: PortId, setup: usb::Setup, data: CtrlData<'_>) -> Result<usize> {
        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
        let (kind, request, value, index) = (setup.kind, setup.request, setup.value, setup.index);
        let res = control_on(&mut self.hc, &mut dev.ep0, setup, data);
        // A CLEAR_FEATURE(ENDPOINT_HALT) sent by a client resets the device's data toggle;
        // keep the ED's toggle carry in sync.
        if res.is_ok() && kind == 0b0000_0010 && request == usb::SetupReq::ClearFeature as u8 && value == 0 {
            for ep in dev.endpoints.values_mut() {
                if ep.desc.map(|d| u16::from(d.address)) == Some(index & 0xFF) {
                    if let (Some(hw), None) = (ep.hw.as_ref(), ep.pending.as_ref()) {
                        self.hc.reset_endpoint(hw);
                    }
                }
            }
        }
        res
    }

    pub fn configure_endpoints(&mut self, port: PortId, json: &[u8]) -> Result<()> {
        let req: ConfigureEndpointsReq =
            serde_json::from_slice(json).or(Err(Error::new(EBADMSG)))?;
        info!("port {}: configure {:?}", port, req);
        if req.interface_desc.is_some() != req.alternate_setting.is_some() {
            return Err(Error::new(EBADMSG));
        }

        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
        let conf = dev
            .dev_desc
            .config_descs
            .iter()
            .find(|c| c.configuration_value == req.config_desc)
            .cloned()
            .ok_or_else(|| {
                warn!("port {}: no configuration with value {}", port, req.config_desc);
                Error::new(EBADFD)
            })?;

        if dev.config != Some(req.config_desc) {
            // Drop endpoints of a previous configuration.
            let old: Vec<u8> = dev.endpoints.keys().copied().filter(|n| *n != 0).collect();
            for num in old {
                let mut ep = dev.endpoints.remove(&num).unwrap();
                if let Some(hw) = ep.hw.take() {
                    self.hc.destroy_endpoint(hw, ep.pending.take());
                }
                if let Some(stream) = ep.iso.take() {
                    self.hc.iso_stop(stream);
                }
            }

            control_on(
                &mut self.hc,
                &mut dev.ep0,
                usb::Setup::set_configuration(req.config_desc),
                CtrlData::None,
            )
            .inspect_err(|err| {
                error!("port {}: SET_CONFIGURATION({}) failed: {}", port, req.config_desc, err)
            })?;
            dev.config = Some(req.config_desc);

            // Endpoint numbering matches xhcid: endpoints of all interface descriptors of the
            // configuration, counted from 1 in descriptor order.
            let mut num = 0u8;
            for ifdesc in conf.interface_descs.iter() {
                for endp in ifdesc.endpoints.iter() {
                    num += 1;
                    dev.endpoints.insert(num, EndpointState::new(Some(*endp)));
                }
            }
            info!(
                "port {}: configuration {} set, {} endpoint(s)",
                port, req.config_desc, num
            );
        }

        if let (Some(interface), Some(alternate)) = (req.interface_desc, req.alternate_setting) {
            // Isochronous streams of the interface's previous alternate setting end here.
            let mut num = 0u8;
            for ifdesc in conf.interface_descs.iter() {
                for _ in ifdesc.endpoints.iter() {
                    num += 1;
                    if ifdesc.number != interface {
                        continue;
                    }
                    if let Some(ep) = dev.endpoints.get_mut(&num) {
                        if let Some(stream) = ep.iso.take() {
                            self.hc.iso_stop(stream);
                            ep.iso_queue.clear();
                        }
                    }
                }
            }
            // Only use SET_INTERFACE if there are several alternate settings; some devices stall
            // it otherwise.
            let must_set = conf
                .interface_descs
                .iter()
                .any(|i| i.number == interface && i.alternate_setting != alternate);
            if must_set {
                control_on(
                    &mut self.hc,
                    &mut dev.ep0,
                    usb::Setup::set_interface(interface, alternate),
                    CtrlData::None,
                )?;
            }
        }
        Ok(())
    }

    pub fn endpoint_status(&self, port: PortId, num: u8) -> Result<EndpointStatus> {
        let dev = self.devices.get(&port).ok_or(Error::new(EBADFD))?;
        let ep = dev.endpoints.get(&num).ok_or(Error::new(EBADFD))?;
        Ok(match ep.hw.as_ref() {
            Some(hw) if self.hc.is_halted(hw) => EndpointStatus::Halted,
            _ => EndpointStatus::Enabled,
        })
    }

    /// Cancels pending transfers, clears the halt, resets the toggle and optionally sends
    /// CLEAR_FEATURE(ENDPOINT_HALT) to the device.
    pub fn reset_endpoint(&mut self, port: PortId, num: u8, clear_feature: bool) -> Result<()> {
        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
        let ep = dev.endpoints.get_mut(&num).ok_or(Error::new(EBADFD))?;
        let Some(desc) = ep.desc else {
            // Default control pipe: nothing to reset on the host side.
            return Ok(());
        };
        if let Some(hw) = ep.hw.as_mut() {
            if let Some(pending) = ep.pending.take() {
                self.hc.cancel(hw, pending);
            }
            self.hc.reset_endpoint(hw);
        }
        info!(
            "port {}: reset endpoint {} ({:#04x}), clear feature {}",
            port, num, desc.address, clear_feature
        );
        if clear_feature {
            let setup = usb::Setup {
                kind: 0b0000_0010, // endpoint recipient
                request: usb::SetupReq::ClearFeature as u8,
                value: 0, // ENDPOINT_HALT
                index: u16::from(desc.address),
                length: 0,
            };
            control_on(&mut self.hc, &mut dev.ep0, setup, CtrlData::None)?;
        }
        Ok(())
    }

    /// Data stage of an endpoint transfer through the `data` file.
    ///
    /// Bulk and interrupt transfers can take arbitrarily long (an interrupt IN endpoint NAKs
    /// until there is a report), so this never blocks: the first call queues the transfer and
    /// returns EWOULDBLOCK; the request is then retried until the transfer completed.
    pub fn endpoint_data(
        &mut self,
        port: PortId,
        num: u8,
        read_buf: Option<&mut [u8]>,
        write_buf: Option<&[u8]>,
    ) -> Result<usize> {
        let (dir, len) = match (&read_buf, write_buf) {
            (Some(buf), None) => (Dir::In, buf.len()),
            (None, Some(buf)) => (Dir::Out, buf.len()),
            _ => return Err(Error::new(EINVAL)),
        };
        let is_isoch = self
            .devices
            .get(&port)
            .and_then(|dev| dev.endpoints.get(&num))
            .and_then(|ep| ep.desc)
            .is_some_and(|desc| desc.is_isoch());
        if is_isoch {
            return match read_buf {
                Some(buf) => self.iso_read(port, num, buf),
                None => Err(Error::new(EOPNOTSUPP)),
            };
        }
        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
        let (address, speed, tt) = (dev.address, dev.speed, dev.tt);
        let ep = dev.endpoints.get_mut(&num).ok_or(Error::new(EBADFD))?;

        let (bytes_to_transfer, bytes_transferred) = match ep.if_state {
            EndpIfState::WaitingForDataPipe {
                direction,
                bytes_to_transfer,
                bytes_transferred,
            } if (direction == XhciEndpCtlDirection::In) == (dir == Dir::In)
                && direction != XhciEndpCtlDirection::NoData =>
            {
                (bytes_to_transfer, bytes_transferred)
            }
            _ => return Err(Error::new(EBADF)),
        };
        if len > (bytes_to_transfer - bytes_transferred) as usize || len > H::MAX_TRANSFER_BYTES {
            return Err(Error::new(EINVAL));
        }
        let desc = ep.desc.ok_or_else(|| {
            warn!("data transfers on the default control pipe are not supported");
            Error::new(EINVAL)
        })?;
        let ep_dir = if desc.address & 0x80 != 0 { Dir::In } else { Dir::Out };
        if ep_dir != dir {
            warn!(
                "port {}: {:?} transfer requested on {:?} endpoint {:#04x}",
                port, dir, ep_dir, desc.address
            );
            return Err(Error::new(EINVAL));
        }

        if ep.hw.is_none() {
            let kind = match desc.ty() {
                EndpointTy::Bulk => EpKind::Bulk,
                EndpointTy::Interrupt => EpKind::Interrupt,
                other => {
                    warn!("port {}: {:?} endpoints are not supported", port, other);
                    return Err(Error::new(EOPNOTSUPP));
                }
            };
            ep.hw = Some(self.hc.create_endpoint(
                kind,
                address,
                desc.address & 0xF,
                Some(ep_dir),
                speed,
                tt,
                desc.max_packet_size & 0x7FF,
                desc.interval,
            )?);
        }
        let hw = ep.hw.as_mut().unwrap();

        if let Some(pending) = ep.pending.as_ref() {
            if H::pending_len(pending) != len || H::pending_dir(pending) != dir {
                // Left over from a cancelled request with different parameters: abort it.
                // (A retried request finds its own transfer here and keeps waiting.)
                let pending = ep.pending.take().unwrap();
                self.hc.cancel(hw, pending);
            }
        }

        if ep.pending.is_none() {
            if self.hc.is_halted(hw) {
                // Stalled bulk endpoint: fail immediately until the client resets it.
                debug!("port {}: endpoint {} is halted", port, num);
                let status = PortTransferStatus {
                    kind: PortTransferStatusKind::Stalled,
                    bytes_transferred: 0,
                };
                ep.if_state = EndpIfState::WaitingForTransferResult(status);
                return Ok(0);
            }
            let size = len.max(1).next_multiple_of(4096);
            if ep.buf.as_ref().is_none_or(|b| b.len() < size) {
                ep.buf = Some(unsafe { Dma::<[u8]>::zeroed_slice(size)?.assume_init() });
            }
            let buf = ep.buf.as_mut().unwrap();
            if let Some(data) = write_buf {
                buf[..len].copy_from_slice(data);
            }
            ep.pending = Some(self.hc.submit(hw, dir, buf, len)?);
        }

        if !self.hc.is_done(hw, ep.pending.as_ref().unwrap()) {
            self.would_block = true;
            return Err(Error::new(EWOULDBLOCK));
        }

        let pending = ep.pending.take().unwrap();
        let kind = self.hc.endpoint_kind(hw);
        let res = self.hc.collect(hw, pending, kind == EpKind::Bulk);
        let status = transfer_status(&res, len);
        if res.cc != cc::NO_ERROR {
            let level = if res.cc == cc::DATA_UNDERRUN {
                log::Level::Trace
            } else {
                log::Level::Warn
            };
            log::log!(
                level,
                "port {}: endpoint {} ({:#04x}) transfer ended with {} after {} of {} bytes",
                port,
                num,
                desc.address,
                cc::name(res.cc),
                res.bytes,
                len
            );
        } else {
            trace!("port {}: endpoint {} transferred {} bytes", port, num, res.bytes);
        }
        if let Some(out) = read_buf {
            out[..res.bytes].copy_from_slice(&ep.buf.as_ref().unwrap()[..res.bytes]);
        }

        let bytes = res.bytes as u32;
        if bytes_transferred + bytes == bytes_to_transfer
            || status.kind != PortTransferStatusKind::Success
        {
            ep.if_state = EndpIfState::WaitingForTransferResult(status);
        } else {
            ep.if_state = EndpIfState::WaitingForDataPipe {
                direction: if dir == Dir::In {
                    XhciEndpCtlDirection::In
                } else {
                    XhciEndpCtlDirection::Out
                },
                bytes_to_transfer,
                bytes_transferred: bytes_transferred + bytes,
            };
        }

        // Interrupt endpoints are not reset by usbhidd; recover from a stall here.
        if res.cc == cc::STALL && kind == EpKind::Interrupt {
            let hw = ep.hw.as_ref().unwrap();
            self.hc.reset_endpoint(hw);
            let setup = usb::Setup {
                kind: 0b0000_0010,
                request: usb::SetupReq::ClearFeature as u8,
                value: 0,
                index: u16::from(desc.address),
                length: 0,
            };
            if let Err(err) = control_on(&mut self.hc, &mut dev.ep0, setup, CtrlData::None) {
                warn!("port {}: clearing halt of endpoint {:#04x} failed: {}", port, desc.address, err);
            }
        }

        Ok(res.bytes)
    }

    /// Reads from an isochronous IN endpoint. The first read starts the stream; it runs until
    /// the data file is closed, the interface's alternate setting changes or the device goes
    /// away. A read returns as many whole packet records as fit into `buf`, each
    /// `[length: u16 LE][flags: u16 LE][length bytes of data]` with `hcd::iso_flags`, and
    /// blocks while none have arrived. Up to `ISO_QUEUE_BYTES` are buffered; older records
    /// are dropped (and the next one flagged `GAP`) if the client falls behind.
    fn iso_read(&mut self, port: PortId, num: u8, buf: &mut [u8]) -> Result<usize> {
        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
        let (address, speed) = (dev.address, dev.speed);
        let ep = dev.endpoints.get_mut(&num).ok_or(Error::new(EBADFD))?;
        let desc = ep.desc.ok_or(Error::new(EINVAL))?;
        if desc.address & 0x80 == 0 {
            warn!("port {}: isochronous OUT endpoints are not supported", port);
            return Err(Error::new(EOPNOTSUPP));
        }
        if ep.iso.is_none() {
            info!(
                "port {}: starting isochronous endpoint {} ({:#04x}), wMaxPacketSize {:#x}",
                port, num, desc.address, desc.max_packet_size
            );
            ep.iso = Some(self.hc.iso_start(
                address,
                desc.address & 0xF,
                speed,
                desc.max_packet_size,
                desc.interval,
            )?);
            ep.iso_queue.clear();
        }
        Self::iso_collect(&mut self.hc, ep);

        let mut n = 0;
        while ep.iso_queue.len() >= n + 4 {
            let len = usize::from(u16::from_le_bytes([ep.iso_queue[n], ep.iso_queue[n + 1]]));
            if n + 4 + len > buf.len() || n + 4 + len > ep.iso_queue.len() {
                break;
            }
            n += 4 + len;
        }
        // Whole records: copy them out in (at most two) slices.
        if n > 0 {
            let (a, b) = ep.iso_queue.as_slices();
            let from_a = a.len().min(n);
            buf[..from_a].copy_from_slice(&a[..from_a]);
            buf[from_a..n].copy_from_slice(&b[..n - from_a]);
            ep.iso_queue.drain(..n);
        }
        if n == 0 {
            if ep.iso_queue.len() >= 4 && buf.len() < 4 + 3072 {
                // The next record does not fit.
                return Err(Error::new(EINVAL));
            }
            self.would_block = true;
            return Err(Error::new(EWOULDBLOCK));
        }
        Ok(n)
    }

    fn iso_collect(hc: &mut H, ep: &mut EndpointState<H>) {
        const ISO_QUEUE_BYTES: usize = 4 << 20;
        let Some(stream) = ep.iso.as_mut() else {
            return;
        };
        let queue = &mut ep.iso_queue;
        let mut dropped = false;
        hc.iso_poll(stream, &mut |data, mut flags| {
            while queue.len() + 4 + data.len() > ISO_QUEUE_BYTES && queue.len() >= 4 {
                let len = usize::from(u16::from_le_bytes([queue[0], queue[1]]));
                queue.drain(..4 + len);
                dropped = true;
            }
            if dropped {
                flags |= crate::hcd::iso_flags::GAP;
                dropped = false;
            }
            queue.extend((data.len() as u16).to_le_bytes());
            queue.extend(flags.to_le_bytes());
            queue.extend(data);
        });
    }

    /// Collects the packets of all running isochronous streams (from the event loop, so the
    /// controller's ring does not run over while no read is pending). Returns whether any
    /// stream is running.
    pub fn poll_iso(&mut self) -> bool {
        let mut any = false;
        for dev in self.devices.values_mut() {
            for ep in dev.endpoints.values_mut() {
                if ep.iso.is_some() {
                    any = true;
                    Self::iso_collect(&mut self.hc, ep);
                }
            }
        }
        any
    }

    /// The client closed an endpoint's data file: stop its isochronous stream, if any.
    pub fn endpoint_closed(&mut self, port: PortId, num: u8) {
        let Some(ep) = self
            .devices
            .get_mut(&port)
            .and_then(|dev| dev.endpoints.get_mut(&num))
        else {
            return;
        };
        if let Some(stream) = ep.iso.take() {
            info!("port {}: endpoint {} closed, stopping its isochronous stream", port, num);
            self.hc.iso_stop(stream);
            ep.iso_queue.clear();
        }
    }

    /// A transfer without data stage (zero length packet) on a bulk/interrupt endpoint.
    pub fn endpoint_zero_length(&mut self, port: PortId, num: u8) -> Result<PortTransferStatus> {
        let dev = self.devices.get(&port).ok_or(Error::new(EBADFD))?;
        let desc = dev
            .endpoints
            .get(&num)
            .ok_or(Error::new(EBADFD))?
            .desc
            .ok_or(Error::new(EINVAL))?;
        let dir = if desc.address & 0x80 != 0 {
            XhciEndpCtlDirection::In
        } else {
            XhciEndpCtlDirection::Out
        };
        self.devices
            .get_mut(&port)
            .unwrap()
            .endpoints
            .get_mut(&num)
            .unwrap()
            .if_state = EndpIfState::WaitingForDataPipe {
            direction: dir,
            bytes_to_transfer: 0,
            bytes_transferred: 0,
        };
        let start = Instant::now();
        loop {
            let result = if dir == XhciEndpCtlDirection::In {
                self.endpoint_data(port, num, Some(&mut []), None)
            } else {
                self.endpoint_data(port, num, None, Some(&[]))
            };
            match result {
                Ok(_) => break,
                Err(err) if err.errno == EWOULDBLOCK => {
                    if start.elapsed() > CONTROL_TIMEOUT {
                        let dev = self.devices.get_mut(&port).ok_or(Error::new(EBADFD))?;
                        let ep = dev.endpoints.get_mut(&num).ok_or(Error::new(EBADFD))?;
                        if let (Some(hw), Some(p)) = (ep.hw.as_mut(), ep.pending.take()) {
                            self.hc.cancel(hw, p);
                        }
                        ep.if_state = EndpIfState::Init;
                        return Err(Error::new(syscall::error::ETIMEDOUT));
                    }
                    thread::yield_now();
                }
                Err(err) => return Err(err),
            }
        }
        let ep = self
            .devices
            .get_mut(&port)
            .ok_or(Error::new(EBADFD))?
            .endpoints
            .get_mut(&num)
            .ok_or(Error::new(EBADFD))?;
        match ep.if_state {
            EndpIfState::WaitingForTransferResult(status) => {
                ep.if_state = EndpIfState::Init;
                Ok(status)
            }
            _ => Err(Error::new(EIO)),
        }
    }

    // --- class drivers ---

    fn spawn_drivers(&mut self, port: PortId) -> Result<()> {
        let dev = self.devices.get(&port).ok_or(Error::new(EBADF))?;
        let dev_desc = &dev.dev_desc;
        // The first configuration with an interface some driver handles (as
        // xhcid): USB Ethernet adapters put a vendor function first.
        let config_desc = dev_desc
            .config_descs
            .iter()
            .find(|conf| {
                conf.interface_descs.iter().any(|i| {
                    i.alternate_setting == 0
                        && self.drivers_config.find(dev_desc.vendor, dev_desc.product, i).is_some()
                })
            })
            .or_else(|| dev_desc.config_descs.first());
        let Some(config_desc) = config_desc else {
            warn!("port {}: no configuration descriptor, not spawning drivers", port);
            return Err(Error::new(EBADF));
        };

        let mut spawned = Vec::new();
        for ifdesc in config_desc.interface_descs.iter() {
            if ifdesc.alternate_setting != 0 {
                continue;
            }
            let Some(driver) = self
                .drivers_config
                .find(dev_desc.vendor, dev_desc.product, ifdesc)
            else {
                info!(
                    "port {}: no driver for interface {} class {:#x}.{:#x}.{:#x}",
                    port, ifdesc.number, ifdesc.class, ifdesc.sub_class, ifdesc.protocol
                );
                continue;
            };
            let (command, args) = driver.command.split_first().ok_or(Error::new(EBADMSG))?;
            let command = if command.starts_with('/') {
                command.to_owned()
            } else {
                "/usr/lib/drivers/".to_owned() + command
            };
            let args: Vec<String> = args
                .iter()
                .map(|arg| {
                    arg.replace("$SCHEME", &self.scheme_name)
                        .replace("$PORT", &format!("{}", port))
                        .replace("$IF_NUM", &format!("{}", ifdesc.number))
                        .replace("$IF_PROTO", &format!("{}", ifdesc.protocol))
                })
                .collect();
            info!(
                "port {}: loading driver \"{}\" for interface {} class {:#x}.{:#x}.{:#x}: {} {:?}",
                port,
                driver.name,
                ifdesc.number,
                ifdesc.class,
                ifdesc.sub_class,
                ifdesc.protocol,
                command,
                args
            );
            match process::Command::new(&command)
                .args(&args)
                .stdin(process::Stdio::null())
                .spawn()
            {
                Ok(child) => spawned.push(child),
                Err(err) => error!("port {}: failed to spawn {}: {}", port, command, err),
            }
        }
        self.drivers.entry(port).or_default().extend(spawned);
        Ok(())
    }

    /// Reaps exited class driver processes.
    pub fn reap_drivers(&mut self) {
        for (port, children) in self.drivers.iter_mut() {
            children.retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    info!("port {}: driver process {} exited: {}", port, child.id(), status);
                    false
                }
                _ => true,
            });
        }
    }
}
