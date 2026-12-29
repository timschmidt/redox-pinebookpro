//! A2DP source: plays audio on Bluetooth headphones and speakers.
//!
//! AVDTP signaling (PSM 0x19) in the source role: as initiator we
//! discover the sink's stream endpoints, configure an SBC sink, open the
//! transport channel and start streaming; as acceptor we answer the same
//! commands for our own source endpoint (SEID 1), so a headset may also
//! set the stream up itself.
//!
//! PCM (16-bit stereo, 44.1 kHz, the format of /scheme/audiohw) arrives in
//! [`AUDIO_IN`] through `/scheme/bluetooth/audio`; `rk3399-audiod`
//! forwards its blocks there while a stream runs, and its I2S clock paces
//! them. The pump thread encodes whole SBC frames ([`Controller::a2dp_tick`])
//! and sends them as RTP media packets sized to the transport channel.
//!
//! References: A2DP 1.3 (SBC codec information, media packets), AVDTP
//! 1.3 (signaling), RFC 3550 (RTP).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use nanoaudio_core::codec::Encoder;
use nanoaudio_sbc::{SbcAllocation, SbcChannelMode, SbcEncoder, SbcParameters};

use crate::hci::fmt_addr;
use crate::Controller;

pub const PSM_AVDTP: u16 = 0x0019;
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(5);

const DISCOVER: u8 = 0x01;
const GET_CAPABILITIES: u8 = 0x02;
const SET_CONFIGURATION: u8 = 0x03;
const GET_CONFIGURATION: u8 = 0x04;
const OPEN: u8 = 0x06;
const START: u8 = 0x07;
const CLOSE: u8 = 0x08;
const SUSPEND: u8 = 0x09;
const ABORT: u8 = 0x0a;
const GET_ALL_CAPABILITIES: u8 = 0x0c;
const DELAY_REPORT: u8 = 0x0d;

const MSG_COMMAND: u8 = 0;
const MSG_GENERAL_REJECT: u8 = 1;
const MSG_ACCEPT: u8 = 2;
const MSG_REJECT: u8 = 3;

const CAT_MEDIA_TRANSPORT: u8 = 0x01;
const CAT_MEDIA_CODEC: u8 = 0x07;

const ERR_BAD_ACP_SEID: u8 = 0x12;

/// Our source endpoint.
const LOCAL_SEID: u8 = 1;
/// SBC: 44.1 kHz; all channel modes, block lengths, subbands and
/// allocations; bitpool 2-53.
const LOCAL_SBC_CAPS: [u8; 4] = [0x2f, 0xff, 2, 53];
const MAX_BITPOOL: u8 = 53;

/// After this long without sound the stream is suspended (AVDTP SUSPEND):
/// a running stream takes radio time from Wi-Fi even when silent, about
/// half its throughput. The next sound starts it again.
const IDLE_SUSPEND: Duration = Duration::from_secs(4);
/// Samples quieter than this count as silence.
const SILENCE: u16 = 8;

/// PCM is dropped beyond this many samples (0.3 s of stereo).
const MAX_BUFFERED: usize = 44_100 * 2 * 3 / 10;

/// PCM waiting to be encoded, shared with the scheme (which must not wait
/// for the controller lock on every audio block).
pub struct AudioIn {
    /// A stream is running: writes are accepted.
    pub active: bool,
    samples: VecDeque<i16>,
}

pub static AUDIO_IN: Mutex<AudioIn> = Mutex::new(AudioIn {
    active: false,
    samples: VecDeque::new(),
});

/// Appends interleaved 16-bit stereo PCM; false if no stream runs.
pub fn push_pcm(bytes: &[u8]) -> bool {
    let mut a = AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner());
    if !a.active {
        return false;
    }
    a.samples.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
    let excess = a.samples.len().saturating_sub(MAX_BUFFERED);
    // Whole stereo frames.
    a.samples.drain(..excess + (excess & 1));
    true
}

pub(crate) fn set_active(active: bool) {
    let mut a = AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner());
    a.active = active;
    a.samples.clear();
}

/// The A2DP stream with one device.
pub struct A2dp {
    pub handle: u16,
    pub addr: [u8; 6],
    signal: u16,
    transport: Option<u16>,
    /// The sink's endpoint (when we configured it).
    remote_seid: u8,
    params: Option<SbcParameters>,
    encoder: Option<SbcEncoder>,
    pub streaming: bool,
    label: u8,
    /// Signaling messages for waiters: (label, type, signal, params).
    replies: VecDeque<(u8, u8, u8, Vec<u8>)>,
    seq: u16,
    timestamp: u32,
    /// Media packets sent.
    pub packets: u64,
    /// When to send START ourselves (the sink set the stream up).
    start_at: Option<Instant>,
    /// We suspended the stream for silence; audiod's writes are still
    /// accepted (and dropped) so that it keeps sending here.
    pub idle: bool,
    last_sound: Instant,
}

impl A2dp {
    fn new(handle: u16, addr: [u8; 6], signal: u16) -> Self {
        Self {
            handle,
            addr,
            signal,
            transport: None,
            remote_seid: 0,
            params: None,
            encoder: None,
            streaming: false,
            label: 0,
            replies: VecDeque::new(),
            seq: 0,
            timestamp: 0,
            packets: 0,
            start_at: None,
            idle: false,
            last_sound: Instant::now(),
        }
    }

    pub fn describe(&self) -> String {
        match self.params {
            Some(p) => format!(
                "{} Hz {:?} bitpool {}{}",
                p.sample_rate,
                p.channel_mode,
                p.bitpool,
                if self.idle {
                    " idle (suspended)"
                } else if self.streaming {
                    " streaming"
                } else {
                    ""
                }
            ),
            None => "not configured".into(),
        }
    }
}

/// SBC parameters from codec information elements (one choice per field).
fn params_from(info: &[u8]) -> Option<SbcParameters> {
    let [a, b, _min, max] = *info.get(..4)? else { return None };
    let sample_rate = match a >> 4 {
        0x8 => 16_000,
        0x4 => 32_000,
        0x2 => 44_100,
        0x1 => 48_000,
        _ => return None,
    };
    let channel_mode = match a & 0x0f {
        0x8 => SbcChannelMode::Mono,
        0x4 => SbcChannelMode::DualChannel,
        0x2 => SbcChannelMode::Stereo,
        0x1 => SbcChannelMode::JointStereo,
        _ => return None,
    };
    let blocks = match b >> 4 {
        0x8 => 4,
        0x4 => 8,
        0x2 => 12,
        0x1 => 16,
        _ => return None,
    };
    let subbands = match (b >> 2) & 3 {
        0x2 => 4,
        0x1 => 8,
        _ => return None,
    };
    let allocation = match b & 3 {
        0x2 => SbcAllocation::Snr,
        0x1 => SbcAllocation::Loudness,
        _ => return None,
    };
    Some(SbcParameters { sample_rate, channel_mode, allocation, blocks, subbands, bitpool: max })
}

/// Our choice from a sink's SBC capabilities: 44.1 kHz, joint stereo if
/// possible, 16 blocks, 8 subbands, loudness, the highest bitpool up to 53.
fn choose(caps: &[u8]) -> Option<[u8; 4]> {
    let [a, b, min, max] = *caps.get(..4)? else { return None };
    if a & 0x20 == 0 {
        return None; // no 44.1 kHz
    }
    let mode = [0x01, 0x02, 0x04].into_iter().find(|m| a & m != 0)?;
    let blocks = [0x10, 0x20, 0x40, 0x80].into_iter().find(|m| b & m != 0)?;
    let subbands = [0x04, 0x08].into_iter().find(|m| b & m != 0)?;
    let alloc = [0x01, 0x02].into_iter().find(|m| b & m != 0)?;
    let bitpool = max.min(MAX_BITPOOL);
    if bitpool < min.max(2) {
        return None;
    }
    Some([0x20 | mode, blocks | subbands | alloc, min.max(2), bitpool])
}

impl Controller {
    fn a2dp_for(&mut self, handle: u16) -> Option<&mut A2dp> {
        self.a2dp.as_mut().filter(|a| a.handle == handle)
    }

    fn avdtp_send(&mut self, handle: u16, label: u8, msg: u8, signal: u8, params: &[u8]) {
        let Some(cid) = self.a2dp_for(handle).map(|a| a.signal) else { return };
        let mut pdu = vec![(label << 4) | msg, signal & 0x3f];
        pdu.extend_from_slice(params);
        let _ = self.send_l2cap(handle, cid, &pdu);
    }

    /// One AVDTP command; returns the accept parameters.
    fn avdtp_command(&mut self, handle: u16, signal: u8, params: &[u8]) -> Result<Vec<u8>, String> {
        let label = {
            let a = self.a2dp_for(handle).ok_or("no AVDTP channel")?;
            a.label = (a.label + 1) & 0x0f;
            a.label
        };
        self.avdtp_send(handle, label, MSG_COMMAND, signal, params);
        let deadline = Instant::now() + SIGNAL_TIMEOUT;
        loop {
            let a = self.a2dp_for(handle).ok_or("disconnected")?;
            if let Some(i) = a.replies.iter().position(|r| r.0 == label && r.2 == signal) {
                let (_, msg, _, p) = a.replies.remove(i).unwrap();
                return match msg {
                    MSG_ACCEPT => Ok(p),
                    _ => Err(format!(
                        "AVDTP signal {signal:#04x} rejected (error {:#04x})",
                        p.last().copied().unwrap_or(0)
                    )),
                };
            }
            if Instant::now() >= deadline {
                return Err(format!("AVDTP signal {signal:#04x}: no answer"));
            }
            self.pump(Duration::from_millis(50));
        }
    }

    /// The peer opened an AVDTP channel to us: the first is signaling, the
    /// next the transport.
    pub fn a2dp_incoming_channel(&mut self, handle: u16, local: u16) {
        let addr = match self.conn(handle) {
            Some(c) => c.addr,
            None => return,
        };
        match self.a2dp.as_mut() {
            Some(a) if a.handle == handle => {
                debug!("A2DP transport channel {local:#06x} from {}", fmt_addr(&addr));
                a.transport = Some(local);
                // The source starts streaming once the channel is open.
                a.start_at = Some(Instant::now() + Duration::from_millis(300));
            }
            Some(_) => warn!("A2DP already in use; ignoring {}", fmt_addr(&addr)),
            None => {
                info!("A2DP signaling from {}", fmt_addr(&addr));
                self.a2dp = Some(A2dp::new(handle, addr, local));
            }
        }
    }

    pub fn a2dp_chan_closed(&mut self, handle: u16, local: u16) {
        let Some(a) = self.a2dp_for(handle) else { return };
        if a.signal == local {
            info!("A2DP stream with {} closed", fmt_addr(&a.addr));
            self.a2dp = None;
            set_active(false);
        } else if a.transport == Some(local) {
            a.transport = None;
            a.streaming = false;
            set_active(false);
        }
    }

    pub fn a2dp_disconnected(&mut self, handle: u16) {
        if self.a2dp_for(handle).is_some() {
            self.a2dp = None;
            set_active(false);
        }
    }

    /// An L2CAP frame on a classic link: true if it was A2DP's.
    pub fn a2dp_frame(&mut self, handle: u16, cid: u16, p: &[u8]) -> bool {
        let Some(a) = self.a2dp_for(handle) else { return false };
        if a.transport == Some(cid) {
            return true; // nothing comes back on the transport
        }
        if a.signal != cid {
            return false;
        }
        if p.len() < 2 {
            return true;
        }
        let (label, packet_type, msg) = (p[0] >> 4, (p[0] >> 2) & 3, p[0] & 3);
        if packet_type != 0 {
            debug!("ignoring fragmented AVDTP message");
            return true;
        }
        let signal = p[1] & 0x3f;
        if msg != MSG_COMMAND {
            a.replies.push_back((label, msg, signal, p[2..].to_vec()));
            if a.replies.len() > 16 {
                a.replies.pop_front();
            }
            return true;
        }
        self.avdtp_acceptor(handle, label, signal, &p[2..]);
        true
    }

    /// Commands from the sink to our source endpoint.
    fn avdtp_acceptor(&mut self, handle: u16, label: u8, signal: u8, p: &[u8]) {
        let seid_ok = p.first().is_some_and(|b| b >> 2 == LOCAL_SEID);
        let accept = |ctl: &mut Self, params: &[u8]| ctl.avdtp_send(handle, label, MSG_ACCEPT, signal, params);
        let reject = |ctl: &mut Self, params: &[u8]| ctl.avdtp_send(handle, label, MSG_REJECT, signal, params);
        match signal {
            DISCOVER => {
                let in_use = self.a2dp_for(handle).is_some_and(|a| a.params.is_some());
                // Audio source endpoint.
                accept(self, &[(LOCAL_SEID << 2) | (u8::from(in_use) << 1), 0x00]);
            }
            GET_CAPABILITIES | GET_ALL_CAPABILITIES if seid_ok => {
                let mut caps = vec![CAT_MEDIA_TRANSPORT, 0, CAT_MEDIA_CODEC, 6, 0x00, 0x00];
                caps.extend_from_slice(&LOCAL_SBC_CAPS);
                accept(self, &caps);
            }
            SET_CONFIGURATION if p.len() >= 2 && seid_ok => {
                let remote = p[1] >> 2;
                let mut caps = &p[2..];
                let mut params = None;
                while caps.len() >= 2 {
                    let (cat, len) = (caps[0], usize::from(caps[1]));
                    if caps.len() < 2 + len {
                        break;
                    }
                    if cat == CAT_MEDIA_CODEC && len >= 6 && caps[3] == 0x00 {
                        params = params_from(&caps[4..8]);
                    }
                    caps = &caps[2 + len..];
                }
                // Our PCM is 44.1 kHz stereo.
                match params.filter(|p| p.sample_rate == 44_100 && p.channel_mode != SbcChannelMode::Mono && p.validate().is_ok()) {
                    Some(params) => {
                        if let Some(a) = self.a2dp_for(handle) {
                            a.remote_seid = remote;
                            a.params = Some(params);
                        }
                        info!("A2DP configured by the sink: {params:?}");
                        accept(self, &[]);
                    }
                    // Media codec category, unsupported configuration.
                    None => reject(self, &[CAT_MEDIA_CODEC, 0x29]),
                }
            }
            GET_CONFIGURATION if seid_ok => {
                let info = self.a2dp_for(handle).and_then(|a| a.params).map(|p| sbc_info(&p));
                match info {
                    Some(info) => {
                        let mut caps = vec![CAT_MEDIA_TRANSPORT, 0, CAT_MEDIA_CODEC, 6, 0x00, 0x00];
                        caps.extend_from_slice(&info);
                        accept(self, &caps);
                    }
                    None => reject(self, &[0x31]), // bad state
                }
            }
            OPEN if seid_ok => accept(self, &[]),
            START if seid_ok => {
                accept(self, &[]);
                self.a2dp_start_streaming(handle);
            }
            SUSPEND | CLOSE | ABORT if seid_ok => {
                accept(self, &[]);
                if let Some(a) = self.a2dp_for(handle) {
                    a.streaming = false;
                    a.start_at = None;
                    if signal != SUSPEND {
                        a.params = None;
                    }
                }
                set_active(false);
            }
            DELAY_REPORT => accept(self, &[]),
            GET_CAPABILITIES | GET_ALL_CAPABILITIES | SET_CONFIGURATION | GET_CONFIGURATION => {
                reject(self, &[ERR_BAD_ACP_SEID])
            }
            OPEN | START | SUSPEND | CLOSE | ABORT => reject(self, &[p.first().copied().unwrap_or(0), ERR_BAD_ACP_SEID]),
            _ => self.avdtp_send(handle, label, MSG_GENERAL_REJECT, signal, &[]),
        }
    }

    fn a2dp_start_streaming(&mut self, handle: u16) {
        let Some(a) = self.a2dp_for(handle) else { return };
        let Some(params) = a.params else { return };
        match SbcEncoder::new(params) {
            Ok(enc) => {
                a.encoder = Some(enc);
                a.streaming = true;
                a.idle = false;
                a.last_sound = Instant::now();
                info!("A2DP streaming to {}: {}", fmt_addr(&a.addr), a.describe());
                set_active(true);
            }
            Err(err) => warn!("SBC encoder for {params:?}: {err:?}"),
        }
    }

    /// Sets up and starts a stream to an A2DP sink on a secured link.
    pub fn a2dp_connect(&mut self, handle: u16) -> Result<String, String> {
        let addr = self.conn(handle).ok_or("disconnected")?.addr;
        if self.a2dp.as_ref().is_some_and(|a| a.handle != handle) {
            return Err("another device is playing audio".into());
        }
        let sinks = self.sdp_records(handle, 0x110b)?;
        if sinks.len() <= 2 {
            return Err("the device has neither a HID service nor an audio sink".into());
        }
        if self.a2dp.is_none() {
            let signal = self.br_open(handle, PSM_AVDTP)?;
            self.a2dp = Some(A2dp::new(handle, addr, signal));
        }
        let result = self.a2dp_configure(handle);
        if result.is_err() {
            if let Some(sig) = self.a2dp_for(handle).map(|a| a.signal) {
                self.br_close(handle, sig);
            }
            self.a2dp = None;
            set_active(false);
        }
        result
    }

    fn a2dp_configure(&mut self, handle: u16) -> Result<String, String> {
        let addr = self.conn(handle).ok_or("disconnected")?.addr;
        let seps = self.avdtp_command(handle, DISCOVER, &[])?;
        // Audio (0) sink (TSEP 1) endpoints that are free.
        let candidates: Vec<u8> = seps
            .chunks_exact(2)
            .filter(|s| s[0] & 0x02 == 0 && s[1] >> 4 == 0 && s[1] & 0x08 != 0)
            .map(|s| s[0] >> 2)
            .collect();
        let mut chosen = None;
        for seid in candidates {
            let caps = self.avdtp_command(handle, GET_CAPABILITIES, &[seid << 2])?;
            let mut rest = &caps[..];
            while rest.len() >= 2 {
                let (cat, len) = (rest[0], usize::from(rest[1]));
                if rest.len() < 2 + len {
                    break;
                }
                // Media codec: audio, SBC (codec type 0).
                if cat == CAT_MEDIA_CODEC && len >= 6 && rest[3] == 0x00 {
                    if let Some(info) = choose(&rest[4..8]) {
                        chosen = Some((seid, info));
                    }
                }
                rest = &rest[2 + len..];
            }
            if chosen.is_some() {
                break;
            }
        }
        let (seid, info) = chosen.ok_or("no free SBC sink endpoint with 44.1 kHz")?;
        let params = params_from(&info).ok_or("bad SBC configuration")?;
        let mut cfg = vec![seid << 2, LOCAL_SEID << 2, CAT_MEDIA_TRANSPORT, 0, CAT_MEDIA_CODEC, 6, 0x00, 0x00];
        cfg.extend_from_slice(&info);
        self.avdtp_command(handle, SET_CONFIGURATION, &cfg)?;
        if let Some(a) = self.a2dp_for(handle) {
            a.remote_seid = seid;
            a.params = Some(params);
        }
        self.avdtp_command(handle, OPEN, &[seid << 2])?;
        let transport = self.br_open(handle, PSM_AVDTP)?;
        if let Some(a) = self.a2dp_for(handle) {
            a.transport = Some(transport);
        }
        self.avdtp_command(handle, START, &[seid << 2])?;
        self.a2dp_start_streaming(handle);
        let mtu = self.chan_mtu(handle, transport);
        let summary = format!(
            "{}: A2DP sink endpoint {seid}, {}, transport MTU {mtu}",
            fmt_addr(&addr),
            self.a2dp_for(handle).map(|a| a.describe()).unwrap_or_default()
        );
        Ok(summary)
    }

    /// START for a stream the sink configured and opened.
    fn a2dp_auto_start(&mut self) {
        let Some(a) = self.a2dp.as_mut() else { return };
        if a.streaming || a.start_at.is_none_or(|t| Instant::now() < t) {
            return;
        }
        a.start_at = None;
        let (handle, seid, transport) = (a.handle, a.remote_seid, a.transport);
        if a.params.is_none() || !transport.is_some_and(|t| self.chan_open(handle, t)) {
            return;
        }
        match self.avdtp_command(handle, START, &[seid << 2]) {
            Ok(_) => self.a2dp_start_streaming(handle),
            Err(err) => warn!("A2DP start: {err}"),
        }
    }

    /// Suspends a silent stream and restarts it when sound arrives; false
    /// while it stays suspended.
    fn a2dp_idle_check(&mut self, handle: u16) -> bool {
        let Some(a) = self.a2dp.as_mut() else { return false };
        let seid = a.remote_seid;
        if a.idle {
            let sound = {
                let mut input = AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner());
                let sound = input.samples.iter().any(|s| s.unsigned_abs() > SILENCE);
                if !sound {
                    input.samples.clear();
                }
                sound
            };
            if !sound {
                return false;
            }
            self.br_wake(handle);
            match self.avdtp_command(handle, START, &[seid << 2]) {
                Ok(_) => {
                    info!("A2DP: sound again, stream restarted");
                    if let Some(a) = self.a2dp.as_mut() {
                        a.idle = false;
                        a.last_sound = Instant::now();
                    }
                    true
                }
                Err(err) => {
                    // Try again with the next sound.
                    warn!("A2DP restart: {err}");
                    AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner()).samples.clear();
                    false
                }
            }
        } else if a.last_sound.elapsed() >= IDLE_SUSPEND {
            match self.avdtp_command(handle, SUSPEND, &[seid << 2]) {
                Ok(_) => {
                    info!("A2DP: silent for {} s, stream suspended", IDLE_SUSPEND.as_secs());
                    if let Some(a) = self.a2dp.as_mut() {
                        a.idle = true;
                    }
                    AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner()).samples.clear();
                    false
                }
                Err(err) => {
                    warn!("A2DP suspend: {err}; streaming on");
                    if let Some(a) = self.a2dp.as_mut() {
                        a.last_sound = Instant::now() + Duration::from_secs(60);
                    }
                    true
                }
            }
        } else {
            true
        }
    }

    /// Encodes buffered PCM and sends media packets (from the pump thread).
    pub fn a2dp_tick(&mut self) {
        self.a2dp_auto_start();
        let Some(a) = self.a2dp.as_ref() else { return };
        if !a.streaming {
            return;
        }
        // A hands-free voice link takes the air time: hold the music back
        // (audiod's blocks are dropped) until it closes.
        if self.sco_streaming() {
            AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner()).samples.clear();
            return;
        }
        let (handle, Some(transport), Some(params)) = (a.handle, a.transport, a.params) else {
            return;
        };
        if !self.chan_open(handle, transport) {
            return;
        }
        if !self.a2dp_idle_check(handle) {
            return;
        }
        let mtu = usize::from(self.chan_mtu(handle, transport));
        let frame_len = params.frame_length();
        let frame_samples = params.frame_samples();
        // RTP header (12) and SBC media payload header (1); at most 15 frames.
        let per_packet = ((mtu.saturating_sub(13)) / frame_len).clamp(1, 15);
        loop {
            let pcm: Vec<i16> = {
                let mut input = AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner());
                if input.samples.len() < per_packet * frame_samples {
                    return;
                }
                input.samples.drain(..per_packet * frame_samples).collect()
            };
            let Some(a) = self.a2dp.as_mut() else { return };
            if pcm.iter().any(|s| s.unsigned_abs() > SILENCE) {
                a.last_sound = Instant::now();
            }
            let Some(enc) = a.encoder.as_mut() else { return };
            let mut pkt = Vec::with_capacity(13 + per_packet * frame_len);
            pkt.push(0x80); // RTP version 2
            pkt.push(0x60); // payload type 96
            pkt.extend_from_slice(&a.seq.to_be_bytes());
            pkt.extend_from_slice(&a.timestamp.to_be_bytes());
            pkt.extend_from_slice(&1u32.to_be_bytes()); // SSRC
            pkt.push(per_packet as u8);
            let start = pkt.len();
            pkt.resize(start + per_packet * frame_len, 0);
            match enc.encode(&pcm, &mut pkt[start..]) {
                Ok(progress) => pkt.truncate(start + progress.produced),
                Err(err) => {
                    warn!("SBC encoding failed: {err:?}");
                    return;
                }
            }
            a.seq = a.seq.wrapping_add(1);
            // RTP timestamps count sample periods.
            a.timestamp = a.timestamp.wrapping_add((per_packet * frame_samples / usize::from(params.channels())) as u32);
            a.packets += 1;
            if let Err(err) = self.send_l2cap(handle, transport, &pkt) {
                warn!("A2DP media packet: {err}");
                return;
            }
        }
    }
}

/// Codec information for configured parameters.
fn sbc_info(p: &SbcParameters) -> [u8; 4] {
    let rate = match p.sample_rate {
        16_000 => 0x80,
        32_000 => 0x40,
        44_100 => 0x20,
        _ => 0x10,
    };
    let mode = match p.channel_mode {
        SbcChannelMode::Mono => 0x08,
        SbcChannelMode::DualChannel => 0x04,
        SbcChannelMode::Stereo => 0x02,
        SbcChannelMode::JointStereo => 0x01,
    };
    let blocks = match p.blocks {
        4 => 0x80,
        8 => 0x40,
        12 => 0x20,
        _ => 0x10,
    };
    let subbands = if p.subbands == 4 { 0x08 } else { 0x04 };
    let alloc = if p.allocation == SbcAllocation::Snr { 0x02 } else { 0x01 };
    [rate | mode, blocks | subbands | alloc, 2, p.bitpool]
}
