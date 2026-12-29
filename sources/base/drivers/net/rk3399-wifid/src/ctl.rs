//! `wifi` scheme: link status, scan results and network selection for
//! desktop tools such as the taskbar applet.
//!
//! - `/scheme/wifi/status`: `key=value` lines: `state` (down, joining, up),
//!   `ssid`, `bssid` and `rssi` (dBm; when up) and `scanning` (0 or 1).
//! - `/scheme/wifi/scan`: one line per network seen by the last scan,
//!   `bssid<TAB>channel<TAB>rssi<TAB>security<TAB>ssid`, strongest first.
//!   Writing anything starts a new scan.
//! - `/scheme/wifi/connect`: write `ssid\npassphrase\n` (just `ssid\n` for an
//!   open network) to join that network and remember it. The request takes
//!   effect once both lines have arrived, or when the file is closed, so it
//!   may come in several writes.
//! - `/scheme/wifi/disconnect`: write anything to leave the network and
//!   forget it.
//!
//! The network is remembered in /etc/net/wifi.conf, which the daemon opens
//! before giving up its namespace. Any local user may scan and choose the
//! network, as on other desktops.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use log::{info, warn};
use redox_scheme::scheme::{SchemeState, SchemeSync};
use redox_scheme::{CallerCtx, OpenResult, RequestKind, SignalBehavior, Socket};
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::schemev2::NewFdFlags;
use syscall::{
    Error, Result, Stat, EACCES, EAGAIN, EBADF, EINVAL, EISDIR, ENOENT, ENOTDIR, MODE_DIR,
    MODE_FILE,
};

const FILES: [&str; 4] = ["status", "scan", "connect", "disconnect"];

use crate::wl::{mac_str, Link, Network, Wl};

enum Handle {
    Root,
    /// Status as of opening, so a reader sees one consistent text.
    Status(Vec<u8>),
    /// Scan results as of opening; writing starts a new scan.
    Scan(Vec<u8>),
    /// The request so far; None once one was rejected, so retried
    /// leftovers of a bad request (stdio does that) are not taken as a new
    /// one.
    Connect(Option<Vec<u8>>),
    Disconnect,
}

/// Longest connect request: 32-byte SSID, 64-byte key and line ends.
const CONNECT_MAX: usize = 128;

pub struct Ctl {
    socket: Socket,
    state: SchemeState,
    data: Data,
}

struct Data {
    handles: HashMap<usize, Handle>,
    next_id: usize,
    config: Option<File>,
}

struct View<'a> {
    ctl: &'a mut Data,
    wl: &'a mut Wl,
}

impl Ctl {
    /// Register the scheme. Call before entering the null namespace.
    pub fn new(config: Option<File>) -> io::Result<Self> {
        let socket = Socket::nonblock()?;
        let mut data = Data {
            handles: HashMap::new(),
            next_id: 0,
            config,
        };
        let root = data.insert(Handle::Root);
        redox_scheme::scheme::register_scheme_inner(&socket, "wifi", root)?;
        Ok(Self {
            socket,
            state: SchemeState::new(),
            data,
        })
    }

    pub fn event_fd(&self) -> usize {
        self.socket.inner().raw()
    }

    /// Answer all pending requests.
    pub fn tick(&mut self, mut wl: Option<&mut Wl>) -> io::Result<()> {
        if wl.is_none() {
            self.data.discard_partial_requests();
        }
        loop {
            let request = match self.socket.next_request(SignalBehavior::Restart) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(err) if err.errno == EAGAIN => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            match request.kind() {
                RequestKind::Call(call) => {
                    let Some(wl) = wl.as_deref_mut() else {
                        self.socket.write_response(
                            redox_scheme::Response::err(syscall::ENETDOWN, call),
                            SignalBehavior::Restart,
                        )?;
                        continue;
                    };
                    let mut view = View {
                        ctl: &mut self.data,
                        wl,
                    };
                    let response = call.handle_sync(&mut view, &mut self.state);
                    self.socket
                        .write_response(response, SignalBehavior::Restart)?;
                }
                RequestKind::OnClose { id } => {
                    if let (Some(wl), Some(Handle::Connect(Some(buf)))) =
                        (wl.as_deref_mut(), self.data.handles.remove(&id))
                    {
                        if !buf.is_empty() {
                            match parse_connect(&buf) {
                                Ok(network) => self.data.connect(wl, network),
                                Err(_) => warn!("ignoring an invalid connect request"),
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Data {
    // The close of a split write must never apply the prefix of a failed
    // connect request as a different network.
    fn discard_partial_requests(&mut self) {
        for handle in self.handles.values_mut() {
            if let Handle::Connect(slot) = handle {
                *slot = None;
            }
        }
    }

    fn insert(&mut self, handle: Handle) -> usize {
        self.next_id += 1;
        self.handles.insert(self.next_id, handle);
        self.next_id
    }

    fn connect(&mut self, wl: &mut Wl, network: Network) {
        info!(
            "connecting to \"{}\" as requested",
            String::from_utf8_lossy(&network.ssid)
        );
        self.remember(Some(&network));
        wl.configure(Some(network));
    }

    /// Rewrite the config with `network` (None: no network), keeping other
    /// settings such as power_save.
    fn remember(&mut self, network: Option<&Network>) {
        let Some(file) = self.config.as_mut() else {
            warn!("cannot remember the network: config not open");
            return;
        };
        let mut old = String::new();
        if file.seek(SeekFrom::Start(0)).is_ok() {
            let _ = file.read_to_string(&mut old);
        }
        let mut text: String = old
            .lines()
            .filter(|l| {
                let l = l.trim_start();
                !l.starts_with("ssid=") && !l.starts_with("psk=")
            })
            .map(|l| format!("{l}\n"))
            .collect();
        if let Some(n) = network {
            text += &format!("ssid={}\n", String::from_utf8_lossy(&n.ssid));
            if let Some(p) = &n.passphrase {
                text += &format!("psk={}\n", String::from_utf8_lossy(p));
            }
        }
        // It holds the passphrase: root only.
        if let Err(err) = file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        {
            warn!("cannot restrict the config's permissions: {err}");
        }
        let res = file
            .seek(SeekFrom::Start(0))
            .and_then(|_| file.set_len(0))
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.sync_all());
        if let Err(err) = res {
            warn!("cannot write the config: {err}");
        }
    }
}

fn status_text(wl: &mut Wl) -> String {
    let (state, bssid) = match &wl.link {
        Link::Down => ("down", None),
        Link::Joining { .. } => ("joining", None),
        Link::Up(b) => ("up", Some(mac_str(b))),
    };
    let mut s = format!("state={state}\n");
    if let Some(n) = &wl.network {
        s += &format!("ssid={}\n", String::from_utf8_lossy(&n.ssid));
    }
    if let Some(b) = bssid {
        s += &format!("bssid={b}\n");
    }
    if let Some(rssi) = wl.rssi() {
        s += &format!("rssi={rssi}\n");
    }
    s += &format!("scanning={}\n", u8::from(wl.scanning()));
    s
}

fn scan_text(wl: &Wl) -> String {
    wl.last_scan
        .iter()
        .filter(|b| !b.ssid.is_empty())
        .map(|b| {
            // Tabs and newlines would break the format; hidden in practice.
            let ssid: String = String::from_utf8_lossy(&b.ssid)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            format!(
                "{}\t{}\t{}\t{}\t{}\n",
                mac_str(&b.bssid),
                b.channel,
                b.rssi,
                b.security(),
                ssid
            )
        })
        .collect()
}

/// `ssid\npassphrase\n`: the passphrase is 8-63 characters or 64 hex digits.
fn parse_connect(buf: &[u8]) -> Result<Network> {
    let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
    let mut lines = text.split('\n');
    let ssid = lines.next().unwrap_or("").trim_end_matches('\r');
    let pass = lines.next().unwrap_or("").trim_end_matches('\r');
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(Error::new(EINVAL));
    }
    let passphrase = if pass.is_empty() {
        None
    } else if (8..=63).contains(&pass.len())
        || (pass.len() == 64 && pass.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        Some(pass.as_bytes().to_vec())
    } else {
        return Err(Error::new(EINVAL));
    };
    Ok(Network {
        ssid: ssid.as_bytes().to_vec(),
        passphrase,
    })
}

impl SchemeSync for View<'_> {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.ctl.insert(Handle::Root))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.ctl.handles.get(&dirfd), Some(Handle::Root)) {
            return Err(Error::new(EACCES));
        }
        let handle = match path.trim_matches('/') {
            "" => Handle::Root,
            "status" => Handle::Status(status_text(self.wl).into_bytes()),
            "scan" => Handle::Scan(scan_text(self.wl).into_bytes()),
            "connect" => Handle::Connect(Some(Vec::new())),
            "disconnect" => Handle::Disconnect,
            _ => return Err(Error::new(ENOENT)),
        };
        Ok(OpenResult::ThisScheme {
            number: self.ctl.insert(handle),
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
        match self.ctl.handles.get(&id) {
            Some(Handle::Status(data) | Handle::Scan(data)) => {
                let start = (offset as usize).min(data.len());
                let n = buf.len().min(data.len() - start);
                buf[..n].copy_from_slice(&data[start..start + n]);
                Ok(n)
            }
            Some(Handle::Root) => Err(Error::new(EISDIR)),
            Some(_) => Ok(0),
            None => Err(Error::new(EBADF)),
        }
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match self.ctl.handles.get(&id) {
            None => Err(Error::new(EBADF)),
            Some(Handle::Scan(_)) => {
                if let Err(err) = self.wl.start_scan() {
                    warn!("scan: {err:?}");
                }
                Ok(buf.len())
            }
            Some(Handle::Connect(_)) => {
                let Some(Handle::Connect(slot)) = self.ctl.handles.get_mut(&id) else {
                    unreachable!()
                };
                let Some(pending) = slot else {
                    return Err(Error::new(EINVAL));
                };
                if pending.len() + buf.len() > CONNECT_MAX {
                    *slot = None;
                    return Err(Error::new(EINVAL));
                }
                pending.extend_from_slice(buf);
                if pending.iter().filter(|&&b| b == b'\n').count() >= 2 {
                    let request = std::mem::take(pending);
                    match parse_connect(&request) {
                        Ok(network) => self.ctl.connect(self.wl, network),
                        Err(err) => {
                            *slot = None;
                            return Err(err);
                        }
                    }
                }
                Ok(buf.len())
            }
            Some(Handle::Disconnect) => {
                info!("disconnect requested");
                self.ctl.remember(None);
                self.wl.configure(None);
                Ok(buf.len())
            }
            Some(_) => Err(Error::new(EBADF)),
        }
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        if !matches!(self.ctl.handles.get(&id), Some(Handle::Root)) {
            return Err(Error::new(ENOTDIR));
        }
        for (i, name) in FILES.iter().enumerate().skip(opaque_offset as usize) {
            buf.entry(DirEntry {
                inode: i as u64 + 1,
                next_opaque_id: i as u64 + 1,
                name,
                kind: DirentKind::Regular,
            })?;
        }
        Ok(buf)
    }

    fn fpath(&mut self, _id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let path = b"/scheme/wifi";
        let n = buf.len().min(path.len());
        buf[..n].copy_from_slice(&path[..n]);
        Ok(n)
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        match self.ctl.handles.get(&id) {
            Some(Handle::Root) => stat.st_mode = MODE_DIR | 0o755,
            Some(Handle::Status(data) | Handle::Scan(data)) => {
                stat.st_mode = MODE_FILE | 0o644;
                stat.st_size = data.len() as u64;
            }
            Some(_) => stat.st_mode = MODE_FILE | 0o222,
            None => return Err(Error::new(EBADF)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_during_a_split_connect_prevents_a_partial_join_on_close() {
        let mut data = Data {
            handles: HashMap::new(),
            next_id: 0,
            config: None,
        };
        let root = data.insert(Handle::Root);
        let writing = data.insert(Handle::Connect(Some(b"part\n".to_vec())));
        data.discard_partial_requests();
        assert!(matches!(data.handles[&root], Handle::Root));
        assert!(matches!(
            data.handles.remove(&writing),
            Some(Handle::Connect(None))
        ));
    }
}
