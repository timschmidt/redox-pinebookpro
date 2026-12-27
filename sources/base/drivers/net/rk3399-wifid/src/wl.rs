//! 802.11 station on the firmware ("wl" ioctl/iovar interface): bring-up,
//! firmware events, escan, and joining open or WPA2-PSK networks with the
//! firmware supplicant.
//!
//! References: Linux brcmfmac common.c (brcmf_c_preinit_dcmds,
//! brcmf_c_process_clm_blob), cfg80211.c (brcmf_run_escan,
//! brcmf_cfg80211_escan_handler, brcmf_cfg80211_connect,
//! brcmf_notify_connect_status), fweh.h and fwil_types.h.

use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::bus::{Bus, BusError, BusResult};

const C_GET_VERSION: u32 = 1;
const C_UP: u32 = 2;
const C_SET_INFRA: u32 = 20;
const C_GET_BSSID: u32 = 23;
const C_SET_SSID: u32 = 26;
const C_DISASSOC: u32 = 52;
const C_SET_PM: u32 = 86;
const C_GET_RSSI: u32 = 127;
const C_SET_WSEC_PMK: u32 = 268;

const E_SET_SSID: u32 = 0;
const E_DEAUTH: u32 = 5;
const E_DEAUTH_IND: u32 = 6;
const E_DISASSOC_IND: u32 = 12;
const E_LINK: u32 = 16;
const E_ROAM: u32 = 19;
const E_PSK_SUP: u32 = 46;
const E_IF: u32 = 54;
const E_ESCAN_RESULT: u32 = 69;
const EVENTS: [u32; 9] = [
    E_SET_SSID,
    E_DEAUTH,
    E_DEAUTH_IND,
    E_DISASSOC_IND,
    E_LINK,
    E_ROAM,
    E_PSK_SUP,
    E_IF,
    E_ESCAN_RESULT,
];

const STATUS_SUCCESS: u32 = 0;
const STATUS_NO_NETWORKS: u32 = 3;
const STATUS_PARTIAL: u32 = 8;
const FWSUP_COMPLETED: u32 = 6;

const WPA2_AUTH_PSK: u32 = 0x80;
const AES_ENABLED: u32 = 0x04;
/// RSN IE: version 1, group CCMP, 1 pairwise CCMP, 1 AKM PSK, caps 0.
const RSN_IE_PSK_CCMP: [u8; 22] = [
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00,
    0x00, 0x0f, 0xac, 0x02, 0x00, 0x00,
];

const CLM_CHUNK: usize = 1400;
const DL_BEGIN: u16 = 0x0002;
const DL_END: u16 = 0x0004;
const DLOAD_HANDLER_VER: u16 = 1 << 12;
const DL_TYPE_CLM: u16 = 2;

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub fn mac_str(m: &[u8]) -> String {
    m.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[derive(Clone, Debug)]
pub struct Bss {
    pub bssid: [u8; 6],
    pub ssid: Vec<u8>,
    pub channel: u8,
    pub rssi: i16,
    pub capability: u16,
    pub rsn: bool,
    pub wpa: bool,
}

impl Bss {
    pub fn security(&self) -> &'static str {
        if self.rsn {
            "WPA2"
        } else if self.wpa {
            "WPA"
        } else if self.capability & 0x10 != 0 {
            "WEP"
        } else {
            "open"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Down,
    Joining {
        assoc: bool,
        keyed: bool,
        psk: bool,
        since: Instant,
    },
    Up([u8; 6]),
}

#[derive(Clone)]
pub struct Network {
    pub ssid: Vec<u8>,
    pub passphrase: Option<Vec<u8>>,
}

struct Event {
    kind: u32,
    status: u32,
    reason: u32,
    flags: u16,
    addr: [u8; 6],
    data: Vec<u8>,
}

fn parse_event(eth: &[u8]) -> Option<Event> {
    if eth.len() < 72 || be16(&eth[12..]) != 0x886c || eth[19..22] != [0x00, 0x10, 0x18] {
        return None;
    }
    let datalen = be32(&eth[44..]) as usize;
    let data = eth.get(72..72 + datalen)?.to_vec();
    Some(Event {
        flags: be16(&eth[26..]),
        kind: be32(&eth[28..]),
        status: be32(&eth[32..]),
        reason: be32(&eth[36..]),
        addr: eth[48..54].try_into().ok()?,
        data,
    })
}

pub struct Wl {
    pub bus: Bus,
    pub mac: [u8; 6],
    pub link: Link,
    pub network: Option<Network>,
    pub results: Vec<Bss>,
    scanning: Option<Instant>,
    pub last_scan: Vec<Bss>,
    /// Log the next scan's results at info level (they are debug otherwise,
    /// since desktop tools scan periodically).
    pub log_scan: bool,
    /// Last signal strength reading and when it was taken.
    rssi_cache: Option<(Instant, Option<i32>)>,
    /// Retry joining after this instant.
    retry_at: Option<Instant>,
}

impl Wl {
    pub fn init(mut bus: Bus, clm: Option<&[u8]>) -> Result<Self, String> {
        let e = |what: &'static str| move |err: BusError| format!("{what}: {err:?}");
        // Wait for the firmware's ready mailbox and any startup frames.
        for _ in 0..20 {
            bus.poll().map_err(e("poll"))?;
            crate::hw::sleep_ms(5);
        }
        if let Err(err) = bus.set_var_u32("bus:txglom", 0) {
            warn!("bus:txglom=0 failed: {err:?}");
        }
        let mac: [u8; 6] = bus
            .get_var("cur_etheraddr", 6)
            .map_err(e("cur_etheraddr"))?
            .try_into()
            .map_err(|_| "short cur_etheraddr")?;
        if let Some(blob) = clm {
            match clm_load(&mut bus, blob) {
                Ok(()) => info!("CLM blob loaded ({} bytes)", blob.len()),
                Err(err) => warn!("CLM load failed: {err:?}; channels may be limited"),
            }
        }
        let ver = bus.get_var("ver", 256).map_err(e("ver"))?;
        info!(
            "firmware: {}",
            String::from_utf8_lossy(&ver).trim_end_matches('\0').trim()
        );
        if let Ok(clmver) = bus.get_var("clmver", 256) {
            info!(
                "CLM: {}",
                String::from_utf8_lossy(&clmver)
                    .trim_end_matches('\0')
                    .replace('\n', "; ")
            );
        }
        let io_type = bus.ioctl_get_u32(C_GET_VERSION).map_err(e("GET_VERSION"))?;

        // Event mask: keep what the firmware enables and add ours.
        let mut mask = bus.get_var("event_msgs", 16).map_err(e("event_msgs"))?;
        mask.resize(16, 0);
        for ev in EVENTS {
            mask[ev as usize / 8] |= 1 << (ev % 8);
        }
        bus.set_var("event_msgs", &mask).map_err(e("event_msgs"))?;

        bus.ioctl_set_u32(C_UP, 0).map_err(e("UP"))?;
        bus.ioctl_set_u32(C_SET_INFRA, 1).map_err(e("SET_INFRA"))?;
        // PM_FAST: power save between bursts, like Linux's default.
        bus.ioctl_set_u32(C_SET_PM, 2).map_err(e("SET_PM"))?;
        let sup = bus.get_var_u32("sup_wpa").ok();
        info!(
            "wl up: MAC {}, io type {io_type}, firmware supplicant {}",
            mac_str(&mac),
            match sup {
                Some(_) => "available",
                None => "unavailable",
            }
        );
        Ok(Self {
            bus,
            mac,
            link: Link::Down,
            network: None,
            results: Vec::new(),
            scanning: None,
            last_scan: Vec::new(),
            log_scan: false,
            rssi_cache: None,
            retry_at: None,
        })
    }

    /// Start an active scan of all channels (wildcard SSID).
    pub fn start_scan(&mut self) -> BusResult<()> {
        if self.scanning.is_some() {
            return Ok(());
        }
        // escan_params_le V1: version, action START, sync id, then
        // scan_params_le with one zero-length SSID and no channel list.
        let mut p = vec![0u8; 8 + 64 + 36];
        p[0..4].copy_from_slice(&1u32.to_le_bytes());
        p[4..6].copy_from_slice(&1u16.to_le_bytes());
        p[6..8].copy_from_slice(&0x1234u16.to_le_bytes());
        let s = &mut p[8..];
        s[36..42].fill(0xff); // bssid broadcast
        s[42] = 2; // DOT11_BSSTYPE_ANY
        s[43] = 0; // active
        for off in [44, 48, 52, 56] {
            s[off..off + 4].copy_from_slice(&(-1i32).to_le_bytes());
        }
        s[60..64].copy_from_slice(&(1u32 << 16).to_le_bytes());
        self.results.clear();
        self.bus.set_var("escan", &p)?;
        self.scanning = Some(Instant::now());
        Ok(())
    }

    pub fn scanning(&self) -> bool {
        self.scanning.is_some()
    }

    /// Set the network to join (or None to stay disconnected) and start.
    pub fn configure(&mut self, network: Option<Network>) {
        self.network = network;
        if self.link != Link::Down {
            let _ = self.disconnect();
        }
        self.retry_at = Some(Instant::now());
    }

    fn disconnect(&mut self) -> BusResult<()> {
        let mut scb = [0u8; 12];
        scb[0..4].copy_from_slice(&3u32.to_le_bytes()); // deauth leaving
        if let Link::Up(bssid) = &self.link {
            scb[4..10].copy_from_slice(bssid);
        }
        self.link = Link::Down;
        self.bus.ioctl_set(C_DISASSOC, &scb)
    }

    fn join(&mut self) -> BusResult<()> {
        let Some(net) = self.network.clone() else {
            return Ok(());
        };
        let psk = net.passphrase.is_some();
        info!(
            "joining \"{}\" ({})",
            String::from_utf8_lossy(&net.ssid),
            if psk { "WPA2-PSK" } else { "open" }
        );
        let b = &mut self.bus;
        if let Some(pass) = &net.passphrase {
            b.set_var("wpaie", &RSN_IE_PSK_CCMP)?;
            b.set_var_u32("wpa_auth", WPA2_AUTH_PSK)?;
            b.set_var_u32("auth", 0)?;
            b.set_var_u32("wsec", AES_ENABLED)?;
            b.set_var_u32("sup_wpa", 1)?;
            let pmk = if pass.len() == 64 && pass.iter().all(u8::is_ascii_hexdigit) {
                // 64 hex digits are the PMK itself.
                let mut k = [0u8; 32];
                for (i, k) in k.iter_mut().enumerate() {
                    let s = std::str::from_utf8(&pass[2 * i..2 * i + 2]).unwrap_or("00");
                    *k = u8::from_str_radix(s, 16).unwrap_or(0);
                }
                k
            } else {
                crate::crypto::wpa_pmk(pass, &net.ssid)
            };
            let mut pm = [0u8; 132];
            pm[0..2].copy_from_slice(&32u16.to_le_bytes());
            pm[4..36].copy_from_slice(&pmk);
            b.ioctl_set(C_SET_WSEC_PMK, &pm)?;
        } else {
            b.set_var("wpaie", &[])?;
            b.set_var_u32("wpa_auth", 0)?;
            b.set_var_u32("auth", 0)?;
            b.set_var_u32("wsec", 0)?;
            b.set_var_u32("sup_wpa", 0)?;
        }
        // ext_join_params_le without a channel: 68 bytes.
        let mut j = vec![0u8; 68];
        j[0..4].copy_from_slice(&(net.ssid.len() as u32).to_le_bytes());
        j[4..4 + net.ssid.len()].copy_from_slice(&net.ssid);
        j[36] = 0xff;
        for off in [40, 44, 48, 52] {
            j[off..off + 4].copy_from_slice(&(-1i32).to_le_bytes());
        }
        j[56..62].fill(0xff);
        if let Err(err) = b.set_var("join", &j) {
            warn!("join iovar failed ({err:?}), using SET_SSID");
            b.ioctl_set(C_SET_SSID, &j[..36])?;
        }
        self.link = Link::Joining {
            assoc: false,
            keyed: false,
            psk,
            since: Instant::now(),
        };
        Ok(())
    }

    /// Service the device and handle events. Call periodically.
    pub fn poll(&mut self) -> BusResult<()> {
        self.bus.poll()?;
        while let Some(eth) = self.bus.events.pop_front() {
            match parse_event(&eth) {
                Some(ev) => self.handle_event(ev),
                None => debug!("ignoring non-event frame on the event channel"),
            }
        }
        if let Some(t) = self.scanning {
            if t.elapsed() > Duration::from_secs(10) {
                warn!("scan timed out");
                self.finish_scan();
            }
        }
        if let Link::Joining { since, .. } = self.link {
            if since.elapsed() > Duration::from_secs(20) {
                warn!("join timed out");
                self.link_failed();
            }
        }
        if self.retry_at.is_some_and(|t| Instant::now() >= t)
            && self.link == Link::Down
            && self.network.is_some()
        {
            self.retry_at = None;
            if let Err(err) = self.join() {
                warn!("join failed: {err:?}");
                self.link_failed();
            }
        }
        Ok(())
    }

    fn link_failed(&mut self) {
        self.link = Link::Down;
        self.retry_at = Some(Instant::now() + Duration::from_secs(10));
    }

    fn finish_scan(&mut self) {
        self.scanning = None;
        self.results
            .sort_by(|a, b| b.rssi.cmp(&a.rssi).then(a.ssid.cmp(&b.ssid)));
        self.last_scan = std::mem::take(&mut self.results);
        let level = if std::mem::take(&mut self.log_scan) {
            log::Level::Info
        } else {
            log::Level::Debug
        };
        log::log!(level, "scan complete: {} networks", self.last_scan.len());
        for b in &self.last_scan {
            log::log!(
                level,
                "  {} ch {:3} {:4} dBm {:5} \"{}\"",
                mac_str(&b.bssid),
                b.channel,
                b.rssi,
                b.security(),
                String::from_utf8_lossy(&b.ssid)
            );
        }
    }

    fn handle_event(&mut self, ev: Event) {
        debug!(
            "event {} status {} reason {} flags {:#x} addr {}",
            ev.kind,
            ev.status,
            ev.reason,
            ev.flags,
            mac_str(&ev.addr)
        );
        match ev.kind {
            E_ESCAN_RESULT => {
                if ev.status == STATUS_PARTIAL {
                    if let Some(bss) = parse_escan(&ev.data) {
                        if let Some(old) = self
                            .results
                            .iter_mut()
                            .find(|o| o.bssid == bss.bssid && o.ssid == bss.ssid)
                        {
                            old.rssi = old.rssi.max(bss.rssi);
                        } else {
                            self.results.push(bss);
                        }
                    }
                } else if self.scanning.is_some() {
                    if ev.status != STATUS_SUCCESS {
                        warn!("scan ended with status {}", ev.status);
                    }
                    self.finish_scan();
                }
            }
            E_SET_SSID => {
                if let Link::Joining {
                    assoc,
                    keyed,
                    psk,
                    since,
                } = self.link.clone()
                {
                    if ev.status == STATUS_SUCCESS {
                        let _ = assoc;
                        self.link = Link::Joining {
                            assoc: true,
                            keyed,
                            psk,
                            since,
                        };
                        self.check_up(ev.addr);
                    } else {
                        warn!(
                            "association failed (status {}, reason {})",
                            ev.status, ev.reason
                        );
                        self.link_failed();
                    }
                }
            }
            E_PSK_SUP => {
                if let Link::Joining {
                    assoc, psk, since, ..
                } = self.link.clone()
                {
                    if ev.status == FWSUP_COMPLETED {
                        self.link = Link::Joining {
                            assoc,
                            keyed: true,
                            psk,
                            since,
                        };
                        self.check_up(ev.addr);
                    } else {
                        warn!(
                            "4-way handshake failed (status {}, reason {}): wrong passphrase?",
                            ev.status, ev.reason
                        );
                        self.link_failed();
                    }
                }
            }
            E_LINK if ev.flags & 1 == 0 || ev.status == STATUS_NO_NETWORKS => {
                self.link_down(&ev, "link lost");
            }
            E_DEAUTH | E_DEAUTH_IND | E_DISASSOC_IND => {
                self.link_down(&ev, "deauthenticated");
            }
            E_ROAM if ev.status == STATUS_SUCCESS => {
                if let Link::Up(_) = self.link {
                    info!("roamed to {}", mac_str(&ev.addr));
                    self.link = Link::Up(ev.addr);
                }
            }
            _ => {}
        }
    }

    fn link_down(&mut self, ev: &Event, what: &str) {
        match &self.link {
            Link::Up(bssid) if *bssid != ev.addr && ev.addr != [0; 6] => {}
            Link::Down => {}
            _ => {
                warn!(
                    "{what} (event {}, status {}, reason {})",
                    ev.kind, ev.status, ev.reason
                );
                self.link_failed();
            }
        }
    }

    fn check_up(&mut self, addr: [u8; 6]) {
        if let Link::Joining {
            assoc, keyed, psk, ..
        } = self.link
        {
            if assoc && (keyed || !psk) {
                // The completing event's address is not always the BSSID;
                // ask the firmware which AP it is associated with.
                let bssid = match self.bus.dcmd(C_GET_BSSID, false, &[0; 6], 6) {
                    Ok(v) if v.len() >= 6 && v[..6] != [0; 6] => {
                        let mut b = [0; 6];
                        b.copy_from_slice(&v[..6]);
                        b
                    }
                    _ => addr,
                };
                info!("link up: associated with {}", mac_str(&bssid));
                self.link = Link::Up(bssid);
            }
        }
    }

    /// 802.11 power save: PM_FAST (doze between bursts; incoming traffic
    /// after an idle period waits for the AP to deliver buffered frames)
    /// or PM_OFF (always awake, lowest latency, more power).
    /// Signal strength of the access point in dBm, while connected. Asks
    /// the firmware at most every two seconds.
    pub fn rssi(&mut self) -> Option<i32> {
        if !self.link_is_up() {
            return None;
        }
        if let Some((at, v)) = self.rssi_cache {
            if at.elapsed() < Duration::from_secs(2) {
                return v;
            }
        }
        // scb_val_le: rssi out, address in (zero: the associated AP).
        let v = self
            .bus
            .dcmd(C_GET_RSSI, false, &[0; 12], 12)
            .ok()
            .and_then(|v| Some(i32::from_le_bytes(v.get(..4)?.try_into().ok()?)))
            .filter(|r| (-120..0).contains(r));
        self.rssi_cache = Some((Instant::now(), v));
        v
    }

    pub fn set_power_save(&mut self, on: bool) -> BusResult<()> {
        self.bus.ioctl_set_u32(C_SET_PM, if on { 2 } else { 0 })
    }

    pub fn link_is_up(&self) -> bool {
        self.is_up()
    }

    pub fn is_up(&self) -> bool {
        matches!(self.link, Link::Up(_))
    }
}

fn parse_escan(d: &[u8]) -> Option<Bss> {
    // escan_result_le: buflen, version, sync_id, bss_count, bss_info_le
    if d.len() < 12 + 128 || le16(&d[10..]) != 1 {
        return None;
    }
    let bi = &d[12..];
    let length = le32(&bi[4..]) as usize;
    if length < 128 || length > bi.len() {
        return None;
    }
    let bi = &bi[..length];
    let ssid_len = (bi[18] as usize).min(32);
    let chanspec = le16(&bi[72..]);
    let ctl_ch = bi[88];
    let ie_off = le16(&bi[116..]) as usize;
    let ie_len = le32(&bi[120..]) as usize;
    let ies = bi.get(ie_off..ie_off.saturating_add(ie_len)).unwrap_or(&[]);
    let (mut rsn, mut wpa) = (false, false);
    let mut i = 0;
    while i + 2 <= ies.len() {
        let (id, len) = (ies[i], ies[i + 1] as usize);
        let body = ies.get(i + 2..i + 2 + len).unwrap_or(&[]);
        if id == 48 {
            rsn = true;
        }
        if id == 221 && body.starts_with(&[0x00, 0x50, 0xf2, 0x01]) {
            wpa = true;
        }
        i += 2 + len;
    }
    Some(Bss {
        bssid: bi[8..14].try_into().ok()?,
        ssid: bi[19..19 + ssid_len].to_vec(),
        channel: if ctl_ch != 0 { ctl_ch } else { chanspec as u8 },
        rssi: le16(&bi[78..]) as i16,
        capability: le16(&bi[16..]),
        rsn,
        wpa,
    })
}

fn clm_load(bus: &mut Bus, blob: &[u8]) -> BusResult<()> {
    let mut flag = DLOAD_HANDLER_VER | DL_BEGIN;
    let chunks: Vec<&[u8]> = blob.chunks(CLM_CHUNK).collect();
    for (i, c) in chunks.iter().enumerate() {
        if i + 1 == chunks.len() {
            flag |= DL_END;
        }
        let mut d = Vec::with_capacity(12 + c.len());
        d.extend_from_slice(&flag.to_le_bytes());
        d.extend_from_slice(&DL_TYPE_CLM.to_le_bytes());
        d.extend_from_slice(&(c.len() as u32).to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(c);
        if let Err(err) = bus.set_var("clmload", &d) {
            let status = bus.get_var_u32("clmload_status").ok();
            warn!("clmload chunk {i} failed: {err:?}, clmload_status {status:?}");
            return Err(err);
        }
        flag &= !DL_BEGIN;
    }
    Ok(())
}
