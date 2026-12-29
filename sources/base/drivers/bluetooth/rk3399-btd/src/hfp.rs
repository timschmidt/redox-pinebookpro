//! Hands-free profile, audio gateway role: a Bluetooth headset (the
//! hands-free unit) opens RFCOMM to our server channel and runs the AT
//! dialogue ([`crate::hfp_at`]); voice then flows over a SCO link that we
//! open while something has `/scheme/bluetooth/voice` open.
//!
//! Voice is CVSD, which the controller transcodes: over HCI it is 16-bit
//! little-endian mono PCM at 8 kHz in both directions. The BCM4345C5
//! routes SCO to its PCM pins by default; `bredr_init` points it at the
//! HCI transport (vendor command 0xfc1c).
//!
//! `/scheme/bluetooth/voice`: reads return the headset's microphone, writes
//! go to its speaker (silence is sent when nothing was written).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::hci::{fmt_addr, H4_SCO};
use crate::hfp_at::{battchg, Ag};
use crate::rfcomm::{self, DISC, DM, MCC_FCOFF, MCC_FCON, MCC_MSC, MCC_NSC, MCC_PN, MCC_RLS, MCC_RPN, MCC_TEST, RX_CREDITS, SABM, UA, UIH};
use crate::Controller;

/// Our RFCOMM server channel (published in the SDP record).
pub const AG_CHANNEL: u8 = 3;

pub const OP_WRITE_SCO_PCM_INT_PARAM: u16 = 0xfc1c;
const OP_SETUP_SYNC_CONN: u16 = 0x0428;
const OP_ACCEPT_SYNC_CONN: u16 = 0x0429;
pub const EVT_SYNC_CONN_COMPLETE: u8 = 0x2c;
/// Input coding linear, 16-bit two's complement, CVSD air coding.
const VOICE_SETTING: u16 = 0x0060;
/// 8 kHz, 16-bit mono.
const BYTES_PER_SEC: u32 = 16_000;
/// Voice buffered beyond this is dropped (0.5 s).
const MAX_BUFFERED: usize = 8_000;

/// Voice shared with the scheme, which must not wait for the controller.
pub struct Voice {
    /// A SCO link is up.
    pub active: bool,
    /// From the headset's microphone.
    pub rx: VecDeque<u8>,
    /// For the headset's speaker.
    pub tx: VecDeque<u8>,
}

pub static VOICE: Mutex<Voice> = Mutex::new(Voice { active: false, rx: VecDeque::new(), tx: VecDeque::new() });

fn voice() -> std::sync::MutexGuard<'static, Voice> {
    VOICE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_active(active: bool) {
    let mut v = voice();
    v.active = active;
    v.rx.clear();
    v.tx.clear();
}

/// The hands-free connection with one headset.
pub struct Hfp {
    pub handle: u16,
    pub addr: [u8; 6],
    cid: u16,
    mux_open: bool,
    dlci: Option<u8>,
    dlc_open: bool,
    cfc: bool,
    tx_credits: u32,
    /// Credits the headset still holds from us.
    rx_left: u32,
    frame: usize,
    pending: VecDeque<u8>,
    pub ag: Ag,
    /// The SCO link's handle.
    pub sco: Option<u16>,
    sco_failed: Option<u8>,
    sco_next: Option<Instant>,
    /// SCO bytes received and sent.
    pub sco_rx: u64,
    pub sco_tx: u64,
}

impl Hfp {
    pub fn describe(&self) -> String {
        let gain = |g: Option<u8>| g.map_or("-".to_string(), |g| g.to_string());
        format!(
            "slc={} hf_features={:#x} speaker={} mic={} sco={} rx={} tx={}",
            u8::from(self.ag.slc),
            self.ag.hf_features,
            gain(self.ag.speaker_gain),
            gain(self.ag.mic_gain),
            u8::from(self.sco.is_some()),
            self.sco_rx,
            self.sco_tx
        )
    }
}

fn battery_level() -> u8 {
    std::fs::read_to_string("/scheme/power/battery")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("capacity=")?.trim().parse::<u8>().ok()))
        .map_or(5, battchg)
}

impl Controller {
    fn hfp_for(&mut self, handle: u16) -> Option<&mut Hfp> {
        self.hfp.as_mut().filter(|h| h.handle == handle)
    }

    /// The headset opened an RFCOMM channel (L2CAP PSM 3) to us.
    pub fn hfp_incoming_channel(&mut self, handle: u16, local: u16) {
        let Some(addr) = self.conn(handle).map(|c| c.addr) else { return };
        if self.hfp.as_ref().is_some_and(|h| h.handle != handle) {
            warn!("hands-free already in use; ignoring RFCOMM from {}", fmt_addr(&addr));
            return;
        }
        debug!("RFCOMM session from {}", fmt_addr(&addr));
        self.hfp = Some(Hfp {
            handle,
            addr,
            cid: local,
            mux_open: false,
            dlci: None,
            dlc_open: false,
            cfc: false,
            tx_credits: 0,
            rx_left: 0,
            frame: usize::from(rfcomm::MAX_FRAME),
            pending: VecDeque::new(),
            ag: Ag::new(battery_level()),
            sco: None,
            sco_failed: None,
            sco_next: None,
            sco_rx: 0,
            sco_tx: 0,
        });
    }

    pub fn hfp_chan_closed(&mut self, handle: u16, local: u16) {
        if self.hfp_for(handle).is_some_and(|h| h.cid == local) {
            self.hfp_end(handle, "RFCOMM closed");
        }
    }

    /// A link went down: the headset's ACL link or our SCO link.
    pub fn hfp_disconnected(&mut self, handle: u16) {
        if self.hfp.as_ref().is_some_and(|h| h.sco == Some(handle)) {
            info!("hands-free audio closed");
            if let Some(h) = self.hfp.as_mut() {
                h.sco = None;
                h.sco_next = None;
            }
            set_active(false);
        } else if self.hfp_for(handle).is_some() {
            self.hfp_end(handle, "disconnected");
        }
    }

    fn hfp_end(&mut self, handle: u16, why: &str) {
        let Some(h) = self.hfp.take_if(|h| h.handle == handle) else { return };
        info!("hands-free with {} ended ({why})", fmt_addr(&h.addr));
        if let Some(sco) = h.sco {
            let mut p = sco.to_le_bytes().to_vec();
            p.push(0x13);
            let _ = self.hci.send_command(0x0406, &p);
        }
        set_active(false);
    }

    fn rfcomm_send(&mut self, handle: u16, frame: &[u8]) {
        let Some(cid) = self.hfp_for(handle).map(|h| h.cid) else { return };
        debug!("RFCOMM tx {:02x?}", &frame[..frame.len().min(24)]);
        let _ = self.send_l2cap(handle, cid, frame);
    }

    /// A multiplexer control message on DLCI 0 (we are the responder: our
    /// UIH frames have C/R clear).
    fn rfcomm_mcc(&mut self, handle: u16, kind: u8, command: bool, values: &[u8]) {
        let f = rfcomm::build(0, false, UIH, false, None, &rfcomm::build_mcc(kind, command, values));
        self.rfcomm_send(handle, &f);
    }

    /// Sends AT responses on the data channel, as credits allow.
    fn hfp_send(&mut self, handle: u16, data: &[u8]) {
        if let Some(h) = self.hfp_for(handle) {
            h.pending.extend(data);
        }
        self.hfp_flush(handle);
    }

    fn hfp_flush(&mut self, handle: u16) {
        loop {
            let Some(h) = self.hfp_for(handle) else { return };
            let Some(dlci) = h.dlci.filter(|_| h.dlc_open) else { return };
            if h.pending.is_empty() || (h.cfc && h.tx_credits == 0) {
                return;
            }
            let n = h.pending.len().min(h.frame);
            let chunk: Vec<u8> = h.pending.drain(..n).collect();
            let grant = (h.cfc && h.rx_left < u32::from(RX_CREDITS)).then(|| (u32::from(RX_CREDITS) - h.rx_left) as u8);
            if h.cfc {
                h.tx_credits -= 1;
                h.rx_left += u32::from(grant.unwrap_or(0));
            }
            let f = rfcomm::build(dlci, false, UIH, false, grant, &chunk);
            self.rfcomm_send(handle, &f);
        }
    }

    /// Tops the headset's credits up when they run low.
    fn hfp_grant(&mut self, handle: u16) {
        let Some(h) = self.hfp_for(handle) else { return };
        let Some(dlci) = h.dlci.filter(|_| h.dlc_open && h.cfc && h.rx_left <= 2) else { return };
        let n = u32::from(RX_CREDITS) - h.rx_left;
        h.rx_left += n;
        let f = rfcomm::build(dlci, false, UIH, true, Some(n as u8), &[]);
        self.rfcomm_send(handle, &f);
    }

    /// An L2CAP frame on a classic link: true if it was RFCOMM's.
    pub fn hfp_frame(&mut self, handle: u16, cid: u16, p: &[u8]) -> bool {
        if !self.hfp_for(handle).is_some_and(|h| h.cid == cid) {
            return false;
        }
        debug!("RFCOMM rx {:02x?}", &p[..p.len().min(24)]);
        let Some(f) = rfcomm::parse(p) else {
            debug!("RFCOMM: bad frame {:02x?}", &p[..p.len().min(16)]);
            return true;
        };
        let (dlci, kind, pf) = (f.dlci, f.kind, f.pf);
        let info = f.info.to_vec();
        match kind {
            SABM => {
                let h = self.hfp_for(handle).unwrap();
                let accept = if dlci == 0 {
                    h.mux_open = true;
                    true
                } else if h.mux_open && dlci >> 1 == AG_CHANNEL {
                    h.dlci = Some(dlci);
                    h.dlc_open = true;
                    true
                } else {
                    false
                };
                let reply = rfcomm::build(dlci, true, if accept { UA } else { DM }, true, None, &[]);
                self.rfcomm_send(handle, &reply);
                if accept && dlci != 0 {
                    info!("hands-free: headset {} opened channel {AG_CHANNEL}", fmt_addr(&self.hfp_for(handle).unwrap().addr));
                    // Our modem status: DV, RTR, RTC.
                    self.rfcomm_mcc(handle, MCC_MSC, true, &[(dlci << 2) | 3, 0x8d]);
                }
            }
            DISC => {
                let reply = rfcomm::build(dlci, true, UA, true, None, &[]);
                self.rfcomm_send(handle, &reply);
                if dlci == 0 {
                    self.hfp_end(handle, "RFCOMM session closed");
                } else if let Some(h) = self.hfp_for(handle) {
                    h.dlc_open = false;
                    h.ag.slc = false;
                }
            }
            UIH if dlci == 0 => {
                let Some((mcc, command, values)) = rfcomm::parse_mcc(&info) else { return true };
                if !command {
                    return true; // responses to our MSC
                }
                match mcc {
                    MCC_PN => {
                        if let Some((rsp, n1, k, cfc)) = rfcomm::pn_response(values) {
                            if let Some(h) = self.hfp_for(handle) {
                                h.cfc = cfc;
                                h.frame = usize::from(n1);
                                h.tx_credits = u32::from(k);
                                h.rx_left = if cfc { u32::from(RX_CREDITS) } else { 0 };
                            }
                            self.rfcomm_mcc(handle, MCC_PN, false, &rsp);
                        }
                    }
                    MCC_MSC | MCC_RLS | MCC_TEST => self.rfcomm_mcc(handle, mcc, false, values),
                    MCC_RPN => {
                        let mut v = values.to_vec();
                        if v.len() < 8 {
                            // A query: 9600 baud, 8N1, no flow control.
                            v = vec![values.first().copied().unwrap_or(0), 0x03, 0x03, 0x00, 0x11, 0x13, 0x00, 0x00];
                        }
                        self.rfcomm_mcc(handle, MCC_RPN, false, &v);
                    }
                    MCC_FCON | MCC_FCOFF => self.rfcomm_mcc(handle, mcc, false, &[]),
                    other => self.rfcomm_mcc(handle, MCC_NSC, false, &[other | 3]), // C/R and EA set
                }
            }
            UIH => {
                let Some(h) = self.hfp_for(handle).filter(|h| h.dlci == Some(dlci) && h.dlc_open) else {
                    return true;
                };
                let data = if h.cfc && pf {
                    h.tx_credits += u32::from(info.first().copied().unwrap_or(0));
                    &info[1.min(info.len())..]
                } else {
                    &info[..]
                };
                if !data.is_empty() {
                    if h.cfc {
                        h.rx_left = h.rx_left.saturating_sub(1);
                    }
                    let was_slc = h.ag.slc;
                    let (reply, seen) = h.ag.feed(data);
                    let now_slc = h.ag.slc;
                    let addr = h.addr;
                    for cmd in &seen {
                        debug!("hands-free {}: {cmd}", fmt_addr(&addr));
                    }
                    if now_slc && !was_slc {
                        info!("hands-free: service level connection with {} up", fmt_addr(&addr));
                    }
                    self.hfp_send(handle, &reply);
                }
                self.hfp_flush(handle);
                self.hfp_grant(handle);
            }
            UA | DM => {}
            _ => debug!("RFCOMM: frame type {kind:#04x} on DLCI {dlci}"),
        }
        true
    }

    /// Opens the SCO link (for `/scheme/bluetooth/voice`).
    pub fn hfp_open_audio(&mut self) -> Result<(), String> {
        let h = self.hfp.as_mut().ok_or("no hands-free headset connected")?;
        if h.sco.is_some() {
            return Ok(());
        }
        if !h.ag.slc {
            return Err("the headset has not finished the hands-free setup".into());
        }
        let handle = h.handle;
        self.br_wake(handle);
        // eSCO S3 first (2-EV3 allowed), then plain SCO (HV3).
        for (pkt_types, latency, retrans) in [(0x0380u16, 0x000au16, 0x01u8), (0x03c4, 0xffff, 0xff)] {
            if let Some(h) = self.hfp.as_mut() {
                h.sco_failed = None;
            }
            let mut p = handle.to_le_bytes().to_vec();
            p.extend_from_slice(&8000u32.to_le_bytes());
            p.extend_from_slice(&8000u32.to_le_bytes());
            p.extend_from_slice(&latency.to_le_bytes());
            p.extend_from_slice(&VOICE_SETTING.to_le_bytes());
            p.push(retrans);
            p.extend_from_slice(&pkt_types.to_le_bytes());
            if let Err(err) = self.hci.command(OP_SETUP_SYNC_CONN, &p) {
                warn!("hands-free audio: {err}");
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let h = self.hfp.as_ref().ok_or("headset disconnected")?;
                if h.sco.is_some() {
                    return Ok(());
                }
                if let Some(status) = h.sco_failed {
                    warn!("hands-free audio with packet types {pkt_types:#06x} failed: status {status:#04x}");
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("no SCO link within 5 s".into());
                }
                self.pump(Duration::from_millis(50));
            }
        }
        Err("the headset refused the audio link".into())
    }

    pub fn hfp_close_audio(&mut self) {
        let Some(sco) = self.hfp.as_ref().and_then(|h| h.sco) else { return };
        let mut p = sco.to_le_bytes().to_vec();
        p.push(0x13);
        let _ = self.hci.send_command(0x0406, &p);
    }

    /// Synchronous Connection Complete.
    pub fn hfp_sync_complete(&mut self, p: &[u8]) {
        if p.len() < 17 {
            return;
        }
        let (status, sco) = (p[0], u16::from_le_bytes([p[1], p[2]]) & 0xfff);
        let addr: [u8; 6] = p[3..9].try_into().unwrap();
        let Some(h) = self.hfp.as_mut().filter(|h| h.addr == addr) else {
            if status == 0 {
                let mut d = sco.to_le_bytes().to_vec();
                d.push(0x13);
                let _ = self.hci.send_command(0x0406, &d);
            }
            return;
        };
        if status != 0 {
            h.sco_failed = Some(status);
            return;
        }
        info!(
            "hands-free audio with {} up: SCO handle {sco}, {} link, air mode {}, packets {}/{} bytes",
            fmt_addr(&addr),
            if p[9] == 2 { "eSCO" } else { "SCO" },
            p[16],
            u16::from_le_bytes([p[12], p[13]]),
            u16::from_le_bytes([p[14], p[15]])
        );
        h.sco = Some(sco);
        h.sco_next = None;
        set_active(true);
    }

    /// The headset asks for a voice link itself.
    pub fn hfp_sync_request(&mut self, addr: [u8; 6]) -> bool {
        if !self.hfp.as_ref().is_some_and(|h| h.addr == addr && h.ag.slc) {
            return false;
        }
        // Only while a program here uses voice: otherwise the microphone
        // audio would go nowhere (and a computer acting as the hands-free
        // unit would stream its microphone for nothing).
        if VOICE_USERS.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            info!("hands-free: refusing a voice link nobody here asked for");
            return false;
        }
        let mut p = addr.to_vec();
        p.extend_from_slice(&8000u32.to_le_bytes());
        p.extend_from_slice(&8000u32.to_le_bytes());
        p.extend_from_slice(&0xffffu16.to_le_bytes());
        p.extend_from_slice(&VOICE_SETTING.to_le_bytes());
        p.push(0xff);
        p.extend_from_slice(&0x03ffu16.to_le_bytes());
        let _ = self.hci.send_command(OP_ACCEPT_SYNC_CONN, &p);
        true
    }

    /// SCO data from the controller.
    pub fn hfp_sco_rx(&mut self, d: &[u8]) {
        if d.len() < 3 {
            return;
        }
        let handle = u16::from_le_bytes([d[0], d[1]]) & 0xfff;
        let Some(h) = self.hfp.as_mut().filter(|h| h.sco == Some(handle)) else { return };
        let samples = &d[3..(3 + usize::from(d[2])).min(d.len())];
        h.sco_rx += samples.len() as u64;
        let mut v = voice();
        v.rx.extend(samples);
        let excess = v.rx.len().saturating_sub(MAX_BUFFERED);
        v.rx.drain(..excess + (excess & 1));
    }

    /// Sends SCO packets in real time (from the pump thread).
    pub fn hfp_tick(&mut self) {
        self.hci.uart.set_fast(self.sco_streaming());
        let size = self.br.sco_len.clamp(2, 48) & !1;
        let Some(h) = self.hfp.as_mut() else { return };
        let Some(sco) = h.sco else { return };
        let now = Instant::now();
        let period = Duration::from_micros(1_000_000 * size as u64 / u64::from(BYTES_PER_SEC));
        let mut next = match h.sco_next {
            Some(t) if now.saturating_duration_since(t) < Duration::from_millis(60) => t,
            _ => now,
        };
        let mut packets = Vec::new();
        {
            let mut v = voice();
            while next <= now {
                let mut pkt = vec![H4_SCO, sco as u8, (sco >> 8) as u8, size as u8];
                for _ in 0..size {
                    pkt.push(v.tx.pop_front().unwrap_or(0));
                }
                packets.push(pkt);
                next += period;
            }
        }
        h.sco_next = Some(next);
        h.sco_tx += (packets.len() * size) as u64;
        for pkt in packets {
            if let Err(err) = self.hci.send(&pkt) {
                warn!("SCO send: {err}");
                break;
            }
        }
    }

    pub fn sco_streaming(&self) -> bool {
        self.hfp.as_ref().is_some_and(|h| h.sco.is_some())
    }
}

/// Open `/scheme/bluetooth/voice` handles (kept by the scheme).
pub static VOICE_USERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Queues speaker audio; false if no voice link is up.
pub fn push_voice(bytes: &[u8]) -> bool {
    let mut v = voice();
    if !v.active {
        return false;
    }
    v.tx.extend(bytes);
    let excess = v.tx.len().saturating_sub(MAX_BUFFERED);
    v.tx.drain(..excess + (excess & 1));
    true
}

/// Takes microphone audio, waiting up to `wait` for some; None once the
/// voice link is down.
pub fn pull_voice(buf: &mut [u8], wait: Duration) -> Option<usize> {
    let deadline = Instant::now() + wait;
    loop {
        {
            let mut v = voice();
            if !v.active {
                return None;
            }
            let n = buf.len().min(v.rx.len()) & !1;
            if n > 0 || Instant::now() >= deadline {
                for (i, b) in v.rx.drain(..n).enumerate() {
                    buf[i] = b;
                }
                return Some(n);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
