//! A minimal LE host for the central role: connections, ACL fragmentation
//! and reassembly with controller flow control, the L2CAP LE fixed
//! channels (ATT, LE signaling, SMP) and link encryption.
//!
//! All controller traffic goes through [`Controller::pump`]: it handles
//! what needs no caller (completed packet credits, disconnections,
//! connection parameter requests, ATT notifications and server requests)
//! and queues ATT responses and SMP PDUs per connection for the blocking
//! request helpers ([`Controller::wait_frame`]).
//!
//! References: Bluetooth Core Specification v5.3 Vol 3 Part A (L2CAP),
//! Part F (ATT), Vol 4 Part E (HCI).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::bredr::BrLink;
use crate::gatt::{self, HidDevice, ATT_MTU};
use crate::hci::{fmt_addr, Packet, H4_ACL, OP_SET_EVENT_MASK};
use crate::Controller;

pub const CID_ATT: u16 = 0x0004;
pub const CID_SIGNAL: u16 = 0x0005;
pub const CID_SMP: u16 = 0x0006;

const EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
const EVT_ENCRYPTION_CHANGE: u8 = 0x08;
const EVT_NUM_COMPLETED_PACKETS: u8 = 0x13;
const EVT_ENCRYPTION_KEY_REFRESH: u8 = 0x30;
const EVT_LE_META: u8 = 0x3e;
const LE_CONNECTION_COMPLETE: u8 = 0x01;
const LE_CONNECTION_UPDATE_COMPLETE: u8 = 0x03;

const OP_DISCONNECT: u16 = 0x0406;
const OP_READ_BUFFER_SIZE: u16 = 0x1005;
const OP_LE_SET_EVENT_MASK: u16 = 0x2001;
const OP_LE_READ_BUFFER_SIZE: u16 = 0x2002;
const OP_LE_CREATE_CONNECTION: u16 = 0x200d;
const OP_LE_CREATE_CONNECTION_CANCEL: u16 = 0x200e;
const OP_LE_CLEAR_FILTER_ACCEPT_LIST: u16 = 0x2010;
const OP_LE_ADD_TO_FILTER_ACCEPT_LIST: u16 = 0x2011;
const OP_LE_CONNECTION_UPDATE: u16 = 0x2013;
const OP_LE_ENABLE_ENCRYPTION: u16 = 0x2019;

/// The HCI event mask: everything in the default mask and below bit 45,
/// Extended Inquiry Result (46), Encryption Key Refresh Complete (47), the
/// Secure Simple Pairing events (48-53: IO Capability Request/Response,
/// User Confirmation/Passkey Request, Remote OOB, Simple Pairing
/// Complete), User Passkey Notification (58) and LE Meta (61).
pub const EVENT_MASK: u64 =
    0x1fff_ffff_ffff | (1 << 46) | (1 << 47) | (0x3f << 48) | (1 << 58) | (1 << 61);

/// Frames kept per connection for waiters; older ones are dropped.
const MAX_QUEUED_FRAMES: usize = 64;

pub fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

pub struct Conn {
    pub handle: u16,
    pub addr: [u8; 6],
    /// 0 public, 1 random.
    pub addr_type: u8,
    pub encrypted: bool,
    /// Status of the last Encryption Change, for [`Controller::encrypt`].
    enc_status: Option<u8>,
    pub mtu: u16,
    pub name: String,
    pub bonded: bool,
    pub battery: Option<u8>,
    pub hid: Vec<HidDevice>,
    rx: Vec<u8>,
    frames: VecDeque<(u16, Vec<u8>)>,
    /// A BR/EDR (classic) link rather than LE.
    pub classic: bool,
    pub br: BrLink,
}

impl Conn {
    fn new(handle: u16, addr: [u8; 6], addr_type: u8, classic: bool) -> Self {
        Self {
            handle,
            addr,
            addr_type,
            encrypted: false,
            enc_status: None,
            mtu: 23,
            name: String::new(),
            bonded: false,
            battery: None,
            hid: Vec::new(),
            rx: Vec::new(),
            frames: VecDeque::new(),
            classic,
            br: BrLink::default(),
        }
    }

    pub fn classic(handle: u16, addr: [u8; 6]) -> Self {
        Self::new(handle, addr, 0, true)
    }
}

#[derive(Default)]
pub struct LeState {
    pub conns: Vec<Conn>,
    acl_len: usize,
    acl_slots: usize,
    inflight: usize,
    /// Status, handle and address of the last LE Connection Complete.
    conn_complete: Option<(u8, u16, [u8; 6])>,
    /// A background connection to the filter accept list is pending.
    auto_pending: bool,
    /// The devices in the filter accept list.
    auto_list: Vec<([u8; 6], u8)>,
    /// Devices disconnected on request: not reconnected automatically.
    pub auto_skip: Vec<[u8; 6]>,
    /// Connections made in the background that still need setting up.
    auto_new: Vec<u16>,
}

impl Controller {
    /// Event masks and ACL buffer sizes for LE connections.
    pub fn le_init(&mut self) -> Result<(), String> {
        self.hci.command(OP_SET_EVENT_MASK, &EVENT_MASK.to_le_bytes())?;
        // Connection Complete, Advertising Report, Connection Update
        // Complete, Read Remote Features Complete, LTK Request.
        self.hci.command(OP_LE_SET_EVENT_MASK, &0x1fu64.to_le_bytes())?;
        let r = self.hci.command(OP_LE_READ_BUFFER_SIZE, &[])?;
        let (mut len, mut slots) = if r.len() >= 4 {
            (usize::from(u16le(&r[1..3])), usize::from(r[3]))
        } else {
            (0, 0)
        };
        if len == 0 || slots == 0 {
            // Shared with BR/EDR.
            let r = self.hci.command(OP_READ_BUFFER_SIZE, &[])?;
            if r.len() >= 6 {
                len = usize::from(u16le(&r[1..3]));
                slots = usize::from(u16le(&r[4..6]));
            }
        }
        self.le.acl_len = len.max(27);
        self.le.acl_slots = slots.max(1);
        info!(
            "LE ACL buffers: {} x {} bytes",
            self.le.acl_slots, self.le.acl_len
        );
        Ok(())
    }

    pub fn conn(&self, handle: u16) -> Option<&Conn> {
        self.le.conns.iter().find(|c| c.handle == handle)
    }

    pub fn conn_mut(&mut self, handle: u16) -> Option<&mut Conn> {
        self.le.conns.iter_mut().find(|c| c.handle == handle)
    }

    pub fn conn_by_addr(&self, addr: &[u8; 6]) -> Option<&Conn> {
        self.le.conns.iter().find(|c| &c.addr == addr)
    }

    /// Handles one packet from the backlog or the controller; false if
    /// nothing arrived within `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> bool {
        let pkt = match self.hci.backlog.pop_front() {
            Some(pkt) => pkt,
            None => match self.hci.recv(timeout) {
                Some(pkt) => pkt,
                None => return false,
            },
        };
        match pkt {
            Packet::Event { code, params } => {
                log::trace!("HCI event {code:#04x} {params:02x?}");
                self.event(code, &params)
            }
            Packet::Acl(data) => self.acl(&data),
            Packet::Sco(data) => self.hfp_sco_rx(&data),
            _ => {}
        }
        true
    }

    fn event(&mut self, code: u8, p: &[u8]) {
        if self.br_event(code, p) {
            return;
        }
        match code {
            EVT_NUM_COMPLETED_PACKETS if !p.is_empty() => {
                for c in p[1..].chunks_exact(4).take(usize::from(p[0])) {
                    let handle = u16le(&c[0..2]) & 0xfff;
                    let done = usize::from(u16le(&c[2..4]));
                    if self.hfp.as_ref().is_some_and(|h| h.sco == Some(handle)) {
                        continue;
                    }
                    if self.conn(handle).is_some_and(|c| c.classic) {
                        self.br.inflight = self.br.inflight.saturating_sub(done);
                    } else {
                        self.le.inflight = self.le.inflight.saturating_sub(done);
                    }
                }
            }
            EVT_DISCONNECTION_COMPLETE if p.len() >= 4 && p[0] == 0 => {
                let handle = u16le(&p[1..3]) & 0xfff;
                self.a2dp_disconnected(handle);
                self.avrcp_disconnected(handle);
                self.hfp_disconnected(handle);
                if let Some(i) = self.le.conns.iter().position(|c| c.handle == handle) {
                    // Dropping the connection closes its HID streams.
                    let c = self.le.conns.remove(i);
                    info!(
                        "disconnected from {} (reason {:#04x})",
                        fmt_addr(&c.addr),
                        p[3]
                    );
                }
                // The controller drops packets queued for the link without
                // reporting them as completed.
                if !self.le.conns.iter().any(|c| !c.classic) {
                    self.le.inflight = 0;
                }
                if !self.le.conns.iter().any(|c| c.classic) {
                    self.br.inflight = 0;
                }
            }
            EVT_ENCRYPTION_CHANGE if p.len() >= 4 => {
                let handle = u16le(&p[1..3]) & 0xfff;
                if let Some(c) = self.conn_mut(handle) {
                    c.enc_status = Some(p[0]);
                    c.encrypted = p[0] == 0 && p[3] != 0;
                }
            }
            EVT_ENCRYPTION_KEY_REFRESH if p.len() >= 3 => {
                let handle = u16le(&p[1..3]) & 0xfff;
                if let Some(c) = self.conn_mut(handle) {
                    c.enc_status = Some(p[0]);
                    c.encrypted |= p[0] == 0;
                }
            }
            EVT_LE_META => match p.first() {
                Some(&LE_CONNECTION_COMPLETE) if p.len() >= 19 => {
                    let status = p[1];
                    let handle = u16le(&p[2..4]) & 0xfff;
                    let addr: [u8; 6] = p[6..12].try_into().unwrap();
                    self.le.conn_complete = Some((status, handle, addr));
                    if self.le.auto_pending {
                        self.le.auto_pending = false;
                        if status == 0 {
                            self.le.auto_new.push(handle);
                        }
                    }
                    if status == 0 {
                        info!(
                            "connected to {} (handle {handle}, interval {} us, timeout {} ms)",
                            fmt_addr(&addr),
                            u32::from(u16le(&p[12..14])) * 1250,
                            u32::from(u16le(&p[16..18])) * 10
                        );
                        self.le.conns.push(Conn::new(handle, addr, p[5] & 1, false));
                    }
                }
                Some(&LE_CONNECTION_UPDATE_COMPLETE) if p.len() >= 10 => {
                    debug!(
                        "connection {} parameters: status {:#04x}, interval {} us",
                        u16le(&p[2..4]) & 0xfff,
                        p[1],
                        u32::from(u16le(&p[4..6])) * 1250
                    );
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn acl(&mut self, d: &[u8]) {
        if d.len() < 4 {
            return;
        }
        let hf = u16le(&d[0..2]);
        let handle = hf & 0xfff;
        let continuing = (hf >> 12) & 3 == 0b01;
        let data = &d[4..(4 + usize::from(u16le(&d[2..4]))).min(d.len())];
        let Some(c) = self.conn_mut(handle) else {
            return;
        };
        if c.classic {
            c.br.last_activity = Some(Instant::now());
        }
        if !continuing {
            c.rx.clear();
        }
        c.rx.extend_from_slice(data);
        if c.rx.len() < 4 {
            return;
        }
        let len = usize::from(u16le(&c.rx[0..2]));
        if c.rx.len() < 4 + len {
            return;
        }
        let cid = u16le(&c.rx[2..4]);
        let payload = c.rx[4..4 + len].to_vec();
        c.rx.clear();
        log::trace!("L2CAP rx handle {handle} cid {cid:#06x}: {:02x?}", &payload[..payload.len().min(48)]);
        if c.classic {
            self.br_frame(handle, cid, payload);
            return;
        }
        match cid {
            CID_SIGNAL => self.signal(handle, &payload),
            CID_ATT if !payload.is_empty() => self.att_incoming(handle, payload),
            CID_SMP if !payload.is_empty() => self.queue_frame(handle, cid, payload),
            _ => debug!("ignoring L2CAP frame on channel {cid:#06x}"),
        }
    }

    pub fn queue_frame(&mut self, handle: u16, cid: u16, frame: Vec<u8>) {
        if let Some(c) = self.conn_mut(handle) {
            if c.frames.len() >= MAX_QUEUED_FRAMES {
                c.frames.pop_front();
            }
            c.frames.push_back((cid, frame));
        }
    }

    /// LE signaling channel: accept connection parameter updates, reject
    /// other requests.
    fn signal(&mut self, handle: u16, p: &[u8]) {
        if p.len() < 4 {
            return;
        }
        let (code, id) = (p[0], p[1]);
        let data = &p[4..];
        match code {
            // Connection Parameter Update Request
            0x12 if data.len() >= 8 => {
                debug!(
                    "peer asks for interval {}-{} x 1.25 ms, latency {}, timeout {} x 10 ms",
                    u16le(&data[0..2]),
                    u16le(&data[2..4]),
                    u16le(&data[4..6]),
                    u16le(&data[6..8])
                );
                let _ = self.send_l2cap(handle, CID_SIGNAL, &[0x13, id, 2, 0, 0, 0]);
                let mut cmd = handle.to_le_bytes().to_vec();
                cmd.extend_from_slice(&data[0..8]);
                cmd.extend_from_slice(&[0, 0, 0, 0]);
                let _ = self.hci.send_command(OP_LE_CONNECTION_UPDATE, &cmd);
            }
            // Responses and rejects need no answer.
            0x01 | 0x13 | 0x15 | 0x17 | 0x19 | 0x1b => {}
            _ => {
                // Command Reject: command not understood.
                let _ = self.send_l2cap(handle, CID_SIGNAL, &[0x01, id, 2, 0, 0, 0]);
            }
        }
    }

    /// ATT PDUs from the server: notifications go to HID streams, server
    /// requests get answers (we have no attributes), responses are queued.
    fn att_incoming(&mut self, handle: u16, p: Vec<u8>) {
        let op = p[0];
        match op {
            // Handle Value Notification / Indication
            0x1b | 0x1d => {
                if op == 0x1d {
                    let _ = self.send_l2cap(handle, CID_ATT, &[0x1e]);
                }
                if p.len() >= 3 {
                    let attr = u16le(&p[1..3]);
                    if let Some(c) = self.conn_mut(handle) {
                        gatt::notify(c, attr, &p[3..]);
                    }
                }
            }
            // Exchange MTU Request
            0x02 if p.len() >= 3 => {
                let mut rsp = vec![0x03];
                rsp.extend_from_slice(&ATT_MTU.to_le_bytes());
                let _ = self.send_l2cap(handle, CID_ATT, &rsp);
                let peer = u16le(&p[1..3]);
                if let Some(c) = self.conn_mut(handle) {
                    c.mtu = peer.clamp(23, ATT_MTU);
                }
            }
            // Commands need no response.
            _ if op & 0x40 != 0 => {}
            // Other requests: we have an empty attribute database.
            0x04 | 0x06 | 0x08 | 0x0a | 0x0c | 0x0e | 0x10 | 0x12 | 0x16 | 0x18 | 0x20 => {
                let attr = if p.len() >= 3 { [p[1], p[2]] } else { [0, 0] };
                // Attribute Not Found for discovery, Invalid Handle otherwise.
                let code = if matches!(op, 0x04 | 0x06 | 0x08 | 0x10) { 0x0a } else { 0x01 };
                let _ = self.send_l2cap(handle, CID_ATT, &[0x01, op, attr[0], attr[1], code]);
            }
            _ => self.queue_frame(handle, CID_ATT, p),
        }
    }

    /// Waits until the controller has a free ACL buffer in the LE or the
    /// BR/EDR pool.
    fn wait_credit(&mut self, classic: bool) {
        // Credits that arrived while someone else waited.
        let mut i = 0;
        while i < self.hci.backlog.len() {
            if matches!(&self.hci.backlog[i], Packet::Event { code: EVT_NUM_COMPLETED_PACKETS, .. }) {
                if let Some(Packet::Event { code, params }) = self.hci.backlog.remove(i) {
                    self.event(code, &params);
                }
            } else {
                i += 1;
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (inflight, slots) = if classic {
                (self.br.inflight, self.br.acl_slots)
            } else {
                (self.le.inflight, self.le.acl_slots)
            };
            if inflight < slots {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                warn!("no ACL buffer credits for 2 s; assuming they were lost");
                if classic {
                    self.br.inflight = 0;
                } else {
                    self.le.inflight = 0;
                }
                break;
            }
            match self.hci.recv(left) {
                Some(Packet::Event {
                    code: EVT_NUM_COMPLETED_PACKETS,
                    params,
                }) => self.event(EVT_NUM_COMPLETED_PACKETS, &params),
                Some(other) => self.hci.backlog.push_back(other),
                None => {}
            }
        }
    }

    /// Sends an L2CAP frame, fragmented into ACL packets.
    /// Sends on a fixed channel or, on classic links, our dynamic channel
    /// `cid` (addressed to the peer's CID for it).
    pub fn send_l2cap(&mut self, handle: u16, cid: u16, payload: &[u8]) -> Result<(), String> {
        let cid = self.remote_cid(handle, cid);
        log::trace!("L2CAP tx handle {handle} cid {cid:#06x}: {:02x?}", &payload[..payload.len().min(48)]);
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        frame.extend_from_slice(&cid.to_le_bytes());
        frame.extend_from_slice(payload);
        let classic = self.conn(handle).is_some_and(|c| c.classic);
        if classic {
            if let Some(c) = self.conn_mut(handle) {
                c.br.last_activity = Some(Instant::now());
            }
        }
        let acl_len = if classic { self.br.acl_len } else { self.le.acl_len };
        for (i, chunk) in frame.chunks(acl_len.max(27)).enumerate() {
            self.wait_credit(classic);
            // Packet boundary: first non-flushable (00), then continuing (01).
            let hf = handle | if i == 0 { 0 } else { 0x1000 };
            let mut pkt = Vec::with_capacity(5 + chunk.len());
            pkt.push(H4_ACL);
            pkt.extend_from_slice(&hf.to_le_bytes());
            pkt.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            pkt.extend_from_slice(chunk);
            self.hci.send(&pkt)?;
            if classic {
                self.br.inflight += 1;
            } else {
                self.le.inflight += 1;
            }
        }
        Ok(())
    }

    /// The next queued frame on `cid` for which `want` is true, pumping
    /// until it arrives.
    pub fn wait_frame(
        &mut self,
        handle: u16,
        cid: u16,
        timeout: Duration,
        mut want: impl FnMut(&[u8]) -> bool,
    ) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let Some(c) = self.conn_mut(handle) else {
                return Err("disconnected".into());
            };
            if let Some(i) = c.frames.iter().position(|(fc, f)| *fc == cid && want(f)) {
                return Ok(c.frames.remove(i).unwrap().1);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timed out waiting on L2CAP channel {cid}"));
            }
            self.pump(left.min(Duration::from_millis(100)));
        }
    }

    /// Drops queued frames of a connection (before a new exchange).
    pub fn clear_frames(&mut self, handle: u16, cid: u16) {
        if let Some(c) = self.conn_mut(handle) {
            c.frames.retain(|(fc, _)| *fc != cid);
        }
    }

    /// Stops the background connection attempt (before scans and explicit
    /// connections; [`Controller::auto_connect_tick`] restarts it).
    pub fn auto_cancel(&mut self) {
        if !self.le.auto_pending {
            return;
        }
        self.le.conn_complete = None;
        // Fails with Command Disallowed if a connection just completed.
        let _ = self.hci.command(OP_LE_CREATE_CONNECTION_CANCEL, &[]);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.le.auto_pending && Instant::now() < deadline {
            self.pump(Duration::from_millis(50));
        }
        if self.le.auto_pending {
            warn!("background connection did not end after cancel");
            self.le.auto_pending = false;
        }
        self.le.conn_complete = None;
    }

    /// Keeps a background connection open to bonded devices that are not
    /// connected (they advertise when they wake up), and sets up devices
    /// that connected that way.
    pub fn auto_connect_tick(&mut self, bonds: &[crate::smp::Bond]) {
        for handle in std::mem::take(&mut self.le.auto_new) {
            if let Err(err) = crate::gatt::setup(self, handle) {
                warn!("setting up background connection {handle}: {err}");
                if self.conn(handle).is_some() {
                    let _ = self.le_disconnect(handle);
                }
            }
        }
        let want: Vec<([u8; 6], u8)> = bonds
            .iter()
            .filter(|b| self.conn_by_addr(&b.addr).is_none() && !self.le.auto_skip.contains(&b.addr))
            .map(|b| (b.addr, b.addr_type))
            .collect();
        if self.le.auto_pending && want == self.le.auto_list {
            return;
        }
        self.auto_cancel();
        self.le.auto_list = want.clone();
        if want.is_empty() {
            return;
        }
        let result = (|| -> Result<(), String> {
            self.hci.command(OP_LE_CLEAR_FILTER_ACCEPT_LIST, &[])?;
            for (addr, ty) in &want {
                let mut p = vec![*ty];
                p.extend_from_slice(addr);
                self.hci.command(OP_LE_ADD_TO_FILTER_ACCEPT_LIST, &p)?;
            }
            // Scan 10 ms of every 100 ms (the radio is shared with Wi-Fi),
            // filter accept list, public own address.
            let mut p = vec![0xa0, 0x00, 0x10, 0x00, 0x01, 0x00];
            p.extend_from_slice(&[0; 6]);
            p.push(0x00);
            p.extend_from_slice(&[0x06, 0x00, 0x0c, 0x00, 0x00, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x00, 0x00]);
            self.hci.command(OP_LE_CREATE_CONNECTION, &p)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.le.auto_pending = true;
                debug!("waiting for {} bonded device(s) to advertise", want.len());
            }
            Err(err) => {
                warn!("background connection: {err}");
                self.le.auto_list.clear();
            }
        }
    }

    /// Connects to an advertising device; returns the connection handle.
    pub fn le_connect(&mut self, addr: [u8; 6], addr_type: u8) -> Result<u16, String> {
        if let Some(c) = self.conn_by_addr(&addr) {
            return Ok(c.handle);
        }
        self.auto_cancel();
        self.le.conn_complete = None;
        // Scan interval 60 ms, window 30 ms, no filter list, public own
        // address, connection interval 7.5-15 ms, no latency, supervision
        // timeout 2 s.
        let mut p = vec![0x60, 0x00, 0x30, 0x00, 0x00, addr_type & 1];
        p.extend_from_slice(&addr);
        p.push(0x00);
        p.extend_from_slice(&[0x06, 0x00, 0x0c, 0x00, 0x00, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x00, 0x00]);
        self.hci.command(OP_LE_CREATE_CONNECTION, &p)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut cancelled = false;
        loop {
            if let Some((status, handle, a)) = self.le.conn_complete.take() {
                if status == 0 && a == addr {
                    return Ok(handle);
                }
                if status != 0 {
                    return Err(if cancelled {
                        "the device did not answer (is it advertising?)".into()
                    } else {
                        format!("connection failed with status {status:#04x}")
                    });
                }
            }
            if Instant::now() >= deadline {
                if cancelled {
                    return Err("connection attempt did not end".into());
                }
                // The cancelled attempt ends with a Connection Complete
                // (status Unknown Connection Identifier).
                let _ = self.hci.command(OP_LE_CREATE_CONNECTION_CANCEL, &[]);
                cancelled = true;
                continue;
            }
            self.pump(Duration::from_millis(100));
        }
    }

    pub fn le_disconnect(&mut self, handle: u16) -> Result<(), String> {
        let mut p = handle.to_le_bytes().to_vec();
        p.push(0x13); // Remote User Terminated Connection
        self.hci.command(OP_DISCONNECT, &p)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.conn(handle).is_some() {
            if Instant::now() >= deadline {
                return Err("disconnect did not complete".into());
            }
            self.pump(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Starts link encryption with `ltk` and waits for the result.
    pub fn encrypt(&mut self, handle: u16, ltk: &[u8; 16], ediv: u16, rand: &[u8; 8]) -> Result<(), String> {
        if let Some(c) = self.conn_mut(handle) {
            c.enc_status = None;
        }
        let mut p = handle.to_le_bytes().to_vec();
        p.extend_from_slice(rand);
        p.extend_from_slice(&ediv.to_le_bytes());
        p.extend_from_slice(ltk);
        self.hci.command(OP_LE_ENABLE_ENCRYPTION, &p)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let Some(c) = self.conn(handle) else {
                return Err("disconnected during encryption".into());
            };
            match c.enc_status {
                Some(0) if c.encrypted => return Ok(()),
                Some(status) => return Err(format!("encryption failed with status {status:#04x}")),
                None => {}
            }
            if Instant::now() >= deadline {
                return Err("encryption timed out".into());
            }
            self.pump(Duration::from_millis(100));
        }
    }
}
