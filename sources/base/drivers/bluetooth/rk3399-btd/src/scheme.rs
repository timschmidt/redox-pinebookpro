//! The `bluetooth` scheme.
//!
//! - `/scheme/bluetooth/info`     controller address, name, firmware, state
//! - `/scheme/bluetooth/scan`     reading (at offset 0) runs a BR/EDR inquiry
//!   and an LE scan (about 10 s) and returns one line per device
//! - `/scheme/bluetooth/devices`  the result of the last scan
//! - `/scheme/bluetooth/power`    `1` or `0`; root may write it to power the
//!   controller up or down
//! - `/scheme/bluetooth/connect`  root writes
//!   `AA:BB:CC:DD:EE:FF [public|random|bredr]` to connect to a HID device
//!   (keyboard, mouse...): pairs or uses the stored bond, then starts its
//!   input. Devices the last scan found by inquiry, and classic bonds, use
//!   BR/EDR; others LE. Errors show in `info`.
//! - `/scheme/bluetooth/pairing`  the passkey to type on a classic keyboard
//!   being paired, if any
//! - `/scheme/bluetooth/disconnect`  root writes an address
//! - `/scheme/bluetooth/connections` one line per connection
//! - `/scheme/bluetooth/bonds`    paired devices (without keys)
//! - `/scheme/bluetooth/unpair`   root writes an address to forget its bond
//! - `/scheme/bluetooth/discoverable`  seconds left in which other devices
//!   (headphones, phones) can find us and pair; root writes a number of
//!   seconds (`on`: 120, `0`/`off`: stop)
//! - `/scheme/bluetooth/audio`    16-bit stereo 44.1 kHz PCM for the A2DP
//!   stream; opening it fails with ENODEV unless headphones are streaming
//! - `/scheme/bluetooth/voice`    hands-free voice, 16-bit mono 8 kHz PCM in
//!   both directions (reads: headset microphone, writes: its speaker);
//!   opening it brings up the SCO link to a connected hands-free headset
//!   (ENODEV if there is none), closing the last handle takes it down

use log::{error, info, warn};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::data::Stat;
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::error::{Error, Result, EACCES, EBADF, EINVAL, EIO, EISDIR, ENODEV, ENOENT, ENOTDIR};
use syscall::flag::{MODE_DIR, MODE_FILE, O_ACCMODE, O_DIRECTORY, O_RDONLY, O_STAT};
use syscall::schemev2::NewFdFlags;

use std::sync::MutexGuard;

use crate::hci::{describe_version, fmt_addr, Found};
use crate::smp::{self, parse_addr};
use crate::{Controller, Shared};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Root,
    Info,
    Scan,
    Devices,
    Power,
    Connect,
    Disconnect,
    Connections,
    Bonds,
    Unpair,
    Pairing,
    Audio,
    Discoverable,
    Voice,
}

const FILES: &[(&str, Kind)] = &[
    ("info", Kind::Info),
    ("scan", Kind::Scan),
    ("devices", Kind::Devices),
    ("power", Kind::Power),
    ("connect", Kind::Connect),
    ("disconnect", Kind::Disconnect),
    ("connections", Kind::Connections),
    ("bonds", Kind::Bonds),
    ("unpair", Kind::Unpair),
    ("pairing", Kind::Pairing),
    ("audio", Kind::Audio),
    ("discoverable", Kind::Discoverable),
    ("voice", Kind::Voice),
];

impl Kind {
    fn writable(self) -> bool {
        matches!(self, Kind::Power | Kind::Connect | Kind::Disconnect | Kind::Unpair | Kind::Audio | Kind::Discoverable | Kind::Voice)
    }
}

struct Handle {
    kind: Kind,
    data: Vec<u8>,
    stat: bool,
}

pub struct BtScheme {
    ctl: Shared,
    last_error: Option<String>,
    devices: String,
    found: Vec<Found>,
    handles: HandleMap<Handle>,
    root_id: Option<usize>,
    /// Open `voice` handles: the SCO link stays up while there are any.
    voice_handles: usize,
}

impl BtScheme {
    pub fn new(ctl: Shared, last_error: Option<String>) -> Self {
        Self {
            ctl,
            last_error,
            devices: String::new(),
            found: Vec::new(),
            handles: HandleMap::new(),
            root_id: None,
            voice_handles: 0,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Controller>> {
        self.ctl.controller.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn info_text(&self) -> String {
        let mut s = format!(
            "chip={}\nuart={}\n",
            self.ctl.node.compatible, self.ctl.node.uart_index
        );
        match self.lock().as_ref() {
            Some(c) => {
                s.push_str("power=1\n");
                s.push_str(&format!("address={}\n", fmt_addr(&c.addr)));
                s.push_str(&format!("name={}\n", c.name));
                s.push_str(&format!(
                    "firmware={}\n",
                    c.firmware.as_deref().unwrap_or("rom")
                ));
                s.push_str(&format!("version={}\n", describe_version(&c.version)));
                s.push_str(&format!("baud={}\n", c.hci.uart.baud()));
                let e = &c.hci.uart.errors();
                s.push_str(&format!(
                    "line_errors={} overrun, {} parity, {} framing, {} resyncs\n",
                    e.overrun,
                    e.parity,
                    e.framing,
                    c.hci.resyncs()
                ));
            }
            None => s.push_str("power=0\n"),
        }
        if let Some(e) = self.last_error.as_ref() {
            s.push_str(&format!("error={e}\n"));
        }
        s
    }

    fn scan(&mut self) -> Result<String> {
        let mut guard = self.ctl.controller.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ctl) = guard.as_mut() else {
            return Err(Error::new(EIO));
        };
        let mut found = Vec::new();
        ctl.auto_cancel();
        let result = (|| -> std::result::Result<String, String> {
            ctl.hci.setup_discovery()?;
            let mut out = String::new();
            for f in ctl.hci.inquiry(4)? {
                out.push_str(&f.describe());
                out.push('\n');
                found.push(f);
            }
            for f in ctl.hci.le_scan(std::time::Duration::from_secs(5))? {
                out.push_str(&f.describe());
                out.push('\n');
                found.push(f);
            }
            Ok(out)
        })();
        drop(guard);
        match result {
            Ok(out) => {
                self.found = found;
                info!("scan: {} device(s)", out.lines().count());
                self.devices = out.clone();
                Ok(out)
            }
            Err(err) => {
                warn!("scan failed: {err}");
                self.last_error = Some(err);
                Err(Error::new(EIO))
            }
        }
    }

    fn access(&self) -> Result<common::resume::DeviceAccess> {
        self.ctl.access().map_err(|err| {
            if err.kind() != std::io::ErrorKind::WouldBlock {
                warn!("Bluetooth unavailable: {err}");
            }
            Error::new(EIO)
        })
    }

    fn set_power(&mut self, on: bool) -> Result<()> {
        self.ctl.set_power(on).map_err(|err| {
            error!("power change failed: {err}");
            self.last_error = Some(err.to_string());
            Error::new(EIO)
        })?;
        self.last_error = None;
        Ok(())
    }

    fn connections_text(&self) -> String {
        let guard = self.lock();
        let Some(ctl) = guard.as_ref() else {
            return String::new();
        };
        let mut s = String::new();
        for c in &ctl.le.conns {
            let reports: u64 = c.hid.iter().map(|h| h.report_count).sum();
            s.push_str(&format!(
                "{} link={} handle={} encrypted={} bonded={} hid={} reports={} battery={} name={}\n",
                fmt_addr(&c.addr),
                match (c.classic, c.br.sniff) {
                    (false, _) => "le",
                    (true, false) => "bredr",
                    (true, true) => "bredr(sniff)",
                },
                c.handle,
                u8::from(c.encrypted),
                u8::from(c.bonded),
                c.hid.len(),
                reports,
                c.battery.map_or("?".to_string(), |b| format!("{b}%")),
                c.name
            ));
            if let Some(a) = ctl.a2dp.as_ref().filter(|a| a.handle == c.handle) {
                s.push_str(&format!("  a2dp: {} packets={}\n", a.describe(), a.packets));
            }
            if let Some(h) = ctl.hfp.as_ref().filter(|h| h.handle == c.handle) {
                s.push_str(&format!("  hfp: {}\n", h.describe()));
            }
            if let Some(a) = ctl.avrcp.as_ref().filter(|a| a.handle == c.handle) {
                s.push_str(&format!("  avrcp: commands={} last={}\n", a.commands, a.last.unwrap_or("-")));
            }
        }
        s
    }

    fn bonds_text() -> String {
        let named = |name: &str| if name.is_empty() { String::new() } else { format!(" {name}") };
        let le = smp::load_bonds().into_iter().map(|b| {
            format!(
                "{} {}{}\n",
                fmt_addr(&b.addr),
                if b.addr_type == 0 { "public" } else { "random" },
                named(&b.name)
            )
        });
        let br = crate::bredr::load_bonds()
            .into_iter()
            .map(|b| format!("{} bredr{}\n", fmt_addr(&b.addr), named(&b.name)));
        le.chain(br).collect()
    }

    /// Runs an operation on the controller; failures are logged and kept
    /// for `info`.
    fn with_ctl(
        &mut self,
        what: &str,
        f: impl FnOnce(&mut Controller) -> std::result::Result<String, String>,
    ) -> Result<()> {
        let result = {
            let mut guard = self.ctl.controller.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(ctl) => f(ctl),
                None => Err("controller is off".to_string()),
            }
        };
        match result {
            Ok(msg) => {
                info!("{what}: {msg}");
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                warn!("{what} failed: {err}");
                self.last_error = Some(format!("{what}: {err}"));
                Err(Error::new(EIO))
            }
        }
    }

    fn connect(&mut self, arg: &str) -> Result<()> {
        let mut words = arg.split_whitespace();
        let addr = words.next().and_then(parse_addr).ok_or(Error::new(EINVAL))?;
        let word = words.next();
        let classic = match word {
            Some("bredr") => true,
            Some(_) => false,
            // Found by inquiry, or bonded over BR/EDR (and not over LE).
            None => {
                self.found.iter().any(|f| f.addr == addr && !f.le)
                    || (crate::bredr::load_bonds().iter().any(|b| b.addr == addr)
                        && !smp::load_bonds().iter().any(|b| b.addr == addr))
            }
        };
        if classic {
            let page = self.found.iter().find(|f| f.addr == addr && !f.le).and_then(|f| f.page);
            return self.with_ctl("connect", |ctl| ctl.br_connect(addr, page));
        }
        let addr_type = match word {
            Some("public") => 0,
            Some("random") => 1,
            Some(_) => return Err(Error::new(EINVAL)),
            // From the last scan or the bond, else public.
            None => self
                .found
                .iter()
                .find(|f| f.addr == addr)
                .map(|f| f.addr_type)
                .or_else(|| smp::load_bonds().iter().find(|b| b.addr == addr).map(|b| b.addr_type))
                .unwrap_or(0),
        };
        self.with_ctl("connect", |ctl| crate::gatt::connect(ctl, addr, addr_type))
    }

    fn disconnect(&mut self, arg: &str) -> Result<()> {
        let addr = parse_addr(arg.trim()).ok_or(Error::new(EINVAL))?;
        self.with_ctl("disconnect", |ctl| {
            let handle = ctl.conn_by_addr(&addr).ok_or("not connected")?.handle;
            // Until the next explicit connect.
            if !ctl.le.auto_skip.contains(&addr) {
                ctl.le.auto_skip.push(addr);
            }
            ctl.le_disconnect(handle)?;
            Ok(format!("{} disconnected", fmt_addr(&addr)))
        })
    }

    fn unpair(&mut self, arg: &str) -> Result<()> {
        let addr = parse_addr(arg.trim()).ok_or(Error::new(EINVAL))?;
        self.with_ctl("unpair", |ctl| {
            if let Some(handle) = ctl.conn_by_addr(&addr).map(|c| c.handle) {
                ctl.le_disconnect(handle)?;
            }
            let mut bonds = smp::load_bonds();
            let before = bonds.len();
            bonds.retain(|b| b.addr != addr);
            let mut br = crate::bredr::load_bonds();
            let br_before = br.len();
            br.retain(|b| b.addr != addr);
            if bonds.len() == before && br.len() == br_before {
                return Err("no bond".into());
            }
            if bonds.len() != before {
                smp::save_bonds(&bonds);
            }
            if br.len() != br_before {
                crate::bredr::save_bonds(&br);
            }
            Ok(format!("forgot {}", fmt_addr(&addr)))
        })
    }

    fn generate(&mut self, kind: Kind) -> Result<Vec<u8>> {
        Ok(match kind {
            Kind::Root | Kind::Connect | Kind::Disconnect | Kind::Unpair | Kind::Audio | Kind::Voice => Vec::new(),
            Kind::Info => self.info_text().into_bytes(),
            Kind::Scan => self.scan()?.into_bytes(),
            Kind::Devices => self.devices.clone().into_bytes(),
            Kind::Power => format!("{}\n", u8::from(self.lock().is_some())).into_bytes(),
            Kind::Discoverable => format!("{}\n", self.lock().as_ref().map_or(0, |c| c.discoverable_secs())).into_bytes(),
            Kind::Connections => self.connections_text().into_bytes(),
            Kind::Bonds => Self::bonds_text().into_bytes(),
            Kind::Pairing => self
                .lock()
                .as_ref()
                .and_then(|c| c.br.passkey.clone())
                .map(|(addr, key)| format!("{addr} {key:06}\n"))
                .unwrap_or_default()
                .into_bytes(),
        })
    }
}

impl SchemeSync for BtScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        if let Some(id) = self.root_id {
            return Ok(id);
        }
        let id = self.handles.insert(Handle {
            kind: Kind::Root,
            data: Vec::new(),
            stat: false,
        });
        self.root_id = Some(id);
        Ok(id)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if self.handles.get(dirfd)?.kind != Kind::Root {
            return Err(Error::new(EACCES));
        }
        let path = path.trim_matches('/');
        let stat = flags & O_STAT == O_STAT;
        let kind = if path.is_empty() {
            Kind::Root
        } else {
            FILES
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, k)| *k)
                .ok_or(Error::new(ENOENT))?
        };
        let is_dir = kind == Kind::Root;
        if !stat {
            if is_dir && flags & O_DIRECTORY != O_DIRECTORY {
                return Err(Error::new(EISDIR));
            }
            if !is_dir && flags & O_DIRECTORY == O_DIRECTORY {
                return Err(Error::new(ENOTDIR));
            }
            // Voice is for any user, like /scheme/audio.
            if flags & O_ACCMODE != O_RDONLY && (!kind.writable() || (ctx.uid != 0 && kind != Kind::Voice)) {
                return Err(Error::new(EACCES));
            }
            let _access = if matches!(kind, Kind::Voice | Kind::Audio) {
                Some(self.access()?)
            } else {
                None
            };
            if kind == Kind::Voice {
                let mut guard = self.lock();
                let ctl = guard.as_mut().ok_or(Error::new(ENODEV))?;
                if let Err(err) = ctl.hfp_open_audio() {
                    warn!("voice: {err}");
                    return Err(Error::new(ENODEV));
                }
                drop(guard);
                self.voice_handles += 1;
                crate::hfp::VOICE_USERS.store(self.voice_handles, std::sync::atomic::Ordering::Relaxed);
            }
            // Audio output switches to Bluetooth only while a stream runs.
            if kind == Kind::Audio && !crate::a2dp::AUDIO_IN.lock().unwrap_or_else(|e| e.into_inner()).active {
                return Err(Error::new(ENODEV));
            }
        }
        // Contents are generated on the first read (a scan takes a while).
        let id = self.handles.insert(Handle {
            kind,
            data: Vec::new(),
            stat,
        });
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let (kind, stat) = {
            let h = self.handles.get(id)?;
            (h.kind, h.stat)
        };
        if stat {
            return Err(Error::new(EBADF));
        }
        if kind == Kind::Root {
            return Err(Error::new(EISDIR));
        }
        if kind == Kind::Voice {
            // The microphone queue is memory-only. Check for wake, but
            // let the system suspend while waiting for more PCM.
            drop(self.access()?);
            return Ok(crate::hfp::pull_voice(buf, std::time::Duration::from_millis(200)).unwrap_or(0));
        }
        if offset == 0 {
            let _access = self.access()?;
            let data = self.generate(kind)?;
            self.handles.get_mut(id)?.data = data;
        }
        let data = &self.handles.get(id)?.data;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(data.len());
        let n = buf.len().min(data.len() - start);
        buf[..n].copy_from_slice(&data[start..start + n]);
        Ok(n)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let h = self.handles.get(id)?;
        let kind = h.kind;
        if h.stat || !kind.writable() {
            return Err(Error::new(EBADF));
        }
        let _access = if kind == Kind::Power {
            None // set_power handles off even when the controller cannot boot
        } else {
            Some(self.access()?)
        };
        if kind == Kind::Voice {
            return if crate::hfp::push_voice(buf) { Ok(buf.len()) } else { Err(Error::new(ENODEV)) };
        }
        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        if kind == Kind::Audio {
            // PCM for the A2DP stream; ENODEV once it has stopped.
            return if crate::a2dp::push_pcm(buf) { Ok(buf.len()) } else { Err(Error::new(ENODEV)) };
        }
        let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?.trim();
        match kind {
            Kind::Power => {
                let on = match text {
                    "1" | "on" => true,
                    "0" | "off" => false,
                    _ => return Err(Error::new(EINVAL)),
                };
                self.set_power(on)?;
            }
            Kind::Discoverable => {
                let secs = match text {
                    "on" => 120,
                    "off" => 0,
                    n => n.parse::<u64>().map_err(|_| Error::new(EINVAL))?,
                };
                let mut guard = self.lock();
                let ctl = guard.as_mut().ok_or(Error::new(ENODEV))?;
                ctl.set_discoverable(secs).map_err(|err| {
                    log::warn!("discoverable: {err}");
                    Error::new(EIO)
                })?;
            }
            Kind::Connect => self.connect(text)?,
            Kind::Disconnect => self.disconnect(text)?,
            Kind::Unpair => self.unpair(text)?,
            _ => return Err(Error::new(EBADF)),
        }
        Ok(buf.len())
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        Ok(self.handles.get(id)?.data.len() as u64)
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let h = self.handles.get(id)?;
        stat.st_mode = match h.kind {
            Kind::Root => MODE_DIR | 0o555,
            Kind::Power | Kind::Discoverable => MODE_FILE | 0o644,
            Kind::Voice => MODE_FILE | 0o666,
            Kind::Connect | Kind::Disconnect | Kind::Unpair | Kind::Audio => MODE_FILE | 0o200,
            _ => MODE_FILE | 0o444,
        };
        stat.st_size = h.data.len() as u64;
        stat.st_nlink = 1;
        Ok(())
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let kind = self.handles.get(id)?.kind;
        FpathWriter::with(buf, "bluetooth", |w| {
            if let Some((name, _)) = FILES.iter().find(|(_, k)| *k == kind) {
                w.push_str(name);
            }
            Ok(())
        })
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        if self.handles.get(id)?.kind != Kind::Root {
            return Err(Error::new(ENOTDIR));
        }
        for (idx, (name, _)) in FILES.iter().enumerate().skip(opaque_offset as usize) {
            buf.entry(DirEntry {
                inode: 0,
                next_opaque_id: idx as u64 + 1,
                name,
                kind: DirentKind::Regular,
            })?;
        }
        Ok(buf)
    }

    fn on_close(&mut self, id: usize) {
        if Some(id) == self.root_id {
            return;
        }
        if let Some(h) = self.handles.remove(id) {
            if h.kind == Kind::Voice && !h.stat {
                self.voice_handles = self.voice_handles.saturating_sub(1);
                crate::hfp::VOICE_USERS.store(self.voice_handles, std::sync::atomic::Ordering::Relaxed);
                if self.voice_handles == 0 {
                    let Ok(_access) = self.access() else { return };
                    if let Some(ctl) = self.lock().as_mut() {
                        ctl.hfp_close_audio();
                    }
                }
            }
        }
    }
}
