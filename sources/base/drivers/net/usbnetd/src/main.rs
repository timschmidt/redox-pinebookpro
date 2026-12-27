//! USB Ethernet adapters speaking CDC ECM (USB Communications Device Class,
//! Ethernet Control Model: one Ethernet frame per bulk transfer) or CDC NCM
//! (Network Control Model: frames batched in transfer blocks, see
//! [`ncm`]).
//!
//! Started by the host controller driver for a CDC ECM or NCM control
//! interface (`usbnetd <scheme> <port> <interface>`), it serves
//! `/scheme/network.<controller>.<port>`. Many adapters (Realtek RTL8153 and
//! RTL8156, ASIX AX88179A, phones in tethering mode) offer ECM or NCM
//! configurations next to their vendor protocol; the host controller driver
//! picks the first configuration something handles.
//!
//! Threads: frames are received and link notifications read on their own
//! threads (both wait on the device indefinitely) and sent from a third, so
//! the scheme never blocks on the adapter.

mod ncm;

use std::collections::VecDeque;
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, process, thread};

use driver_network::{NetworkAdapter, NetworkScheme};
use event::{EventFlags, RawEventQueue};
use log::{error, info, warn};
use ncm::NtbParams;
use xhcid_interface::{
    ConfDesc, ConfigureEndpointsReq, DeviceReqData, EndpDirection, PortId, PortReqRecipient,
    PortReqTy, PortTransferStatusKind, XhciClientHandle, XhciEndpHandle,
};

const CLASS_CDC: u8 = 0x02;
const SUBCLASS_ECM: u8 = 0x06;
const CS_INTERFACE: u8 = 0x24;
const FD_UNION: u8 = 0x06;
const FD_ETHERNET: u8 = 0x0f;

const SET_ETHERNET_PACKET_FILTER: u8 = 0x43;
const FILTER_ALL_MULTICAST: u16 = 1 << 1;
const FILTER_DIRECTED: u16 = 1 << 2;
const FILTER_BROADCAST: u16 = 1 << 3;

const NOTIFY_NETWORK_CONNECTION: u8 = 0x00;
const NOTIFY_SPEED_CHANGE: u8 = 0x2a;

/// Frames waiting for the network stack, and frames waiting to be sent.
const RX_QUEUE: usize = 256;
const TX_QUEUE: usize = 64;

fn fail(msg: String) -> ! {
    error!("usbnetd: {msg}");
    process::exit(1);
}

/// The ECM function of a configuration, from its descriptors.
struct Function {
    config: u8,
    ncm: bool,
    data_if: u8,
    /// Endpoint numbers in the host controller driver's numbering.
    notify_ep: Option<u8>,
    bulk_in: u8,
    bulk_out: u8,
    bulk_mps: usize,
    mac_string: u8,
    max_segment: usize,
}

impl Function {
    fn find(confs: &[ConfDesc], control_if: u8) -> Option<Self> {
        let with_control = |sub_class: u8| {
            confs.iter().find(|c| {
                c.interface_descs.iter().any(|i| {
                    i.number == control_if
                        && i.alternate_setting == 0
                        && i.class == CLASS_CDC
                        && i.sub_class == sub_class
                })
            })
        };
        // ECM when the device has both: the RTL8156 receives in its NCM
        // configuration but nothing it sends reaches the wire (with
        // blocks that follow the specification), while ECM works both
        // ways. Devices with only NCM use NCM.
        let conf = with_control(SUBCLASS_ECM).or_else(|| with_control(ncm::SUBCLASS_NCM))?;
        let ctl = conf
            .interface_descs
            .iter()
            .find(|i| i.number == control_if && i.alternate_setting == 0)?;
        let ncm = ctl.sub_class == ncm::SUBCLASS_NCM;
        // Class-specific descriptors follow the control interface; depending
        // on the parser they end up with it or with the configuration.
        let functional = ctl
            .unknown_descs
            .iter()
            .chain(conf.unknown_descs.iter())
            .map(|d| d.all_bytes.as_slice())
            .filter(|b| b.len() >= 3 && b[1] == CS_INTERFACE);
        let mut data_if = None;
        let mut mac_string = 0;
        let mut max_segment = 1514;
        for b in functional {
            match b[2] {
                FD_UNION if b.len() >= 5 && b[3] == control_if => data_if = Some(b[4]),
                FD_ETHERNET if b.len() >= 13 => {
                    mac_string = b[3];
                    max_segment = usize::from(u16::from_le_bytes([b[8], b[9]]));
                }
                _ => {}
            }
        }
        let data_if = data_if.unwrap_or(control_if + 1);

        // Endpoints count from 1 over all interface descriptors of the
        // configuration, in descriptor order.
        let (mut num, mut notify_ep, mut bulk_in, mut bulk_out, mut bulk_mps) =
            (0u8, None, None, None, 512);
        for i in conf.interface_descs.iter() {
            for ep in i.endpoints.iter() {
                num += 1;
                if i.number == control_if && ep.is_interrupt() && ep.direction() == EndpDirection::In {
                    notify_ep = Some(num);
                }
                if i.number == data_if && i.alternate_setting == 1 && ep.is_bulk() {
                    if ep.direction() == EndpDirection::In {
                        bulk_in = Some(num);
                        bulk_mps = usize::from(ep.max_packet_size & 0x7ff);
                    } else {
                        bulk_out = Some(num);
                    }
                }
            }
        }
        Some(Self {
            config: conf.configuration_value,
            ncm,
            data_if,
            notify_ep,
            bulk_in: bulk_in?,
            bulk_out: bulk_out?,
            bulk_mps: bulk_mps.max(64),
            mac_string,
            max_segment: max_segment.clamp(1514, 9000),
        })
    }
}

/// The MAC address string descriptor: twelve hex digits.
fn read_mac(handle: &XhciClientHandle, index: u8) -> Option<[u8; 6]> {
    if index == 0 {
        return None;
    }
    let mut head = [0u8; 2];
    handle.get_descriptor(PortReqRecipient::Device, 3, index, 0x0409, &mut head).ok()?;
    let mut full = vec![0u8; usize::from(head[0]).max(2)];
    handle.get_descriptor(PortReqRecipient::Device, 3, index, 0x0409, &mut full).ok()?;
    let text: String = full[2..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .filter_map(|c| char::from_u32(u32::from(c)))
        .collect();
    let mut mac = [0u8; 6];
    for (i, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(mac)
}

#[derive(Default)]
struct Shared {
    rx: VecDeque<Vec<u8>>,
    rx_dropped: u64,
}

struct Adapter {
    mac: [u8; 6],
    shared: Arc<Mutex<Shared>>,
    tx: SyncSender<Vec<u8>>,
    tx_dropped: u64,
}

impl NetworkAdapter for Adapter {
    fn mac_address(&mut self) -> [u8; 6] {
        self.mac
    }

    fn available_for_read(&mut self) -> usize {
        self.shared.lock().unwrap().rx.len()
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> syscall::Result<Option<usize>> {
        let Some(frame) = self.shared.lock().unwrap().rx.pop_front() else {
            return Ok(None);
        };
        let n = frame.len().min(buf.len());
        buf[..n].copy_from_slice(&frame[..n]);
        Ok(Some(n))
    }

    fn write_packet(&mut self, buf: &[u8]) -> syscall::Result<usize> {
        // Like a NIC with a full ring: drop rather than block the stack.
        match self.tx.try_send(buf.to_vec()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.tx_dropped += 1;
                if self.tx_dropped.is_power_of_two() {
                    warn!("usbnetd: transmit queue full, {} frames dropped", self.tx_dropped);
                }
            }
            Err(TrySendError::Disconnected(_)) => fail("transmit thread ended".into()),
        }
        Ok(buf.len())
    }
}

/// Traffic counters, logged every minute while they change (see stats_thread).
mod stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub static RX_TRANSFERS: AtomicU64 = AtomicU64::new(0);
    pub static RX_FRAMES: AtomicU64 = AtomicU64::new(0);
    /// Receive transfers with data but no frame in them.
    pub static RX_UNPARSED: AtomicU64 = AtomicU64::new(0);
    pub static TX_TRANSFERS: AtomicU64 = AtomicU64::new(0);
    pub static TX_FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static ERRORS: AtomicU64 = AtomicU64::new(0);

    pub fn add(counter: &AtomicU64, n: u64) -> u64 {
        counter.fetch_add(n, Relaxed) + n
    }
    pub fn snapshot() -> [u64; 6] {
        [&RX_TRANSFERS, &RX_FRAMES, &RX_UNPARSED, &TX_TRANSFERS, &TX_FRAMES, &ERRORS]
            .map(|c| c.load(Relaxed))
    }
}

fn hex_head(data: &[u8]) -> String {
    data.iter().take(32).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

fn stats_thread() {
    let mut last = stats::snapshot();
    loop {
        thread::sleep(Duration::from_secs(60));
        let now = stats::snapshot();
        if now != last {
            let [rx_t, rx_f, rx_u, tx_t, tx_f, err] = now;
            info!(
                "usbnetd: received {rx_f} frames in {rx_t} transfers ({rx_u} without frames), sent {tx_f} frames in {tx_t} transfers, {err} transfer errors"
            );
            last = now;
        }
    }
}

/// Transfer errors other than a stall mean the device is gone.
fn recover(ep: &mut XhciEndpHandle, what: &str, kind: PortTransferStatusKind) {
    stats::add(&stats::ERRORS, 1);
    warn!("usbnetd: {what}: {kind:?}, resetting the endpoint");
    if let Err(err) = ep.reset(false) {
        fail(format!("{what}: endpoint reset failed: {err}"));
    }
    thread::sleep(Duration::from_millis(10));
}

fn rx_thread(
    mut ep: XhciEndpHandle,
    len: usize,
    ncm: bool,
    shared: Arc<Mutex<Shared>>,
    mut wake: PipeWriter,
) {
    let mut buf = vec![0u8; len];
    loop {
        let status = ep
            .transfer_read(&mut buf)
            .unwrap_or_else(|err| fail(format!("receiving: {err}")));
        match status.kind {
            PortTransferStatusKind::Success | PortTransferStatusKind::ShortPacket => {}
            kind => {
                recover(&mut ep, "receiving", kind);
                continue;
            }
        }
        let n = (status.bytes_transferred as usize).min(buf.len());
        let frames = if ncm {
            ncm::parse_ntb16(&buf[..n])
        } else if n >= 14 {
            vec![0..n]
        } else {
            Vec::new()
        };
        stats::add(&stats::RX_TRANSFERS, 1);
        if frames.is_empty() {
            if n > 0 && stats::add(&stats::RX_UNPARSED, 1) <= 3 {
                info!("usbnetd: {n} bytes received without a frame: {}", hex_head(&buf[..n]));
            }
            continue;
        }
        stats::add(&stats::RX_FRAMES, frames.len() as u64);
        let was_empty = {
            let mut s = shared.lock().unwrap();
            let was_empty = s.rx.is_empty();
            for range in frames {
                if s.rx.len() >= RX_QUEUE {
                    s.rx.pop_front();
                    s.rx_dropped += 1;
                    if s.rx_dropped.is_power_of_two() {
                        warn!("usbnetd: receive queue full, {} frames dropped", s.rx_dropped);
                    }
                }
                s.rx.push_back(buf[range].to_vec());
            }
            was_empty
        };
        // The stack reads until the queue is empty: wake it only then, so
        // the pipe never fills up.
        if was_empty {
            let _ = wake.write(&[0]);
        }
    }
}

fn send(ep: &mut XhciEndpHandle, data: &[u8]) {
    let status = ep
        .transfer_write(data)
        .unwrap_or_else(|err| fail(format!("sending: {err}")));
    if !matches!(status.kind, PortTransferStatusKind::Success | PortTransferStatusKind::ShortPacket) {
        recover(ep, "sending", status.kind);
    }
}

/// NCM: sends what is queued in as few transfer blocks as fit.
fn ncm_tx_thread(mut ep: XhciEndpHandle, mps: usize, params: NtbParams, frames: Receiver<Vec<u8>>) {
    let mut queued: VecDeque<Vec<u8>> = VecDeque::new();
    let mut seq = 0u16;
    loop {
        if queued.is_empty() {
            match frames.recv() {
                Ok(f) => queued.push_back(f),
                Err(_) => return,
            }
        }
        loop {
            match frames.try_recv() {
                Ok(f) => queued.push_back(f),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let batch: Vec<&[u8]> = queued.iter().map(|f| f.as_slice()).collect();
        let n = ncm::ntb16_capacity(&batch, &params).max(1);
        let ntb = ncm::build_ntb16(seq, &batch[..n], &params, mps);
        drop(batch);
        seq = seq.wrapping_add(1);
        queued.drain(..n);
        stats::add(&stats::TX_FRAMES, n as u64);
        if stats::add(&stats::TX_TRANSFERS, 1) <= 2 {
            info!("usbnetd: sending {} bytes, {n} frames: {}", ntb.len(), hex_head(&ntb));
        }
        send(&mut ep, &ntb);
    }
}

fn tx_thread(mut ep: XhciEndpHandle, mps: usize, frames: Receiver<Vec<u8>>) {
    for mut frame in frames {
        // A transfer that fills its last packet would need a zero length
        // packet to end it; pad by a byte instead (as Linux usbnet does).
        if frame.len() % mps == 0 {
            frame.push(0);
        }
        stats::add(&stats::TX_FRAMES, 1);
        stats::add(&stats::TX_TRANSFERS, 1);
        send(&mut ep, &frame);
    }
}

fn notify_thread(mut ep: XhciEndpHandle) {
    let mut buf = [0u8; 16];
    // Adapters repeat their state every interval: log changes only.
    let (mut link, mut speed) = (None, None);
    loop {
        let status = ep
            .transfer_read(&mut buf)
            .unwrap_or_else(|err| fail(format!("reading notifications: {err}")));
        match status.kind {
            PortTransferStatusKind::Success | PortTransferStatusKind::ShortPacket => {}
            kind => {
                recover(&mut ep, "reading notifications", kind);
                continue;
            }
        }
        let n = status.bytes_transferred as usize;
        if n < 8 || buf[0] != 0xa1 {
            continue;
        }
        match buf[1] {
            NOTIFY_NETWORK_CONNECTION => {
                let up = u16::from_le_bytes([buf[2], buf[3]]) != 0;
                if link != Some(up) {
                    link = Some(up);
                    info!("usbnetd: link {}", if up { "up" } else { "down" });
                }
            }
            NOTIFY_SPEED_CHANGE if n >= 16 => {
                let down = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                let up = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
                if speed == Some((down, up)) || down == 0 {
                    continue;
                }
                speed = Some((down, up));
                info!("usbnetd: link speed {} Mbit/s down, {} Mbit/s up", down / 1_000_000, up / 1_000_000);
            }
            code => log::debug!("usbnetd: notification {code:#04x}"),
        }
    }
}

fn main() {
    const USAGE: &str = "usbnetd <scheme> <port> <interface>";
    let mut args = env::args().skip(1);
    let scheme = args.next().expect(USAGE);
    let port: PortId = args.next().expect(USAGE).parse().expect("invalid port");
    let control_if: u8 = args.next().expect(USAGE).parse().expect("invalid interface");

    let log_name = format!("{scheme}_{port}_{control_if}_net");
    common::setup_logging("net", "usb", &log_name, common::output_level(), common::file_level());

    let handle = XhciClientHandle::new(scheme.clone(), port)
        .unwrap_or_else(|err| fail(format!("opening port {port}: {err}")));
    let desc = handle
        .get_standard_descs()
        .unwrap_or_else(|err| fail(format!("reading descriptors: {err}")));
    let func = Function::find(&desc.config_descs, control_if)
        .unwrap_or_else(|| fail(format!("interface {control_if} is not a usable CDC ECM or NCM function")));

    handle
        .configure_endpoints(&ConfigureEndpointsReq {
            config_desc: func.config,
            interface_desc: Some(func.data_if),
            alternate_setting: Some(1),
            hub_ports: None,
        })
        .unwrap_or_else(|err| fail(format!("configuring: {err}")));

    // NCM: the transfer block limits. NTB16 is the format after reset.
    let ntb = func.ncm.then(|| {
        let mut b = [0u8; 28];
        handle
            .device_request(
                PortReqTy::Class,
                PortReqRecipient::Interface,
                ncm::GET_NTB_PARAMETERS,
                0,
                u16::from(control_if),
                DeviceReqData::In(&mut b),
            )
            .unwrap_or_else(|err| fail(format!("reading the NTB parameters: {err}")));
        let params = NtbParams::parse(&b).unwrap_or_else(|| fail(format!("unusable NTB parameters {b:02x?}")));
        info!("usbnetd: NCM, {params:?}");
        params
    });

    let mac = read_mac(&handle, func.mac_string).unwrap_or_else(|| {
        // Locally administered, stable per device serial number.
        let seed = desc
            .serial_str
            .as_deref()
            .unwrap_or("")
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        let b = seed.to_le_bytes();
        warn!("usbnetd: no MAC address from the device, making one up");
        [0x02, b[1], b[2], b[3], b[4], b[5]]
    });
    // Directed, broadcast and all multicast frames (IPv6 needs multicast).
    if let Err(err) = handle.device_request(
        PortReqTy::Class,
        PortReqRecipient::Interface,
        SET_ETHERNET_PACKET_FILTER,
        FILTER_DIRECTED | FILTER_BROADCAST | FILTER_ALL_MULTICAST,
        u16::from(control_if),
        DeviceReqData::NoData,
    ) {
        warn!("usbnetd: setting the packet filter: {err}");
    }
    info!(
        "usbnetd: {} {} ({:04x}:{:04x}), configuration {} ({}), MAC {}",
        desc.manufacturer_str.as_deref().unwrap_or("?"),
        desc.product_str.as_deref().unwrap_or("?"),
        desc.vendor,
        desc.product,
        func.config,
        if func.ncm { "NCM" } else { "ECM" },
        mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
    );

    let open = |num: u8| {
        handle
            .open_endpoint(num)
            .unwrap_or_else(|err| fail(format!("opening endpoint {num}: {err}")))
    };
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (wake_rx, wake_tx): (PipeReader, PipeWriter) =
        std::io::pipe().unwrap_or_else(|err| fail(format!("creating a pipe: {err}")));
    {
        let ep = open(func.bulk_in);
        let shared = shared.clone();
        let max = ntb.map_or(func.max_segment, |p| p.in_max);
        let len = max.div_ceil(func.bulk_mps) * func.bulk_mps;
        let ncm = func.ncm;
        thread::spawn(move || rx_thread(ep, len, ncm, shared, wake_tx));
    }
    let (tx, frames) = mpsc::sync_channel(TX_QUEUE);
    {
        let ep = open(func.bulk_out);
        let mps = func.bulk_mps;
        match ntb {
            Some(params) => thread::spawn(move || ncm_tx_thread(ep, mps, params, frames)),
            None => thread::spawn(move || tx_thread(ep, mps, frames)),
        };
    }
    if let Some(num) = func.notify_ep {
        let ep = open(num);
        thread::spawn(move || notify_thread(ep));
    }
    thread::spawn(stats_thread);

    let name = format!("network.{}.{}", scheme.trim_start_matches("usb."), port);
    let mut net = NetworkScheme::new_unmanaged(
        move || Adapter { mac, shared, tx, tx_dropped: 0 },
        name.clone(),
    );
    info!("usbnetd: serving /scheme/{name}");

    let queue = RawEventQueue::new().unwrap_or_else(|err| fail(format!("event queue: {err}")));
    queue
        .subscribe(net.event_handle().raw(), 0, EventFlags::READ)
        .and_then(|()| queue.subscribe(wake_rx.as_raw_fd() as usize, 1, EventFlags::READ))
        .unwrap_or_else(|err| fail(format!("subscribing to events: {err}")));
    let mut wake_rx = wake_rx;
    if let Err(err) = net.tick() {
        fail(format!("scheme: {err}"));
    }
    for event in queue {
        let event = event.unwrap_or_else(|err| fail(format!("event queue: {err}")));
        if event.user_data == 1 {
            let mut drain = [0u8; 64];
            let _ = wake_rx.read(&mut drain);
            if let Err(err) = net.notify_readers() {
                fail(format!("scheme: {err}"));
            }
        } else if let Err(err) = net.tick() {
            fail(format!("scheme: {err}"));
        }
    }
}
