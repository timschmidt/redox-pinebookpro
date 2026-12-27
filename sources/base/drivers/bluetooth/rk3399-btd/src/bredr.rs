//! BR/EDR (classic) host for HID devices: paging, Secure Simple Pairing
//! with stored link keys, encryption, L2CAP connection-oriented channels,
//! an SDP client (to read the HID report descriptor and channel PSMs) and
//! the HID control and interrupt channels.
//!
//! Like the LE side, all controller traffic goes through
//! [`Controller::pump`]. Pairing events, incoming connections and L2CAP
//! signaling are answered there, so a bonded device can reconnect by
//! itself: it pages us (page scan is on), opens its HID channels and its
//! input reports go to a `usbhidd --stream` started from the stored report
//! descriptor.
//!
//! Pairing uses IO capability DisplayYesNo without MITM protection: Just
//! Works with mice and most devices; keyboards that want a passkey get
//! one shown in the log and in `/scheme/bluetooth/pairing`, to be typed
//! on the keyboard followed by Enter.
//!
//! References: Bluetooth Core Specification v5.3 Vol 3 Part A (L2CAP),
//! Part B (SDP), Part C 5.2 (SSP), Vol 4 Part E (HCI); HID Profile 1.1.

use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::gatt::{uses_report_ids, HidDevice};
use crate::hci::fmt_addr;
use crate::le::u16le;
use crate::smp::parse_addr;
use crate::Controller;

pub const BOND_FILE: &str = "/var/lib/bluetooth/bredr-bonds";

pub const EVT_CONNECTION_COMPLETE: u8 = 0x03;
pub const EVT_CONNECTION_REQUEST: u8 = 0x04;
pub const EVT_AUTH_COMPLETE: u8 = 0x06;
pub const EVT_PIN_CODE_REQUEST: u8 = 0x16;
pub const EVT_LINK_KEY_REQUEST: u8 = 0x17;
pub const EVT_LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const EVT_IO_CAP_REQUEST: u8 = 0x31;
pub const EVT_IO_CAP_RESPONSE: u8 = 0x32;
pub const EVT_USER_CONFIRM_REQUEST: u8 = 0x33;
pub const EVT_USER_PASSKEY_REQUEST: u8 = 0x34;
pub const EVT_SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
pub const EVT_USER_PASSKEY_NOTIFICATION: u8 = 0x3b;

const OP_CREATE_CONNECTION: u16 = 0x0405;
const OP_ACCEPT_CONNECTION: u16 = 0x0409;
const OP_REJECT_CONNECTION: u16 = 0x040a;
const OP_LINK_KEY_REPLY: u16 = 0x040b;
const OP_LINK_KEY_NEG_REPLY: u16 = 0x040c;
const OP_PIN_CODE_REPLY: u16 = 0x040d;
const OP_AUTH_REQUESTED: u16 = 0x0411;
const OP_SET_CONN_ENCRYPTION: u16 = 0x0413;
const OP_IO_CAP_REPLY: u16 = 0x042b;
const OP_USER_CONFIRM_REPLY: u16 = 0x042c;
const OP_USER_PASSKEY_NEG_REPLY: u16 = 0x042f;
const OP_WRITE_LOCAL_NAME: u16 = 0x0c13;
const OP_WRITE_PAGE_TIMEOUT: u16 = 0x0c18;
const OP_WRITE_SCAN_ENABLE: u16 = 0x0c1a;
const OP_WRITE_INQUIRY_SCAN_ACTIVITY: u16 = 0x0c1e;
const OP_WRITE_INQUIRY_SCAN_TYPE: u16 = 0x0c43;
const OP_WRITE_CLASS_OF_DEVICE: u16 = 0x0c24;
const OP_WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0c56;
const OP_READ_BUFFER_SIZE: u16 = 0x1005;
const OP_SNIFF_MODE: u16 = 0x0803;
const OP_EXIT_SNIFF_MODE: u16 = 0x0804;
const OP_WRITE_DEFAULT_LINK_POLICY: u16 = 0x080f;
const EVT_MODE_CHANGE: u8 = 0x14;
/// Idle classic links go to sniff mode after this long without traffic:
/// an active link polls every few slots, and on this combined chip that
/// air time comes out of Wi-Fi (an idle connected headset cut TCP
/// throughput about tenfold).
const SNIFF_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
/// Sniff interval bounds in 0.625 ms slots (250-500 ms): the latency of
/// the first packet after a quiet spell (AVRCP, AT commands).
const SNIFF_MIN: u16 = 400;
const SNIFF_MAX: u16 = 800;

pub const CID_BR_SIGNAL: u16 = 0x0001;
const FIRST_DYNAMIC_CID: u16 = 0x0040;
const PSM_SDP: u16 = 0x0001;
pub const PSM_HID_CONTROL: u16 = 0x0011;
pub const PSM_HID_INTERRUPT: u16 = 0x0013;
/// Our L2CAP receive MTU (reassembly has no fixed limit).
const L2CAP_MTU: u16 = 1024;

/// DisplayYesNo: a keyboard (KeyboardOnly) gets passkey entry.
const IO_CAPABILITY: u8 = 0x01;
/// General Bonding, no MITM protection.
const AUTH_REQ: u8 = 0x04;
/// Computer, laptop.
const CLASS_OF_DEVICE: [u8; 3] = [0x0c, 0x01, 0x00];

const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(60);

/// A stored BR/EDR bond, with what is needed to restart HID without SDP.
#[derive(Clone, Debug)]
pub struct BrBond {
    pub addr: [u8; 6],
    pub link_key: [u8; 16],
    pub key_type: u8,
    pub control_psm: u16,
    pub interrupt_psm: u16,
    pub descriptor: Vec<u8>,
    pub name: String,
}

fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s == "-" {
        return Some(Vec::new());
    }
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

impl BrBond {
    fn to_line(&self) -> String {
        format!(
            "{} {} {} {:#06x} {:#06x} {} {}",
            fmt_addr(&self.addr),
            hex(&self.link_key),
            self.key_type,
            self.control_psm,
            self.interrupt_psm,
            hex(&self.descriptor),
            self.name
        )
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut it = line.splitn(7, ' ');
        let psm = |s: &str| u16::from_str_radix(s.trim_start_matches("0x"), 16).ok();
        Some(Self {
            addr: parse_addr(it.next()?)?,
            link_key: unhex(it.next()?)?.try_into().ok()?,
            key_type: it.next()?.parse().ok()?,
            control_psm: psm(it.next()?)?,
            interrupt_psm: psm(it.next()?)?,
            descriptor: unhex(it.next()?)?,
            name: it.next().unwrap_or("").to_string(),
        })
    }
}

pub fn load_bonds() -> Vec<BrBond> {
    match std::fs::read_to_string(BOND_FILE) {
        Ok(s) => s.lines().filter_map(BrBond::from_line).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn save_bonds(bonds: &[BrBond]) {
    let text: String = bonds.iter().map(|b| b.to_line() + "\n").collect();
    let dir = std::path::Path::new(BOND_FILE).parent().unwrap();
    let result = std::fs::create_dir_all(dir).and_then(|()| {
        let tmp = format!("{BOND_FILE}.new");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, BOND_FILE)
    });
    if let Err(err) = result {
        warn!("cannot save {BOND_FILE}: {err}");
    }
}

fn update_bond(addr: [u8; 6], f: impl FnOnce(&mut BrBond)) {
    let mut bonds = load_bonds();
    let i = match bonds.iter().position(|b| b.addr == addr) {
        Some(i) => i,
        None => {
            bonds.push(BrBond {
                addr,
                link_key: [0; 16],
                key_type: 0,
                control_psm: PSM_HID_CONTROL,
                interrupt_psm: PSM_HID_INTERRUPT,
                descriptor: Vec::new(),
                name: String::new(),
            });
            bonds.len() - 1
        }
    };
    f(&mut bonds[i]);
    save_bonds(&bonds);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChanState {
    /// Our Connection Request is out.
    Connecting,
    /// Connected; exchanging configuration.
    Config,
    Open,
    /// Refused or disconnected (the result code).
    Failed(u16),
}

#[derive(Debug)]
struct Chan {
    local: u16,
    remote: u16,
    psm: u16,
    state: ChanState,
    /// The peer accepted our configuration.
    ours_done: bool,
    /// We accepted the peer's configuration.
    theirs_done: bool,
    /// Identifier of our pending Connection Request (0: the peer opened
    /// the channel).
    conn_id: u8,
    /// The largest payload the peer receives (its configured MTU).
    remote_mtu: u16,
}

/// BR/EDR state of a classic connection.
#[derive(Debug, Default)]
pub struct BrLink {
    chans: Vec<Chan>,
    next_cid: u16,
    next_id: u8,
    /// Status of the last Authentication Complete.
    auth_status: Option<u8>,
    /// Interrupt channel carrying input reports to `Conn::hid`.
    interrupt_cid: Option<u16>,
    control_cid: Option<u16>,
    /// Last ACL traffic either way (None: none yet).
    pub last_activity: Option<Instant>,
    /// The link is in sniff mode (Mode Change).
    pub sniff: bool,
    /// When we last asked for sniff mode (the peer may refuse).
    sniff_asked: Option<Instant>,
}

impl BrLink {
    fn alloc_cid(&mut self) -> u16 {
        if self.next_cid < FIRST_DYNAMIC_CID {
            self.next_cid = FIRST_DYNAMIC_CID;
        }
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1).max(FIRST_DYNAMIC_CID);
        cid
    }

    fn alloc_id(&mut self) -> u8 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn chan(&mut self, local: u16) -> Option<&mut Chan> {
        self.chans.iter_mut().find(|c| c.local == local)
    }
}

/// Controller-wide BR/EDR state.
#[derive(Default)]
pub struct BrState {
    pub acl_len: usize,
    pub acl_slots: usize,
    /// SCO data packet length the controller takes.
    pub sco_len: usize,
    pub inflight: usize,
    /// Status, handle and address of the last Connection Complete.
    conn_complete: Option<(u8, u16, [u8; 6])>,
    /// Address we are paging (its Connection Complete is ours).
    paging: Option<[u8; 6]>,
    /// Connections a bonded device opened that still need securing.
    incoming_new: Vec<u16>,
    /// The passkey to type on the keyboard being paired.
    pub passkey: Option<(String, u32)>,
    /// Until when we answer inquiries and accept connections from devices
    /// we have no bond with, so they can pair with us.
    pub discoverable_until: Option<Instant>,
}

/// Longest discoverable window.
pub const MAX_DISCOVERABLE_SECS: u64 = 3600;

/// Command Reject reasons.
const REJECT_NOT_UNDERSTOOD: u16 = 0x0000;

impl Controller {
    /// Secure Simple Pairing, our name and class, page scan (bonded devices
    /// reconnect by paging us) and the BR/EDR ACL buffers.
    pub fn bredr_init(&mut self) -> Result<(), String> {
        self.hci.command(OP_WRITE_SIMPLE_PAIRING_MODE, &[1])?;
        self.hci.command(OP_WRITE_CLASS_OF_DEVICE, &CLASS_OF_DEVICE)?;
        let mut name = [0u8; 248];
        let local = b"Pinebook Pro (Redox)";
        name[..local.len()].copy_from_slice(local);
        self.hci.command(OP_WRITE_LOCAL_NAME, &name)?;
        // Page scan only: connectable, not discoverable.
        self.hci.command(OP_WRITE_SCAN_ENABLE, &[0x02])?;
        // Page for up to 10.24 s (0x4000 slots), twice the default.
        self.hci.command(OP_WRITE_PAGE_TIMEOUT, &0x4000u16.to_le_bytes())?;
        let r = self.hci.command(OP_READ_BUFFER_SIZE, &[])?;
        if r.len() >= 6 {
            self.br.acl_len = usize::from(u16le(&r[1..3]));
            self.br.acl_slots = usize::from(u16le(&r[4..6]));
            self.br.sco_len = usize::from(r[3]);
        }
        self.br.acl_len = self.br.acl_len.max(27);
        self.br.acl_slots = self.br.acl_slots.max(1);
        // Allow role switch and sniff mode on new links.
        if let Err(err) = self.hci.command(OP_WRITE_DEFAULT_LINK_POLICY, &0x0005u16.to_le_bytes()) {
            warn!("default link policy: {err}");
        }
        // Hands-free voice over HCI rather than the PCM pins: routing 1
        // (transport), other fields unused for it.
        if let Err(err) = self.hci.command(crate::hfp::OP_WRITE_SCO_PCM_INT_PARAM, &[0x01, 0x00, 0x00, 0x00, 0x00]) {
            warn!("SCO routing to HCI: {err}; no hands-free audio");
        }
        info!("BR/EDR ACL buffers: {} x {} bytes", self.br.acl_slots, self.br.acl_len);
        Ok(())
    }

    /// BR/EDR events, from [`Controller::pump`]; false if not one of ours.
    pub fn br_event(&mut self, code: u8, p: &[u8]) -> bool {
        match code {
            EVT_CONNECTION_COMPLETE if p.len() >= 11 => {
                let status = p[0];
                let handle = u16le(&p[1..3]) & 0xfff;
                let addr: [u8; 6] = p[3..9].try_into().unwrap();
                if p[9] != 1 {
                    // Not an ACL link (SCO).
                    return true;
                }
                let ours = self.br.paging == Some(addr);
                if ours {
                    self.br.conn_complete = Some((status, handle, addr));
                }
                if status == 0 {
                    info!(
                        "BR/EDR connection {} {} (handle {handle})",
                        if ours { "to" } else { "from" },
                        fmt_addr(&addr)
                    );
                    self.le.conns.push(crate::le::Conn::classic(handle, addr));
                    if !ours {
                        self.br.incoming_new.push(handle);
                    }
                } else if !ours {
                    debug!("incoming connection from {} failed: {status:#04x}", fmt_addr(&addr));
                }
            }
            crate::hfp::EVT_SYNC_CONN_COMPLETE => self.hfp_sync_complete(p),
            EVT_MODE_CHANGE if p.len() >= 6 => {
                let handle = u16le(&p[1..3]) & 0xfff;
                if p[0] == 0 {
                    let sniff = p[3] == 2;
                    debug!("link {handle}: {} mode", if sniff { "sniff" } else { "active" });
                    if let Some(c) = self.conn_mut(handle) {
                        c.br.sniff = sniff;
                    }
                }
            }
            EVT_CONNECTION_REQUEST if p.len() >= 10 && p[9] != 1 => {
                // A voice link (SCO or eSCO) from a hands-free headset.
                let addr: [u8; 6] = p[0..6].try_into().unwrap();
                if !self.hfp_sync_request(addr) {
                    let mut cmd = addr.to_vec();
                    cmd.push(0x0f);
                    let _ = self.hci.send_command(OP_REJECT_CONNECTION, &cmd);
                }
            }
            EVT_CONNECTION_REQUEST if p.len() >= 10 => {
                let addr: [u8; 6] = p[0..6].try_into().unwrap();
                let bond = load_bonds().into_iter().find(|b| b.addr == addr);
                let pairable = self.br.discoverable_until.is_some();
                if p[9] == 1 && (bond.is_some() || pairable) {
                    if bond.is_some() {
                        info!("accepting a connection from bonded {}", fmt_addr(&addr));
                    } else {
                        info!("accepting a connection from {} (discoverable)", fmt_addr(&addr));
                    }
                    let mut cmd = addr.to_vec();
                    // Become central for HID devices (a HID host usually is);
                    // stay peripheral for audio devices and computers, which
                    // may not allow the role switch.
                    let hid = bond.is_some_and(|b| !b.descriptor.is_empty());
                    cmd.push(if hid { 0x00 } else { 0x01 });
                    let _ = self.hci.send_command(OP_ACCEPT_CONNECTION, &cmd);
                } else {
                    debug!("rejecting a connection from {} (type {})", fmt_addr(&addr), p[9]);
                    let mut cmd = addr.to_vec();
                    cmd.push(0x0f); // Connection Rejected due to Unacceptable BD_ADDR
                    let _ = self.hci.send_command(OP_REJECT_CONNECTION, &cmd);
                }
            }
            EVT_AUTH_COMPLETE if p.len() >= 3 => {
                let handle = u16le(&p[1..3]) & 0xfff;
                if let Some(c) = self.conn_mut(handle) {
                    c.br.auth_status = Some(p[0]);
                }
            }
            EVT_LINK_KEY_REQUEST if p.len() >= 6 => {
                let addr: [u8; 6] = p[0..6].try_into().unwrap();
                match load_bonds().into_iter().find(|b| b.addr == addr && b.link_key != [0; 16]) {
                    Some(b) => {
                        let mut cmd = addr.to_vec();
                        cmd.extend_from_slice(&b.link_key);
                        let _ = self.hci.send_command(OP_LINK_KEY_REPLY, &cmd);
                    }
                    None => {
                        let _ = self.hci.send_command(OP_LINK_KEY_NEG_REPLY, &addr);
                    }
                }
            }
            EVT_LINK_KEY_NOTIFICATION if p.len() >= 23 => {
                let addr: [u8; 6] = p[0..6].try_into().unwrap();
                let key: [u8; 16] = p[6..22].try_into().unwrap();
                let ty = p[22];
                info!("new link key for {} (type {ty})", fmt_addr(&addr));
                update_bond(addr, |b| {
                    b.link_key = key;
                    b.key_type = ty;
                });
                if let Some(c) = self.le.conns.iter_mut().find(|c| c.classic && c.addr == addr) {
                    c.bonded = true;
                }
            }
            EVT_PIN_CODE_REQUEST if p.len() >= 6 => {
                // Legacy pairing (pre-2.1 devices): the usual fixed PIN.
                let mut cmd = p[0..6].to_vec();
                cmd.push(4);
                let mut pin = [0u8; 16];
                pin[..4].copy_from_slice(b"0000");
                cmd.extend_from_slice(&pin);
                let _ = self.hci.send_command(OP_PIN_CODE_REPLY, &cmd);
            }
            EVT_IO_CAP_REQUEST if p.len() >= 6 => {
                let mut cmd = p[0..6].to_vec();
                cmd.extend_from_slice(&[IO_CAPABILITY, 0x00, AUTH_REQ]);
                let _ = self.hci.send_command(OP_IO_CAP_REPLY, &cmd);
            }
            EVT_IO_CAP_RESPONSE if p.len() >= 9 => {
                debug!(
                    "{}: IO capability {}, auth requirements {:#04x}",
                    fmt_addr(&p[0..6].try_into().unwrap()),
                    p[6],
                    p[8]
                );
            }
            EVT_USER_CONFIRM_REQUEST if p.len() >= 6 => {
                // Numeric comparison or Just Works: nobody to ask; accept.
                let _ = self.hci.send_command(OP_USER_CONFIRM_REPLY, &p[0..6]);
            }
            EVT_USER_PASSKEY_REQUEST if p.len() >= 6 => {
                // We display; we never enter one.
                let _ = self.hci.send_command(OP_USER_PASSKEY_NEG_REPLY, &p[0..6]);
            }
            EVT_USER_PASSKEY_NOTIFICATION if p.len() >= 10 => {
                let addr = fmt_addr(&p[0..6].try_into().unwrap());
                let key = u32::from_le_bytes([p[6], p[7], p[8], p[9]]);
                info!("pairing {addr}: type {key:06} on its keyboard, then Enter");
                self.br.passkey = Some((addr, key));
            }
            EVT_SIMPLE_PAIRING_COMPLETE if p.len() >= 7 => {
                self.br.passkey = None;
                if p[0] != 0 {
                    warn!("pairing with {} failed: {:#04x}", fmt_addr(&p[1..7].try_into().unwrap()), p[0]);
                }
            }
            _ => return false,
        }
        true
    }

    /// An L2CAP frame on a classic connection, from [`Controller::pump`].
    pub fn br_frame(&mut self, handle: u16, cid: u16, payload: Vec<u8>) {
        if cid == CID_BR_SIGNAL {
            // A C-frame can carry several commands.
            let mut rest = &payload[..];
            while rest.len() >= 4 {
                let len = 4 + usize::from(u16le(&rest[2..4]));
                if rest.len() < len {
                    break;
                }
                self.br_signal(handle, &rest[..len]);
                rest = &rest[len..];
            }
            return;
        }
        let Some(c) = self.conn_mut(handle) else { return };
        if c.br.interrupt_cid == Some(cid) {
            // DATA | Input
            if payload.first() == Some(&0xa1) && payload.len() > 1 {
                let addr = c.addr;
                if let Some(hid) = c.hid.first_mut() {
                    hid.feed(&addr, &payload[1..]);
                }
            }
            return;
        }
        if c.br.control_cid == Some(cid) {
            // HID_CONTROL VIRTUAL_CABLE_UNPLUG: the device forgets us.
            if payload.first() == Some(&0x15) {
                let addr = c.addr;
                info!("{} unplugged the virtual cable: forgetting it", fmt_addr(&addr));
                let mut bonds = load_bonds();
                bonds.retain(|b| b.addr != addr);
                save_bonds(&bonds);
                return;
            }
        }
        if self.a2dp_frame(handle, cid, &payload)
            || self.avrcp_frame(handle, cid, &payload)
            || self.hfp_frame(handle, cid, &payload)
        {
            return;
        }
        let Some(c) = self.conn_mut(handle) else { return };
        // An SDP channel the peer opened (conn_id 0) goes to our server.
        let incoming_sdp = c.br.chans.iter().any(|ch| ch.local == cid && ch.psm == PSM_SDP && ch.conn_id == 0);
        if incoming_sdp {
            self.sdp_server(handle, cid, &payload);
        } else {
            self.queue_frame(handle, cid, payload);
        }
    }

    fn send_signal(&mut self, handle: u16, code: u8, id: u8, data: &[u8]) {
        let mut cmd = vec![code, id];
        cmd.extend_from_slice(&(data.len() as u16).to_le_bytes());
        cmd.extend_from_slice(data);
        let _ = self.send_l2cap(handle, CID_BR_SIGNAL, &cmd);
    }

    fn send_config_request(&mut self, handle: u16, local: u16) {
        let Some(c) = self.conn_mut(handle) else { return };
        let id = c.br.alloc_id();
        let Some(remote) = c.br.chan(local).map(|ch| ch.remote) else { return };
        let mut data = remote.to_le_bytes().to_vec();
        data.extend_from_slice(&[0, 0]); // flags
        data.extend_from_slice(&[0x01, 0x02]); // MTU option
        data.extend_from_slice(&L2CAP_MTU.to_le_bytes());
        self.send_signal(handle, 0x04, id, &data);
    }

    fn br_signal(&mut self, handle: u16, p: &[u8]) {
        let (code, id) = (p[0], p[1]);
        let d = &p[4..];
        match code {
            // Connection Request
            0x02 if d.len() >= 4 => {
                let (psm, remote) = (u16le(&d[0..2]), u16le(&d[2..4]));
                let Some(c) = self.conn_mut(handle) else { return };
                let addr = c.addr;
                let bond = load_bonds().into_iter().find(|b| b.addr == addr);
                // A reconnecting device opens the standard HID PSMs.
                let is_control = bond.as_ref().is_some_and(|b| psm == PSM_HID_CONTROL || psm == b.control_psm);
                let is_interrupt = bond.as_ref().is_some_and(|b| psm == PSM_HID_INTERRUPT || psm == b.interrupt_psm);
                let is_avdtp = psm == crate::a2dp::PSM_AVDTP && bond.is_some();
                let is_avctp = psm == crate::avrcp::PSM_AVCTP && bond.is_some();
                let is_rfcomm = psm == crate::rfcomm::PSM_RFCOMM && bond.is_some();
                let allowed = psm == PSM_SDP || is_control || is_interrupt || is_avdtp || is_avctp || is_rfcomm;
                let Some(c) = self.conn_mut(handle) else { return };
                if !allowed {
                    debug!("refusing L2CAP PSM {psm:#06x} from {}", fmt_addr(&addr));
                    let mut rsp = 0u16.to_le_bytes().to_vec();
                    rsp.extend_from_slice(&remote.to_le_bytes());
                    rsp.extend_from_slice(&[0x02, 0x00, 0x00, 0x00]); // PSM not supported
                    self.send_signal(handle, 0x03, id, &rsp);
                    return;
                }
                let local = c.br.alloc_cid();
                c.br.chans.push(Chan {
                    local,
                    remote,
                    psm,
                    state: ChanState::Config,
                    ours_done: false,
                    theirs_done: false,
                    conn_id: 0,
                    remote_mtu: 672,
                });
                if is_control {
                    c.br.control_cid = Some(local);
                } else if is_interrupt {
                    c.br.interrupt_cid = Some(local);
                }
                debug!("{} opened PSM {psm:#06x} (cid {local:#06x})", fmt_addr(&addr));
                let mut rsp = local.to_le_bytes().to_vec();
                rsp.extend_from_slice(&remote.to_le_bytes());
                rsp.extend_from_slice(&[0, 0, 0, 0]); // success
                self.send_signal(handle, 0x03, id, &rsp);
                self.send_config_request(handle, local);
                if is_avdtp {
                    self.a2dp_incoming_channel(handle, local);
                } else if is_avctp {
                    self.avrcp_incoming_channel(handle, local);
                } else if is_rfcomm {
                    self.hfp_incoming_channel(handle, local);
                }
            }
            // Connection Response
            0x03 if d.len() >= 8 => {
                let (dcid, scid, result) = (u16le(&d[0..2]), u16le(&d[2..4]), u16le(&d[4..6]));
                let Some(c) = self.conn_mut(handle) else { return };
                let Some(ch) = c.br.chan(scid).filter(|ch| ch.state == ChanState::Connecting && ch.conn_id == id) else {
                    return;
                };
                match result {
                    0 => {
                        ch.remote = dcid;
                        ch.state = ChanState::Config;
                        self.send_config_request(handle, scid);
                    }
                    1 => {} // pending
                    r => ch.state = ChanState::Failed(r),
                }
            }
            // Configuration Request
            0x04 if d.len() >= 4 => {
                let (dcid, flags) = (u16le(&d[0..2]), u16le(&d[2..4]));
                let Some(c) = self.conn_mut(handle) else { return };
                let Some(ch) = c.br.chan(dcid) else {
                    // Command Reject: invalid CID.
                    let mut rej = 0x0002u16.to_le_bytes().to_vec();
                    rej.extend_from_slice(&dcid.to_le_bytes());
                    rej.extend_from_slice(&0u16.to_le_bytes());
                    self.send_signal(handle, 0x01, id, &rej);
                    return;
                };
                let remote = ch.remote;
                // Accept whatever the peer asks (basic mode); note its MTU.
                let mut opts = &d[4..];
                while opts.len() >= 2 {
                    let (ty, len) = (opts[0] & 0x7f, usize::from(opts[1]));
                    if opts.len() < 2 + len {
                        break;
                    }
                    if ty == 0x01 && len == 2 {
                        ch.remote_mtu = u16le(&opts[2..4]).max(48);
                    }
                    opts = &opts[2 + len..];
                }
                let continuing = flags & 1 != 0;
                if !continuing {
                    ch.theirs_done = true;
                }
                let mut rsp = remote.to_le_bytes().to_vec();
                rsp.extend_from_slice(&(flags & 1).to_le_bytes());
                rsp.extend_from_slice(&[0, 0]); // success
                self.send_signal(handle, 0x05, id, &rsp);
                self.br_check_open(handle, dcid);
            }
            // Configuration Response
            0x05 if d.len() >= 6 => {
                let (scid, result) = (u16le(&d[0..2]), u16le(&d[4..6]));
                let Some(c) = self.conn_mut(handle) else { return };
                let Some(ch) = c.br.chan(scid) else { return };
                if result == 0 {
                    ch.ours_done = true;
                    self.br_check_open(handle, scid);
                } else {
                    warn!("L2CAP configuration of cid {scid:#06x} refused ({result})");
                    ch.state = ChanState::Failed(0x100 | result);
                }
            }
            // Disconnection Request
            0x06 if d.len() >= 4 => {
                let (dcid, scid) = (u16le(&d[0..2]), u16le(&d[2..4]));
                self.br_drop_chan(handle, dcid);
                let mut rsp = dcid.to_le_bytes().to_vec();
                rsp.extend_from_slice(&scid.to_le_bytes());
                self.send_signal(handle, 0x07, id, &rsp);
            }
            // Disconnection Response
            0x07 if d.len() >= 4 => self.br_drop_chan(handle, u16le(&d[2..4])),
            // Echo Request
            0x08 => self.send_signal(handle, 0x09, id, d),
            // Information Request
            0x0a if d.len() >= 2 => {
                let ty = u16le(&d[0..2]);
                let mut rsp = ty.to_le_bytes().to_vec();
                match ty {
                    // Extended features: none (basic mode only).
                    2 => {
                        rsp.extend_from_slice(&[0, 0]);
                        rsp.extend_from_slice(&0u32.to_le_bytes());
                    }
                    // Fixed channels: signaling only.
                    3 => {
                        rsp.extend_from_slice(&[0, 0]);
                        rsp.extend_from_slice(&0x02u64.to_le_bytes());
                    }
                    _ => rsp.extend_from_slice(&[1, 0]), // not supported
                }
                self.send_signal(handle, 0x0b, id, &rsp);
            }
            // Responses and rejects we do not wait for.
            0x01 | 0x09 | 0x0b => {}
            _ => self.send_signal(handle, 0x01, id, &REJECT_NOT_UNDERSTOOD.to_le_bytes()),
        }
    }

    fn br_check_open(&mut self, handle: u16, local: u16) {
        let Some(c) = self.conn_mut(handle) else { return };
        let Some(ch) = c.br.chan(local) else { return };
        if ch.state != ChanState::Config || !ch.ours_done || !ch.theirs_done {
            return;
        }
        ch.state = ChanState::Open;
        let incoming = ch.conn_id == 0;
        debug!("L2CAP channel {local:#06x} (PSM {:#06x}) open", ch.psm);
        // A device that reconnected by itself: start HID once its
        // interrupt channel is up.
        if incoming && c.br.interrupt_cid == Some(local) && c.hid.is_empty() {
            let addr = c.addr;
            if let Some(b) = load_bonds().into_iter().find(|b| b.addr == addr && !b.descriptor.is_empty()) {
                match HidDevice::spawn(&b.name, &b.descriptor, Vec::new(), uses_report_ids(&b.descriptor)) {
                    Ok(hid) => {
                        info!("{} {:?} reconnected: HID started", fmt_addr(&addr), b.name);
                        if let Some(c) = self.conn_mut(handle) {
                            c.name = b.name.clone();
                            c.hid = vec![hid];
                        }
                    }
                    Err(err) => warn!("HID for {}: {err}", fmt_addr(&addr)),
                }
            }
        }
    }

    fn br_drop_chan(&mut self, handle: u16, local: u16) {
        self.a2dp_chan_closed(handle, local);
        self.avrcp_chan_closed(handle, local);
        self.hfp_chan_closed(handle, local);
        let Some(c) = self.conn_mut(handle) else { return };
        c.br.chans.retain(|ch| ch.local != local);
        if c.br.interrupt_cid == Some(local) {
            c.br.interrupt_cid = None;
            // Closes the usbhidd stream.
            c.hid.clear();
        }
        if c.br.control_cid == Some(local) {
            c.br.control_cid = None;
        }
    }

    /// Opens an L2CAP channel to `psm`; returns our CID.
    pub(crate) fn br_open(&mut self, handle: u16, psm: u16) -> Result<u16, String> {
        let c = self.conn_mut(handle).ok_or("disconnected")?;
        let local = c.br.alloc_cid();
        let id = c.br.alloc_id();
        c.br.chans.push(Chan {
            local,
            remote: 0,
            psm,
            state: ChanState::Connecting,
            ours_done: false,
            theirs_done: false,
            conn_id: id,
            remote_mtu: 672,
        });
        let mut req = psm.to_le_bytes().to_vec();
        req.extend_from_slice(&local.to_le_bytes());
        self.send_signal(handle, 0x02, id, &req);
        let deadline = Instant::now() + SIGNAL_TIMEOUT;
        loop {
            let c = self.conn_mut(handle).ok_or("disconnected")?;
            match c.br.chan(local).map(|ch| ch.state) {
                Some(ChanState::Open) => return Ok(local),
                Some(ChanState::Failed(r)) => {
                    c.br.chans.retain(|ch| ch.local != local);
                    return Err(format!("PSM {psm:#06x} refused (result {r:#06x})"));
                }
                None => return Err(format!("PSM {psm:#06x} closed")),
                _ => {}
            }
            if Instant::now() >= deadline {
                c.br.chans.retain(|ch| ch.local != local);
                return Err(format!("PSM {psm:#06x}: no answer"));
            }
            self.pump(Duration::from_millis(50));
        }
    }

    pub(crate) fn br_close(&mut self, handle: u16, local: u16) {
        let Some(c) = self.conn_mut(handle) else { return };
        let id = c.br.alloc_id();
        let Some(remote) = c.br.chan(local).map(|ch| ch.remote) else { return };
        let mut req = remote.to_le_bytes().to_vec();
        req.extend_from_slice(&local.to_le_bytes());
        self.send_signal(handle, 0x06, id, &req);
        self.br_drop_chan(handle, local);
    }

    /// Pages a device (with its page scan mode and clock offset from an
    /// inquiry, if known); returns the connection handle.
    pub(crate) fn br_page(&mut self, addr: [u8; 6], page: Option<(u8, u16)>) -> Result<u16, String> {
        if let Some(c) = self.conn_by_addr(&addr) {
            return Ok(c.handle);
        }
        self.auto_cancel();
        self.br.conn_complete = None;
        self.br.paging = Some(addr);
        let (psrm, clock) = page.unwrap_or((0x01, 0));
        let mut cmd = addr.to_vec();
        // DM1/DH1/DM3/DH3/DM5/DH5, page scan mode, clock offset, allow role
        // switch.
        cmd.extend_from_slice(&[0x18, 0xcc, psrm, 0x00]);
        cmd.extend_from_slice(&clock.to_le_bytes());
        cmd.push(0x01);
        let result = (|| {
            self.hci.command(OP_CREATE_CONNECTION, &cmd)?;
            // The page timeout is 10.24 s (bredr_init).
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if let Some((status, handle, _)) = self.br.conn_complete.take() {
                    return match status {
                        0 => Ok(handle),
                        0x04 => Err("the device did not answer (page timeout)".to_string()),
                        s => Err(format!("connection failed with status {s:#04x}")),
                    };
                }
                if Instant::now() >= deadline {
                    return Err("connection attempt did not end".into());
                }
                self.pump(Duration::from_millis(100));
            }
        })();
        self.br.paging = None;
        result
    }

    /// Authenticates (pairing if there is no stored key) and encrypts.
    pub(crate) fn br_secure(&mut self, handle: u16) -> Result<(), String> {
        if self.conn(handle).ok_or("disconnected")?.encrypted {
            return Ok(());
        }
        if let Some(c) = self.conn_mut(handle) {
            c.br.auth_status = None;
        }
        self.hci.command(OP_AUTH_REQUESTED, &handle.to_le_bytes())?;
        let deadline = Instant::now() + PAIRING_TIMEOUT;
        loop {
            let c = self.conn(handle).ok_or("disconnected during pairing")?;
            match c.br.auth_status {
                Some(0) => break,
                Some(s) => return Err(format!("authentication failed with status {s:#04x}")),
                None => {}
            }
            if Instant::now() >= deadline {
                return Err("authentication timed out".into());
            }
            self.pump(Duration::from_millis(100));
        }
        if self.conn(handle).ok_or("disconnected")?.encrypted {
            return Ok(());
        }
        let mut cmd = handle.to_le_bytes().to_vec();
        cmd.push(1);
        self.hci.command(OP_SET_CONN_ENCRYPTION, &cmd)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let c = self.conn(handle).ok_or("disconnected during encryption")?;
            if c.encrypted {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("encryption timed out".into());
            }
            self.pump(Duration::from_millis(100));
        }
    }

    /// One SDP ServiceSearchAttribute transaction for the HID service, with
    /// continuations; returns the concatenated attribute lists.
    /// The peer's CID for our dynamic channel `local` on a classic link
    /// (other CIDs are returned unchanged).
    pub(crate) fn remote_cid(&self, handle: u16, local: u16) -> u16 {
        match self.conn(handle) {
            Some(c) if c.classic && local >= FIRST_DYNAMIC_CID => {
                c.br.chans.iter().find(|ch| ch.local == local).map_or(local, |ch| ch.remote)
            }
            _ => local,
        }
    }

    /// The MTU the peer configured for our channel `local`.
    pub(crate) fn chan_mtu(&self, handle: u16, local: u16) -> u16 {
        self.conn(handle)
            .and_then(|c| c.br.chans.iter().find(|ch| ch.local == local))
            .map_or(672, |ch| ch.remote_mtu)
    }

    /// Whether the channel is open (both configurations done).
    pub(crate) fn chan_open(&self, handle: u16, local: u16) -> bool {
        self.conn(handle)
            .and_then(|c| c.br.chans.iter().find(|ch| ch.local == local))
            .is_some_and(|ch| ch.state == ChanState::Open)
    }

    fn sdp_query(&mut self, handle: u16, cid: u16, uuid: u16) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut cont: Vec<u8> = vec![0];
        for tid in 1u16..=32 {
            let mut params = vec![0x35, 0x03, 0x19];
            params.extend_from_slice(&uuid.to_be_bytes());
            params.extend_from_slice(&0x0200u16.to_be_bytes()); // max bytes per response
            params.extend_from_slice(&[0x35, 0x05, 0x0a, 0x00, 0x00, 0xff, 0xff]); // all attributes
            params.extend_from_slice(&cont);
            let mut pdu = vec![0x06];
            pdu.extend_from_slice(&tid.to_be_bytes());
            pdu.extend_from_slice(&(params.len() as u16).to_be_bytes());
            pdu.extend_from_slice(&params);
            self.clear_frames(handle, cid);
            self.send_l2cap(handle, cid, &pdu)?;
            let rsp = self.wait_frame(handle, cid, SIGNAL_TIMEOUT, |f| f.len() >= 5)?;
            if rsp[0] == 0x01 {
                return Err(format!("SDP error {:#06x}", u16::from_be_bytes([rsp[5], rsp[6]])));
            }
            if rsp[0] != 0x07 || rsp.len() < 7 {
                return Err(format!("unexpected SDP PDU {:#04x}", rsp[0]));
            }
            let count = usize::from(u16::from_be_bytes([rsp[5], rsp[6]]));
            let body = rsp.get(7..7 + count).ok_or("short SDP response")?;
            out.extend_from_slice(body);
            let c = rsp.get(7 + count..).ok_or("no continuation state")?;
            let clen = usize::from(*c.first().ok_or("no continuation state")?);
            if clen == 0 {
                return Ok(out);
            }
            cont = c.get(..1 + clen).ok_or("bad continuation state")?.to_vec();
        }
        Err("SDP response too long".into())
    }

    /// Answers SDP requests from a peer (our A2DP source record).
    fn sdp_server(&mut self, handle: u16, cid: u16, req: &[u8]) {
        let rsp = crate::sdpd::respond(req);
        let _ = self.send_l2cap(handle, cid, &rsp);
    }

    /// The attribute lists of the peer's records with service class `uuid`.
    pub(crate) fn sdp_records(&mut self, handle: u16, uuid: u16) -> Result<Vec<u8>, String> {
        let cid = self.br_open(handle, PSM_SDP)?;
        let lists = self.sdp_query(handle, cid, uuid);
        self.br_close(handle, cid);
        lists
    }

    /// Reads the HID record: report descriptor, control and interrupt PSMs
    /// and service name.
    fn sdp_hid_record(&mut self, handle: u16) -> Result<(Vec<u8>, u16, u16, String), String> {
        let lists = self.sdp_records(handle, 0x1124)?;
        let (elem, _) = sdp::parse(&lists).ok_or("malformed SDP attribute lists")?;
        let records = elem.seq().ok_or("SDP attribute lists are not a sequence")?;
        for rec in records {
            let Some(attrs) = rec.seq() else { continue };
            let get = |id: u64| -> Option<&sdp::Elem> {
                attrs.chunks_exact(2).find(|kv| kv[0].uint() == Some(id)).map(|kv| &kv[1])
            };
            let descriptor = get(0x0206)
                .and_then(|l| l.seq())
                .and_then(|l| l.iter().find_map(|d| {
                    let d = d.seq()?;
                    (d.first()?.uint()? == 0x22).then(|| d.get(1)?.bytes())?
                }));
            let Some(descriptor) = descriptor else { continue };
            let psm_of = |list: &sdp::Elem| -> Option<u16> {
                list.seq()?.iter().find_map(|p| {
                    let p = p.seq()?;
                    (p.first()?.uuid()? == 0x0100).then(|| p.get(1)?.uint())?
                }).map(|v| v as u16)
            };
            let control = get(0x0004).and_then(psm_of).unwrap_or(PSM_HID_CONTROL);
            let interrupt = get(0x000d)
                .and_then(|l| l.seq()?.first().and_then(psm_of))
                .unwrap_or(PSM_HID_INTERRUPT);
            let name = get(0x0100)
                .and_then(|n| n.bytes())
                .map(|b| String::from_utf8_lossy(&b).trim_end_matches('\0').to_string())
                .unwrap_or_default();
            return Ok((descriptor, control, interrupt, name));
        }
        Err("the device has no HID service".into())
    }

    /// Connects to a classic HID device, pairs if needed and starts HID:
    /// the `connect` operation for BR/EDR devices.
    pub fn br_connect(&mut self, addr: [u8; 6], page: Option<(u8, u16)>) -> Result<String, String> {
        let handle = self.br_page(addr, page)?;
        let result = self.br_setup(handle, true);
        if result.is_err() && self.conn(handle).is_some() {
            let _ = self.le_disconnect(handle);
        }
        result
    }

    /// Secures a classic connection and, when we connected, opens HID.
    fn br_setup(&mut self, handle: u16, outgoing: bool) -> Result<String, String> {
        let addr = self.conn(handle).ok_or("disconnected")?.addr;
        self.br_secure(handle)?;
        if let Some(c) = self.conn_mut(handle) {
            c.bonded = true;
        }
        info!("link to {} authenticated and encrypted", fmt_addr(&addr));
        if !outgoing {
            return Ok(format!("{} reconnected", fmt_addr(&addr)));
        }
        if self.conn(handle).is_some_and(|c| !c.hid.is_empty()) {
            return Ok(format!("{} already set up", fmt_addr(&addr)));
        }
        let (descriptor, control, interrupt, name) = match self.sdp_hid_record(handle) {
            Ok(r) => r,
            // Headphones and speakers: an A2DP sink.
            Err(err) if err.contains("no HID service") => {
                update_bond(addr, |_| {});
                return self.a2dp_connect(handle);
            }
            Err(err) => return Err(err),
        };
        info!(
            "{} {name:?}: HID report descriptor {} bytes, PSMs {control:#06x}/{interrupt:#06x}",
            fmt_addr(&addr),
            descriptor.len()
        );
        update_bond(addr, |b| {
            b.control_psm = control;
            b.interrupt_psm = interrupt;
            b.descriptor = descriptor.clone();
            b.name = name.clone();
        });
        let ctl_cid = self.br_open(handle, control)?;
        if let Some(c) = self.conn_mut(handle) {
            c.br.control_cid = Some(ctl_cid);
        }
        let int_cid = self.br_open(handle, interrupt)?;
        let hid = HidDevice::spawn(&name, &descriptor, Vec::new(), uses_report_ids(&descriptor))?;
        let c = self.conn_mut(handle).ok_or("disconnected")?;
        c.br.interrupt_cid = Some(int_cid);
        c.name = name.clone();
        c.hid = vec![hid];
        Ok(format!("{} {name:?}: HID started", fmt_addr(&addr)))
    }

    /// Answers inquiries (and accepts connections from unknown devices)
    /// for `secs` seconds; 0 turns that off. Page scan stays on.
    pub fn set_discoverable(&mut self, secs: u64) -> Result<(), String> {
        let secs = secs.min(MAX_DISCOVERABLE_SECS);
        if secs > 0 {
            // Scan 22.5 ms every 640 ms, interlaced (both train halves),
            // in place of 11.25 ms every 1.28 s: the radio shares its time
            // with Wi-Fi, and inquiries from other devices last only a few
            // seconds.
            let mut activity = 0x0400u16.to_le_bytes().to_vec();
            activity.extend_from_slice(&0x0024u16.to_le_bytes());
            self.hci.command(OP_WRITE_INQUIRY_SCAN_ACTIVITY, &activity)?;
            self.hci.command(OP_WRITE_INQUIRY_SCAN_TYPE, &[0x01])?;
        }
        self.hci.command(OP_WRITE_SCAN_ENABLE, &[if secs > 0 { 0x03 } else { 0x02 }])?;
        self.br.discoverable_until =
            (secs > 0).then(|| Instant::now() + Duration::from_secs(secs));
        if secs > 0 {
            info!("discoverable for {secs} s");
        } else {
            info!("no longer discoverable");
        }
        Ok(())
    }

    /// Seconds left in the discoverable window.
    pub fn discoverable_secs(&self) -> u64 {
        self.br
            .discoverable_until
            .map_or(0, |t| t.saturating_duration_since(Instant::now()).as_secs())
    }

    /// Secures connections bonded devices opened (from the pump thread).
    /// Takes a link out of sniff mode before audio starts.
    pub fn br_wake(&mut self, handle: u16) {
        let Some(c) = self.conn_mut(handle) else { return };
        c.br.last_activity = Some(Instant::now());
        if c.br.sniff {
            let _ = self.hci.send_command(OP_EXIT_SNIFF_MODE, &handle.to_le_bytes());
        }
    }

    /// Puts quiet classic links into sniff mode, wakes busy ones.
    fn br_sniff_tick(&mut self) {
        let audio = |c: &Self, handle: u16| {
            c.a2dp.as_ref().is_some_and(|a| a.handle == handle && a.streaming && !a.idle)
                || c.hfp.as_ref().is_some_and(|h| h.handle == handle && h.sco.is_some())
        };
        let links: Vec<(u16, bool, bool, Option<Instant>, Option<Instant>, bool)> = self
            .le
            .conns
            .iter()
            .filter(|c| c.classic)
            .map(|c| (c.handle, c.br.sniff, !c.hid.is_empty(), c.br.last_activity, c.br.sniff_asked, c.encrypted))
            .collect();
        for (handle, sniff, hid, last, asked, encrypted) in links {
            let busy = audio(self, handle);
            if busy {
                if sniff {
                    let _ = self.hci.send_command(OP_EXIT_SNIFF_MODE, &handle.to_le_bytes());
                }
                continue;
            }
            // Keyboards and mice manage their own power modes.
            let quiet = last.is_none_or(|t| t.elapsed() >= SNIFF_AFTER);
            let retry = asked.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(30));
            if sniff || hid || !encrypted || !quiet || !retry {
                continue;
            }
            let mut p = handle.to_le_bytes().to_vec();
            p.extend_from_slice(&SNIFF_MAX.to_le_bytes());
            p.extend_from_slice(&SNIFF_MIN.to_le_bytes());
            p.extend_from_slice(&4u16.to_le_bytes()); // attempt
            p.extend_from_slice(&1u16.to_le_bytes()); // timeout
            let _ = self.hci.send_command(OP_SNIFF_MODE, &p);
            if let Some(c) = self.conn_mut(handle) {
                c.br.sniff_asked = Some(Instant::now());
            }
        }
    }

    pub fn br_tick(&mut self) {
        self.br_sniff_tick();
        if self.br.discoverable_until.is_some_and(|t| Instant::now() >= t) {
            if let Err(err) = self.set_discoverable(0) {
                warn!("ending the discoverable window: {err}");
            }
        }
        for handle in std::mem::take(&mut self.br.incoming_new) {
            if self.conn(handle).is_none() {
                continue;
            }
            if let Err(err) = self.br_setup(handle, false) {
                warn!("securing incoming connection {handle}: {err}");
                if self.conn(handle).is_some() {
                    let _ = self.le_disconnect(handle);
                }
            }
        }
    }
}

/// SDP data elements (big-endian).
mod sdp {
    #[derive(Debug)]
    pub enum Elem {
        Uint(u64),
        Uuid(u32),
        Bytes(Vec<u8>),
        Seq(Vec<Elem>),
        Other,
    }

    impl Elem {
        pub fn uint(&self) -> Option<u64> {
            match self {
                Elem::Uint(v) => Some(*v),
                _ => None,
            }
        }
        pub fn uuid(&self) -> Option<u32> {
            match self {
                Elem::Uuid(v) => Some(*v),
                _ => None,
            }
        }
        pub fn bytes(&self) -> Option<Vec<u8>> {
            match self {
                Elem::Bytes(v) => Some(v.clone()),
                _ => None,
            }
        }
        pub fn seq(&self) -> Option<&[Elem]> {
            match self {
                Elem::Seq(v) => Some(v),
                _ => None,
            }
        }
    }

    fn be(b: &[u8]) -> u64 {
        b.iter().fold(0, |a, x| (a << 8) | u64::from(*x))
    }

    /// Parses one element; returns it and the bytes used.
    pub fn parse(b: &[u8]) -> Option<(Elem, usize)> {
        let hdr = *b.first()?;
        let (ty, size) = (hdr >> 3, hdr & 7);
        let (len, start) = match size {
            0..=4 if ty == 0 => (0, 1),
            0..=4 => (1usize << size, 1),
            5 => (usize::from(*b.get(1)?), 2),
            6 => (be(b.get(1..3)?) as usize, 3),
            _ => (be(b.get(1..5)?) as usize, 5),
        };
        let data = b.get(start..start + len)?;
        let elem = match ty {
            1 | 2 if len <= 8 => Elem::Uint(be(data)),
            3 => match len {
                2 | 4 => Elem::Uuid(be(data) as u32),
                // 128-bit: the 32-bit part of a base UUID.
                16 => Elem::Uuid(be(&data[0..4]) as u32),
                _ => Elem::Other,
            },
            4 | 8 => Elem::Bytes(data.to_vec()),
            6 | 7 => {
                let mut items = Vec::new();
                let mut rest = data;
                while !rest.is_empty() {
                    let (e, used) = parse(rest)?;
                    items.push(e);
                    rest = &rest[used..];
                }
                Elem::Seq(items)
            }
            _ => Elem::Other,
        };
        Some((elem, start + len))
    }
}
