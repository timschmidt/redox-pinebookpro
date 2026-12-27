//! HCI over the UART transport (H4): packet framing, commands, the Broadcom
//! patch RAM download, and discovery (BR/EDR inquiry and LE scanning).
//!
//! References: Bluetooth Core Specification v5.3 Vol 4 Part A (UART
//! transport) and Vol 4 Part E (HCI), Linux drivers/bluetooth/btbcm.c
//! (patch RAM) and hci_bcm.c (baud rate change).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::irq::IrqWaiter;
use crate::uart::Uart;

pub const H4_COMMAND: u8 = 0x01;
pub const H4_ACL: u8 = 0x02;
pub const H4_SCO: u8 = 0x03;
pub const H4_EVENT: u8 = 0x04;
pub const H4_ISO: u8 = 0x05;

const EVT_INQUIRY_COMPLETE: u8 = 0x01;
const EVT_INQUIRY_RESULT: u8 = 0x02;
const EVT_REMOTE_NAME: u8 = 0x07;
const EVT_COMMAND_COMPLETE: u8 = 0x0e;
const EVT_COMMAND_STATUS: u8 = 0x0f;
const EVT_HARDWARE_ERROR: u8 = 0x10;
const EVT_INQUIRY_RESULT_RSSI: u8 = 0x22;
const EVT_EXTENDED_INQUIRY_RESULT: u8 = 0x2f;
const EVT_LE_META: u8 = 0x3e;
const LE_ADVERTISING_REPORT: u8 = 0x02;

pub const OP_INQUIRY: u16 = 0x0401;
pub const OP_REMOTE_NAME_REQUEST: u16 = 0x0419;
pub const OP_SET_EVENT_MASK: u16 = 0x0c01;
pub const OP_RESET: u16 = 0x0c03;
pub const OP_READ_LOCAL_NAME: u16 = 0x0c14;
pub const OP_WRITE_INQUIRY_MODE: u16 = 0x0c45;
pub const OP_READ_LOCAL_VERSION: u16 = 0x1001;
pub const OP_READ_BD_ADDR: u16 = 0x1009;
pub const OP_LE_SET_SCAN_PARAMETERS: u16 = 0x200b;
pub const OP_LE_SET_SCAN_ENABLE: u16 = 0x200c;
const OP_BCM_UPDATE_BAUD_RATE: u16 = 0xfc18;
const OP_BCM_WRITE_UART_CLOCK: u16 = 0xfc45;
const OP_BCM_DOWNLOAD_MINIDRIVER: u16 = 0xfc2e;

/// General/Unlimited Inquiry Access Code.
const GIAC: [u8; 3] = [0x33, 0x8b, 0x9e];

const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum Packet {
    Event { code: u8, params: Vec<u8> },
    Acl(Vec<u8>),
    Sco(Vec<u8>),
    Iso(Vec<u8>),
}

impl Packet {
    /// The packet in H4 framing (type byte and HCI packet).
    pub fn to_h4(&self) -> Vec<u8> {
        match self {
            Packet::Event { code, params } => {
                let mut v = vec![H4_EVENT, *code, params.len() as u8];
                v.extend_from_slice(params);
                v
            }
            Packet::Acl(d) => [&[H4_ACL][..], d].concat(),
            Packet::Sco(d) => [&[H4_SCO][..], d].concat(),
            Packet::Iso(d) => [&[H4_ISO][..], d].concat(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LocalVersion {
    pub hci_version: u8,
    pub hci_revision: u16,
    pub lmp_version: u8,
    pub manufacturer: u16,
    pub lmp_subversion: u16,
}

pub fn fmt_addr(a: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        a[5], a[4], a[3], a[2], a[1], a[0]
    )
}

/// A device seen during discovery.
#[derive(Clone, Debug)]
pub struct Found {
    pub addr: [u8; 6],
    pub le: bool,
    /// LE: 0 public, 1 random.
    pub addr_type: u8,
    pub rssi: Option<i8>,
    pub class: Option<u32>,
    pub name: Option<String>,
    pub reports: u32,
    /// BR/EDR: page scan repetition mode and clock offset (bit 15 set:
    /// valid), for paging it.
    pub page: Option<(u8, u16)>,
}

impl Found {
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{} {}",
            if self.le { "le     " } else { "br/edr " },
            fmt_addr(&self.addr)
        );
        if self.le {
            s.push_str(if self.addr_type == 0 { " public" } else { " random" });
        }
        if let Some(rssi) = self.rssi {
            s.push_str(&format!(" rssi {rssi}"));
        }
        if let Some(class) = self.class {
            s.push_str(&format!(" class {class:#08x}"));
        }
        if let Some(name) = &self.name {
            s.push_str(&format!(" name {name:?}"));
        }
        s
    }
}

/// Name from EIR / advertising data (complete or shortened local name).
fn eir_name(mut data: &[u8]) -> Option<String> {
    let mut short = None;
    while data.len() >= 2 {
        let len = data[0] as usize;
        if len == 0 || len + 1 > data.len() {
            break;
        }
        let (ty, value) = (data[1], &data[2..=len]);
        match ty {
            0x09 => return Some(String::from_utf8_lossy(value).into_owned()),
            0x08 => short = Some(String::from_utf8_lossy(value).into_owned()),
            _ => {}
        }
        data = &data[len + 1..];
    }
    short
}

pub struct Hci {
    pub uart: Uart,
    irq: Option<IrqWaiter>,
    rx: Vec<u8>,
    /// Packets received while waiting for something else.
    pub backlog: VecDeque<Packet>,
    resyncs: u32,
    last_header: Vec<u8>,
}

impl Hci {
    pub fn new(uart: Uart, irq: Option<IrqWaiter>) -> Self {
        let mut hci = Self {
            uart,
            irq,
            rx: Vec::new(),
            backlog: VecDeque::new(),
            resyncs: 0,
            last_header: Vec::new(),
        };
        hci.uart.set_rx_irq(hci.irq.is_some());
        hci
    }

    pub fn has_irq(&self) -> bool {
        self.irq.is_some()
    }

    /// Bytes skipped to find the next packet start (framing errors).
    pub fn resyncs(&self) -> u32 {
        self.resyncs
    }

    /// Discards buffered input (after a baud rate change or reset).
    pub fn flush_input(&mut self) {
        let mut junk = Vec::new();
        self.uart.read_available(&mut junk);
        if !junk.is_empty() || !self.rx.is_empty() {
            debug!("discarding {} buffered bytes", junk.len() + self.rx.len());
        }
        self.rx.clear();
    }

    pub fn send(&mut self, h4: &[u8]) -> Result<(), String> {
        self.uart.write_all(h4)
    }

    pub fn send_command(&mut self, opcode: u16, params: &[u8]) -> Result<(), String> {
        let mut pkt = Vec::with_capacity(4 + params.len());
        pkt.push(H4_COMMAND);
        pkt.extend_from_slice(&opcode.to_le_bytes());
        pkt.push(params.len() as u8);
        pkt.extend_from_slice(params);
        self.send(&pkt)
    }

    /// Reads what the UART has, waiting up to `timeout` for data.
    fn fill(&mut self, timeout: Duration) {
        if self.uart.read_available(&mut self.rx) > 0 {
            return;
        }
        match self.irq.as_mut() {
            Some(irq) => {
                if irq.wait(timeout) {
                    self.uart.read_available(&mut self.rx);
                    self.uart.ack_irq();
                    irq.ack();
                }
            }
            None => {
                std::thread::sleep(timeout.min(Duration::from_millis(1)));
                self.uart.read_available(&mut self.rx);
            }
        }
    }

    /// Parses one packet from the receive buffer.
    fn parse(&mut self) -> Option<Packet> {
        loop {
            let ty = *self.rx.first()?;
            let (header, len) = match ty {
                H4_EVENT if self.rx.len() >= 3 => (3, self.rx[2] as usize),
                H4_ACL if self.rx.len() >= 5 => {
                    (5, u16::from_le_bytes([self.rx[3], self.rx[4]]) as usize)
                }
                H4_SCO if self.rx.len() >= 4 => (4, self.rx[3] as usize),
                H4_ISO if self.rx.len() >= 5 => {
                    (5, (u16::from_le_bytes([self.rx[3], self.rx[4]]) & 0x3fff) as usize)
                }
                H4_EVENT | H4_ACL | H4_SCO | H4_ISO => return None,
                other => {
                    // Not a packet start: skip the byte. Logging is slow and
                    // the controller drops voice data meanwhile: once only
                    // (the count is in /scheme/bluetooth/info).
                    if self.resyncs == 0 {
                        warn!(
                            "HCI: skipping unexpected byte {other:#04x} after packet {:02x?}",
                            self.last_header
                        );
                    }
                    self.resyncs += 1;
                    self.rx.remove(0);
                    continue;
                }
            };
            if self.rx.len() < header + len {
                return None;
            }
            let pkt: Vec<u8> = self.rx.drain(..header + len).collect();
            self.last_header = pkt[..header.min(pkt.len())].to_vec();
            return Some(match ty {
                H4_EVENT => Packet::Event {
                    code: pkt[1],
                    params: pkt[3..].to_vec(),
                },
                H4_ACL => Packet::Acl(pkt[1..].to_vec()),
                H4_SCO => Packet::Sco(pkt[1..].to_vec()),
                _ => Packet::Iso(pkt[1..].to_vec()),
            });
        }
    }

    /// The next packet from the controller, or `None` after `timeout`.
    pub fn recv(&mut self, timeout: Duration) -> Option<Packet> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pkt) = self.parse() {
                if let Packet::Event {
                    code: EVT_HARDWARE_ERROR,
                    params,
                } = &pkt
                {
                    warn!("HCI hardware error {params:02x?}");
                }
                return Some(pkt);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            self.fill(deadline - now);
        }
    }

    /// Sends a command and waits for its Command Complete (returning the
    /// return parameters, status first) or failed Command Status. Other
    /// packets go to the backlog.
    pub fn command_timeout(
        &mut self,
        opcode: u16,
        params: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        self.send_command(opcode, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(pkt) = self.recv(left) else {
                return Err(format!("HCI command {opcode:#06x}: no response"));
            };
            match &pkt {
                Packet::Event {
                    code: EVT_COMMAND_COMPLETE,
                    params: p,
                } if p.len() >= 3 && u16::from_le_bytes([p[1], p[2]]) == opcode => {
                    let ret = p[3..].to_vec();
                    return match ret.first() {
                        Some(&0) | None => Ok(ret),
                        Some(&status) => Err(format!(
                            "HCI command {opcode:#06x} failed with status {status:#04x}"
                        )),
                    };
                }
                Packet::Event {
                    code: EVT_COMMAND_STATUS,
                    params: p,
                } if p.len() >= 4 && u16::from_le_bytes([p[2], p[3]]) == opcode => {
                    return match p[0] {
                        0 => Ok(vec![0]),
                        status => Err(format!(
                            "HCI command {opcode:#06x} failed with status {status:#04x}"
                        )),
                    };
                }
                _ => self.backlog.push_back(pkt),
            }
        }
    }

    pub fn command(&mut self, opcode: u16, params: &[u8]) -> Result<Vec<u8>, String> {
        self.command_timeout(opcode, params, COMMAND_TIMEOUT)
    }

    pub fn reset(&mut self) -> Result<(), String> {
        self.command(OP_RESET, &[]).map(|_| ())
    }

    pub fn read_local_version(&mut self) -> Result<LocalVersion, String> {
        let r = self.command(OP_READ_LOCAL_VERSION, &[])?;
        if r.len() < 9 {
            return Err("short Read Local Version reply".into());
        }
        Ok(LocalVersion {
            hci_version: r[1],
            hci_revision: u16::from_le_bytes([r[2], r[3]]),
            lmp_version: r[4],
            manufacturer: u16::from_le_bytes([r[5], r[6]]),
            lmp_subversion: u16::from_le_bytes([r[7], r[8]]),
        })
    }

    pub fn read_bd_addr(&mut self) -> Result<[u8; 6], String> {
        let r = self.command(OP_READ_BD_ADDR, &[])?;
        r.get(1..7)
            .and_then(|a| a.try_into().ok())
            .ok_or_else(|| "short Read BD_ADDR reply".into())
    }

    pub fn read_local_name(&mut self) -> Result<String, String> {
        let r = self.command(OP_READ_LOCAL_NAME, &[])?;
        let name = r.get(1..).unwrap_or(&[]);
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        Ok(String::from_utf8_lossy(&name[..end]).into_owned())
    }

    /// Broadcom patch RAM download (btbcm_patchram): the .hcd file is a
    /// sequence of HCI commands (Write RAM records, then Launch RAM). The
    /// controller restarts at its default baud rate afterwards.
    pub fn load_patchram(&mut self, fw: &[u8]) -> Result<usize, String> {
        self.command(OP_BCM_DOWNLOAD_MINIDRIVER, &[])?;
        std::thread::sleep(Duration::from_millis(50));
        let mut off = 0;
        let mut records = 0;
        while off < fw.len() {
            if off + 3 > fw.len() {
                return Err(format!("truncated firmware record at {off:#x}"));
            }
            let opcode = u16::from_le_bytes([fw[off], fw[off + 1]]);
            let len = fw[off + 2] as usize;
            let data = fw
                .get(off + 3..off + 3 + len)
                .ok_or_else(|| format!("truncated firmware record at {off:#x}"))?;
            self.command(opcode, data)
                .map_err(|err| format!("firmware record {records} at {off:#x}: {err}"))?;
            off += 3 + len;
            records += 1;
        }
        // Launch RAM: the new firmware boots.
        std::thread::sleep(Duration::from_millis(250));
        Ok(records)
    }

    /// Switch controller and host to `baud` (hci_bcm bcm_set_baudrate).
    pub fn set_baudrate(&mut self, baud: u32) -> Result<(), String> {
        if baud > 3_000_000 {
            // 48 MHz UART clock for the higher rates.
            self.command(OP_BCM_WRITE_UART_CLOCK, &[1])?;
        }
        let mut params = [0u8; 6];
        params[2..].copy_from_slice(&baud.to_le_bytes());
        self.command(OP_BCM_UPDATE_BAUD_RATE, &params)?;
        self.uart.set_baud(baud)?;
        std::thread::sleep(Duration::from_millis(10));
        self.flush_input();
        Ok(())
    }

    /// Enables the events discovery needs: inquiry results with RSSI and
    /// extended inquiry results, and LE meta events.
    pub fn setup_discovery(&mut self) -> Result<(), String> {
        self.command(OP_SET_EVENT_MASK, &crate::le::EVENT_MASK.to_le_bytes())?;
        // Inquiry result format: 2 = with RSSI or extended (EIR).
        self.command(OP_WRITE_INQUIRY_MODE, &[2])?;
        Ok(())
    }

    fn found<'a>(list: &'a mut Vec<Found>, addr: [u8; 6], le: bool) -> &'a mut Found {
        let idx = match list.iter().position(|f| f.addr == addr && f.le == le) {
            Some(idx) => idx,
            None => {
                list.push(Found {
                    addr,
                    le,
                    addr_type: 0,
                    rssi: None,
                    class: None,
                    name: None,
                    reports: 0,
                    page: None,
                });
                list.len() - 1
            }
        };
        let f = &mut list[idx];
        f.reports += 1;
        f
    }

    /// Whether an event carries discovery results (other packets go back
    /// to the backlog for the LE host).
    fn is_discovery_event(code: u8, p: &[u8]) -> bool {
        matches!(
            code,
            EVT_INQUIRY_COMPLETE
                | EVT_INQUIRY_RESULT
                | EVT_REMOTE_NAME
                | EVT_INQUIRY_RESULT_RSSI
                | EVT_EXTENDED_INQUIRY_RESULT
        ) || (code == EVT_LE_META && p.first() == Some(&LE_ADVERTISING_REPORT))
    }

    /// Records discovery results from an event; returns true for Inquiry
    /// Complete.
    fn discovery_event(list: &mut Vec<Found>, code: u8, p: &[u8]) -> bool {
        match code {
            EVT_INQUIRY_COMPLETE => return true,
            EVT_INQUIRY_RESULT if !p.is_empty() => {
                for r in p[1..].chunks_exact(14).take(p[0] as usize) {
                    let f = Self::found(list, r[0..6].try_into().unwrap(), false);
                    f.class = Some(u32::from_le_bytes([r[9], r[10], r[11], 0]));
                    f.page = Some((r[6], u16::from_le_bytes([r[12], r[13]]) | 0x8000));
                }
            }
            EVT_INQUIRY_RESULT_RSSI if !p.is_empty() => {
                for r in p[1..].chunks_exact(14).take(p[0] as usize) {
                    let f = Self::found(list, r[0..6].try_into().unwrap(), false);
                    f.class = Some(u32::from_le_bytes([r[8], r[9], r[10], 0]));
                    f.rssi = Some(r[13] as i8);
                    f.page = Some((r[6], u16::from_le_bytes([r[11], r[12]]) | 0x8000));
                }
            }
            EVT_EXTENDED_INQUIRY_RESULT if p.len() >= 15 => {
                let f = Self::found(list, p[1..7].try_into().unwrap(), false);
                f.class = Some(u32::from_le_bytes([p[9], p[10], p[11], 0]));
                f.rssi = Some(p[14] as i8);
                f.page = Some((p[7], u16::from_le_bytes([p[12], p[13]]) | 0x8000));
                if let Some(name) = eir_name(&p[15..]) {
                    f.name = Some(name);
                }
            }
            EVT_REMOTE_NAME if p.len() >= 7 && p[0] == 0 => {
                let addr: [u8; 6] = p[1..7].try_into().unwrap();
                if let Some(f) = list.iter_mut().find(|f| f.addr == addr && !f.le) {
                    let name = &p[7..];
                    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
                    f.name = Some(String::from_utf8_lossy(&name[..end]).into_owned());
                }
            }
            EVT_LE_META if p.first() == Some(&LE_ADVERTISING_REPORT) && p.len() >= 2 => {
                let mut rest = &p[2..];
                for _ in 0..p[1] {
                    if rest.len() < 9 {
                        break;
                    }
                    let addr_type = rest[1];
                    let addr: [u8; 6] = rest[2..8].try_into().unwrap();
                    let len = rest[8] as usize;
                    if rest.len() < 9 + len + 1 {
                        break;
                    }
                    let data = &rest[9..9 + len];
                    let rssi = rest[9 + len] as i8;
                    let f = Self::found(list, addr, true);
                    f.addr_type = addr_type;
                    f.rssi = Some(rssi);
                    if let Some(name) = eir_name(data) {
                        f.name = Some(name);
                    }
                    rest = &rest[9 + len + 1..];
                }
            }
            _ => {}
        }
        false
    }

    /// BR/EDR inquiry for `units` × 1.28 s, then remote name requests for
    /// devices that did not send their name.
    pub fn inquiry(&mut self, units: u8) -> Result<Vec<Found>, String> {
        let mut list = Vec::new();
        let mut params = GIAC.to_vec();
        params.extend_from_slice(&[units, 0]);
        self.command(OP_INQUIRY, &params)?;
        let deadline = Instant::now() + Duration::from_millis(u64::from(units) * 1280 + 2000);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.recv(left) {
                Some(Packet::Event { code, params }) if Self::is_discovery_event(code, &params) => {
                    if Self::discovery_event(&mut list, code, &params) {
                        break;
                    }
                }
                Some(other) => self.backlog.push_back(other),
                None => {
                    warn!("inquiry did not complete");
                    break;
                }
            }
        }
        for i in 0..list.len() {
            if list[i].name.is_some() {
                continue;
            }
            let mut params = list[i].addr.to_vec();
            let (psrm, clock) = list[i].page.unwrap_or((0x01, 0));
            params.extend_from_slice(&[psrm, 0x00]);
            params.extend_from_slice(&clock.to_le_bytes());
            if self.command(OP_REMOTE_NAME_REQUEST, &params).is_err() {
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(6);
            while let Some(pkt) = self.recv(deadline.saturating_duration_since(Instant::now())) {
                match pkt {
                    Packet::Event { code, params } if Self::is_discovery_event(code, &params) => {
                        Self::discovery_event(&mut list, code, &params);
                        if code == EVT_REMOTE_NAME {
                            break;
                        }
                    }
                    other => self.backlog.push_back(other),
                }
            }
        }
        Ok(list)
    }

    /// Active LE scan for `duration`.
    pub fn le_scan(&mut self, duration: Duration) -> Result<Vec<Found>, String> {
        let mut list = Vec::new();
        // Active scanning, 10 ms interval and window, public address, no
        // filter policy.
        self.command(
            OP_LE_SET_SCAN_PARAMETERS,
            &[0x01, 0x10, 0x00, 0x10, 0x00, 0x00, 0x00],
        )?;
        self.command(OP_LE_SET_SCAN_ENABLE, &[0x01, 0x00])?;
        let deadline = Instant::now() + duration;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.recv(left) {
                Some(Packet::Event { code, params }) if Self::is_discovery_event(code, &params) => {
                    Self::discovery_event(&mut list, code, &params);
                }
                Some(other) => self.backlog.push_back(other),
                None => {}
            }
        }
        self.command(OP_LE_SET_SCAN_ENABLE, &[0x00, 0x00])?;
        // Reports that arrived before the disable completed.
        for pkt in std::mem::take(&mut self.backlog) {
            match pkt {
                Packet::Event { code, params } if Self::is_discovery_event(code, &params) => {
                    Self::discovery_event(&mut list, code, &params);
                }
                other => self.backlog.push_back(other),
            }
        }
        Ok(list)
    }
}

/// Firmware file name for a device tree compatible ("brcm,bcm4345c5" ->
/// "BCM4345C5.hcd").
pub fn firmware_name(compatible: &str) -> String {
    let chip = compatible.rsplit(',').next().unwrap_or(compatible);
    format!("{}.hcd", chip.to_ascii_uppercase())
}

pub fn describe_version(v: &LocalVersion) -> String {
    format!(
        "HCI {:#04x} rev {:#06x}, LMP {:#04x} subversion {:#06x}, manufacturer {:#06x}",
        v.hci_version, v.hci_revision, v.lmp_version, v.lmp_subversion, v.manufacturer
    )
}

/// Logs the UART line error counters if any are set.
pub fn log_line_errors(hci: &Hci) {
    let e = hci.uart.errors();
    if e.overrun + e.parity + e.framing + e.breaks > 0 || hci.resyncs() > 0 {
        info!(
            "UART errors: overrun {} parity {} framing {} break {}, HCI resyncs {}",
            e.overrun,
            e.parity,
            e.framing,
            e.breaks,
            hci.resyncs()
        );
    }
}
