//! GATT client and the HID over GATT profile (HOGP), host role.
//!
//! After the link is encrypted, [`Controller::setup_gatt`] discovers the
//! services, reads the device name and battery level, and for each HID
//! service reads the report map, subscribes to the input reports and
//! starts `usbhidd --stream`. The report map and then every input report
//! go to its stdin as records (`[len u16 LE][data]`; reports carry their
//! report ID first when the map uses IDs), so keyboards, mice and gamepads
//! are handled exactly like USB HID devices.
//!
//! References: Bluetooth Core Specification v5.3 Vol 3 Part F (ATT) and
//! Part G (GATT); HID over GATT Profile 1.0.

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Duration;

use log::{debug, info, warn};

use crate::hci::fmt_addr;
use crate::le::{u16le, Conn, CID_ATT};
use crate::Controller;

/// Our ATT receive MTU.
pub const ATT_MTU: u16 = 185;
const ATT_TIMEOUT: Duration = Duration::from_secs(10);
const USBHIDD: &str = "/usr/lib/drivers/usbhidd";

const ATT_ERROR_RSP: u8 = 0x01;
const ERR_ATTRIBUTE_NOT_FOUND: u8 = 0x0a;

const UUID_PRIMARY_SERVICE: u16 = 0x2800;
const UUID_CHARACTERISTIC: u16 = 0x2803;
const UUID_CCCD: u16 = 0x2902;
const UUID_REPORT_REFERENCE: u16 = 0x2908;
const UUID_DEVICE_NAME: u16 = 0x2a00;
const UUID_BATTERY_SERVICE: u16 = 0x180f;
const UUID_BATTERY_LEVEL: u16 = 0x2a19;
const UUID_HID_SERVICE: u16 = 0x1812;
const UUID_REPORT_MAP: u16 = 0x2a4b;
const UUID_REPORT: u16 = 0x2a4d;
const UUID_PROTOCOL_MODE: u16 = 0x2a4e;

const PROP_NOTIFY: u8 = 0x10;
const PROP_INDICATE: u8 = 0x20;

/// The Bluetooth base UUID, little-endian, without the 16-bit part.
const BASE_UUID: [u8; 16] = [
    0xfb, 0x34, 0x9b, 0x5f, 0x80, 0x00, 0x00, 0x80, 0x00, 0x10, 0x00, 0x00, 0, 0, 0, 0,
];

fn uuid16(b: &[u8]) -> Option<u16> {
    match b.len() {
        2 => Some(u16le(b)),
        16 if b[0..12] == BASE_UUID[0..12] && b[14..16] == [0, 0] => Some(u16le(&b[12..14])),
        _ => None,
    }
}

#[derive(Debug)]
pub enum AttError {
    Code(u8),
    Other(String),
}

impl From<String> for AttError {
    fn from(s: String) -> Self {
        AttError::Other(s)
    }
}

impl std::fmt::Display for AttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttError::Code(c) => write!(f, "ATT error {c:#04x}"),
            AttError::Other(s) => f.write_str(s),
        }
    }
}

struct Characteristic {
    props: u8,
    value: u16,
    uuid: Option<u16>,
    /// Last handle belonging to the characteristic (its descriptors).
    end: u16,
}

pub struct HidDevice {
    /// Input report value handles and their report IDs.
    reports: Vec<(u16, u8)>,
    uses_ids: bool,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    pub report_count: u64,
}

impl Drop for HidDevice {
    fn drop(&mut self) {
        // EOF makes usbhidd exit.
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

impl HidDevice {
    /// Starts `usbhidd --stream` and sends it the report descriptor.
    pub fn spawn(name: &str, map: &[u8], reports: Vec<(u16, u8)>, uses_ids: bool) -> Result<Self, String> {
        let label = if name.is_empty() { "Bluetooth HID" } else { name };
        let mut child = Command::new(USBHIDD)
            .arg("--stream")
            .arg(label)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|err| format!("cannot start {USBHIDD}: {err}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin pipe")?;
        stdin
            .write_all(&record(map))
            .map_err(|err| format!("HID stream: {err}"))?;
        Ok(HidDevice {
            reports,
            uses_ids,
            child: Some(child),
            stdin: Some(stdin),
            report_count: 0,
        })
    }

    /// Passes one input report (with its report ID, if any) to usbhidd.
    pub fn feed(&mut self, addr: &[u8; 6], report: &[u8]) {
        self.report_count += 1;
        if let Some(stdin) = self.stdin.as_mut() {
            if let Err(err) = stdin.write_all(&record(report)) {
                warn!("HID stream of {} closed: {err}", fmt_addr(addr));
                self.stdin = None;
            }
        }
    }
}

fn record(data: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(2 + data.len());
    r.extend_from_slice(&(data.len() as u16).to_le_bytes());
    r.extend_from_slice(data);
    r
}

/// A notification or indication from the server.
pub fn notify(c: &mut Conn, attr: u16, value: &[u8]) {
    for hid in c.hid.iter_mut() {
        let Some(&(_, id)) = hid.reports.iter().find(|(h, _)| *h == attr) else {
            continue;
        };
        let data = if hid.uses_ids {
            [&[id][..], value].concat()
        } else {
            value.to_vec()
        };
        hid.feed(&c.addr, &data);
        return;
    }
    debug!("notification for unknown handle {attr:#06x}");
}

/// Whether a HID report descriptor uses report IDs (has a Report ID item).
pub fn uses_report_ids(map: &[u8]) -> bool {
    let mut i = 0;
    while i < map.len() {
        let prefix = map[i];
        if prefix == 0xfe {
            // Long item: size in the next byte.
            i += 3 + map.get(i + 1).copied().unwrap_or(0) as usize;
            continue;
        }
        let size = match prefix & 3 {
            3 => 4,
            s => s as usize,
        };
        if prefix & 0xfc == 0x84 {
            return true;
        }
        i += 1 + size;
    }
    false
}

impl Controller {
    /// One ATT request; returns the response PDU (opcode `rsp`).
    fn att(&mut self, handle: u16, req: &[u8], rsp: u8) -> Result<Vec<u8>, AttError> {
        self.send_l2cap(handle, CID_ATT, req)?;
        let op = req[0];
        let pdu = self.wait_frame(handle, CID_ATT, ATT_TIMEOUT, |f| {
            f[0] == rsp || (f[0] == ATT_ERROR_RSP && f.len() >= 5 && f[1] == op)
        })?;
        if pdu[0] == ATT_ERROR_RSP {
            return Err(AttError::Code(pdu[4]));
        }
        Ok(pdu)
    }

    fn exchange_mtu(&mut self, handle: u16) {
        let mut req = vec![0x02];
        req.extend_from_slice(&ATT_MTU.to_le_bytes());
        let mtu = match self.att(handle, &req, 0x03) {
            Ok(r) if r.len() >= 3 => u16le(&r[1..3]).clamp(23, ATT_MTU),
            _ => 23,
        };
        if let Some(c) = self.conn_mut(handle) {
            c.mtu = mtu;
        }
    }

    fn mtu(&self, handle: u16) -> u16 {
        self.conn(handle).map_or(23, |c| c.mtu)
    }

    /// Read By Group Type over the whole database: primary services as
    /// (start, end, 16-bit UUID).
    fn primary_services(&mut self, handle: u16) -> Result<Vec<(u16, u16, Option<u16>)>, AttError> {
        let mut out = Vec::new();
        let mut start: u16 = 1;
        loop {
            let mut req = vec![0x10];
            req.extend_from_slice(&start.to_le_bytes());
            req.extend_from_slice(&0xffffu16.to_le_bytes());
            req.extend_from_slice(&UUID_PRIMARY_SERVICE.to_le_bytes());
            let r = match self.att(handle, &req, 0x11) {
                Ok(r) => r,
                Err(AttError::Code(ERR_ATTRIBUTE_NOT_FOUND)) => break,
                Err(err) => return Err(err),
            };
            let len = usize::from(*r.get(1).unwrap_or(&0));
            if len < 6 {
                break;
            }
            let mut last = 0;
            for e in r[2..].chunks_exact(len) {
                let end = u16le(&e[2..4]);
                out.push((u16le(&e[0..2]), end, uuid16(&e[4..])));
                last = end;
            }
            if last == 0xffff || last < start {
                break;
            }
            start = last + 1;
        }
        Ok(out)
    }

    /// Read By Type for characteristic declarations in a service.
    fn characteristics(&mut self, handle: u16, start: u16, end: u16) -> Result<Vec<Characteristic>, AttError> {
        let mut out: Vec<Characteristic> = Vec::new();
        let mut from = start;
        while from <= end {
            let mut req = vec![0x08];
            req.extend_from_slice(&from.to_le_bytes());
            req.extend_from_slice(&end.to_le_bytes());
            req.extend_from_slice(&UUID_CHARACTERISTIC.to_le_bytes());
            let r = match self.att(handle, &req, 0x09) {
                Ok(r) => r,
                Err(AttError::Code(ERR_ATTRIBUTE_NOT_FOUND)) => break,
                Err(err) => return Err(err),
            };
            let len = usize::from(*r.get(1).unwrap_or(&0));
            if len < 7 {
                break;
            }
            let mut last = from;
            for e in r[2..].chunks_exact(len) {
                let decl = u16le(&e[0..2]);
                if let Some(prev) = out.last_mut() {
                    prev.end = decl - 1;
                }
                out.push(Characteristic {
                    props: e[2],
                    value: u16le(&e[3..5]),
                    uuid: uuid16(&e[5..]),
                    end,
                });
                last = decl;
            }
            if last == 0xffff || last < from {
                break;
            }
            from = last + 1;
        }
        Ok(out)
    }

    /// Find Information: descriptor handles and 16-bit UUIDs in a range.
    fn descriptors(&mut self, handle: u16, start: u16, end: u16) -> Result<Vec<(u16, Option<u16>)>, AttError> {
        let mut out = Vec::new();
        let mut from = start;
        while from <= end && from != 0 {
            let mut req = vec![0x04];
            req.extend_from_slice(&from.to_le_bytes());
            req.extend_from_slice(&end.to_le_bytes());
            let r = match self.att(handle, &req, 0x05) {
                Ok(r) => r,
                Err(AttError::Code(ERR_ATTRIBUTE_NOT_FOUND)) => break,
                Err(err) => return Err(err),
            };
            let len = if r.get(1) == Some(&1) { 4 } else { 18 };
            let mut last = from;
            for e in r[2..].chunks_exact(len) {
                let h = u16le(&e[0..2]);
                out.push((h, uuid16(&e[2..])));
                last = h;
            }
            if last == 0xffff || last < from {
                break;
            }
            from = last + 1;
        }
        Ok(out)
    }

    /// Read, continued with Read Blob for long values.
    fn read_long(&mut self, handle: u16, attr: u16) -> Result<Vec<u8>, AttError> {
        let mut req = vec![0x0a];
        req.extend_from_slice(&attr.to_le_bytes());
        let mut value = self.att(handle, &req, 0x0b)?.split_off(1);
        let chunk = usize::from(self.mtu(handle)) - 1;
        let mut last = value.len();
        while last == chunk && value.len() < 4096 {
            let mut req = vec![0x0c];
            req.extend_from_slice(&attr.to_le_bytes());
            req.extend_from_slice(&(value.len() as u16).to_le_bytes());
            match self.att(handle, &req, 0x0d) {
                Ok(r) => {
                    last = r.len() - 1;
                    value.extend_from_slice(&r[1..]);
                }
                // Attribute Not Long / Invalid Offset: the value ended.
                Err(AttError::Code(0x0b | 0x07)) => break,
                Err(err) => return Err(err),
            }
        }
        Ok(value)
    }

    fn write_req(&mut self, handle: u16, attr: u16, value: &[u8]) -> Result<(), AttError> {
        let mut req = vec![0x12];
        req.extend_from_slice(&attr.to_le_bytes());
        req.extend_from_slice(value);
        self.att(handle, &req, 0x13).map(|_| ())
    }

    fn read_by_type(&mut self, handle: u16, start: u16, end: u16, uuid: u16) -> Result<Vec<u8>, AttError> {
        let mut req = vec![0x08];
        req.extend_from_slice(&start.to_le_bytes());
        req.extend_from_slice(&end.to_le_bytes());
        req.extend_from_slice(&uuid.to_le_bytes());
        let r = self.att(handle, &req, 0x09)?;
        let len = usize::from(*r.get(1).unwrap_or(&0));
        if len < 2 || r.len() < 2 + len {
            return Err(AttError::Other("short Read By Type response".into()));
        }
        Ok(r[4..2 + len].to_vec())
    }

    /// Discovers the device and starts its HID streams. Returns a summary.
    pub fn setup_gatt(&mut self, handle: u16) -> Result<String, String> {
        let addr = self.conn(handle).ok_or("disconnected")?.addr;
        self.clear_frames(handle, CID_ATT);
        self.exchange_mtu(handle);
        let name = self
            .read_by_type(handle, 1, 0xffff, UUID_DEVICE_NAME)
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_default();
        let services = self.primary_services(handle).map_err(|e| format!("service discovery: {e}"))?;
        debug!("services of {}: {services:x?}", fmt_addr(&addr));

        let mut battery = None;
        if let Some(&(s, e, _)) = services.iter().find(|s| s.2 == Some(UUID_BATTERY_SERVICE)) {
            battery = self
                .read_by_type(handle, s, e, UUID_BATTERY_LEVEL)
                .ok()
                .and_then(|v| v.first().copied());
        }

        let mut hids = Vec::new();
        for &(start, end, _) in services.iter().filter(|s| s.2 == Some(UUID_HID_SERVICE)) {
            match self.setup_hid(handle, start, end, &name) {
                Ok(hid) => hids.push(hid),
                Err(err) => warn!("HID service {start:#06x} of {}: {err}", fmt_addr(&addr)),
            }
        }
        let summary = format!(
            "{} {:?}: {} services, {} HID, battery {}",
            fmt_addr(&addr),
            name,
            services.len(),
            hids.len(),
            battery.map_or("?".to_string(), |b| format!("{b}%"))
        );
        info!("{summary}");
        let c = self.conn_mut(handle).ok_or("disconnected")?;
        c.name = name;
        c.battery = battery;
        c.hid = hids;
        Ok(summary)
    }

    fn setup_hid(&mut self, handle: u16, start: u16, end: u16, name: &str) -> Result<HidDevice, String> {
        let chars = self.characteristics(handle, start, end).map_err(|e| format!("characteristics: {e}"))?;
        let map_char = chars
            .iter()
            .find(|c| c.uuid == Some(UUID_REPORT_MAP))
            .ok_or("no report map")?;
        let map = self
            .read_long(handle, map_char.value)
            .map_err(|e| format!("reading the report map: {e}"))?;
        let mut reports = Vec::new();
        for c in chars.iter().filter(|c| c.uuid == Some(UUID_REPORT)) {
            if c.props & (PROP_NOTIFY | PROP_INDICATE) == 0 {
                continue;
            }
            let descs = self
                .descriptors(handle, c.value + 1, c.end)
                .map_err(|e| format!("descriptors: {e}"))?;
            let mut id = 0;
            if let Some(&(h, _)) = descs.iter().find(|d| d.1 == Some(UUID_REPORT_REFERENCE)) {
                let r = self.read_long(handle, h).map_err(|e| format!("report reference: {e}"))?;
                if r.len() >= 2 && r[1] != 1 {
                    continue; // not an input report
                }
                id = r.first().copied().unwrap_or(0);
            }
            if let Some(&(h, _)) = descs.iter().find(|d| d.1 == Some(UUID_CCCD)) {
                let v: u16 = if c.props & PROP_NOTIFY != 0 { 1 } else { 2 };
                self.write_req(handle, h, &v.to_le_bytes())
                    .map_err(|e| format!("enabling notifications: {e}"))?;
            }
            reports.push((c.value, id));
        }
        if reports.is_empty() {
            return Err("no input reports".into());
        }
        if let Some(pm) = chars.iter().find(|c| c.uuid == Some(UUID_PROTOCOL_MODE)) {
            // Report protocol (Write Without Response).
            let mut cmd = vec![0x52];
            cmd.extend_from_slice(&pm.value.to_le_bytes());
            cmd.push(1);
            let _ = self.send_l2cap(handle, CID_ATT, &cmd);
        }
        let uses_ids = uses_report_ids(&map);
        info!(
            "HID service {start:#06x}: report map {} bytes, input reports {reports:?}, report IDs {uses_ids}",
            map.len()
        );
        HidDevice::spawn(name, &map, reports, uses_ids)
    }
}

/// Connects, secures the link and starts HID: the `connect` operation.
pub fn connect(ctl: &mut Controller, addr: [u8; 6], addr_type: u8) -> Result<String, String> {
    ctl.le.auto_skip.retain(|a| *a != addr);
    let handle = ctl.le_connect(addr, addr_type)?;
    setup(ctl, handle)
}

/// Secures a new connection and starts HID.
pub fn setup(ctl: &mut Controller, handle: u16) -> Result<String, String> {
    let addr = ctl.conn(handle).ok_or("disconnected")?.addr;
    if let Err(err) = ctl.secure(handle) {
        let _ = ctl.le_disconnect(handle);
        return Err(err);
    }
    if ctl.conn(handle).is_some_and(|c| !c.hid.is_empty()) {
        return Ok(format!("{} already set up", fmt_addr(&addr)));
    }
    ctl.setup_gatt(handle)
}
