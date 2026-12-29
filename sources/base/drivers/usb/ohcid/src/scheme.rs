//! The `usb.<name>` scheme, implementing the same file protocol as xhcid so that the class
//! drivers using `xhcid_interface::XhciClientHandle` work unchanged:
//!
//! ```text
//! /                            attached ports ("port<id>" per line)
//! port<id>/                    "descriptors", "endpoints", "configure" if not configured
//! port<id>/descriptors         JSON DevDesc
//! port<id>/state               port state string
//! port<id>/request             JSON PortReq followed by a data read/write
//! port<id>/configure           JSON ConfigureEndpointsReq (write only)
//! port<id>/attach, detach      write to (re)enumerate / remove the device (used by usbhubd)
//! port<id>/endpoints/          endpoint numbers
//! port<id>/endpoints/<n>/ctl   JSON XhciEndpCtlReq / XhciEndpCtlRes
//! port<id>/endpoints/<n>/data  transfer data
//! ```

use std::collections::BTreeMap;
use std::io::Write;
use std::{cmp, io};

use log::{debug, trace, warn};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use scheme_utils::FpathWriter;
use syscall::schemev2::NewFdFlags;
use syscall::{
    Error, Result, Stat, EACCES, EBADF, EBADMSG, EINVAL, EIO, EISDIR, ENOENT, ENOTDIR, EWOULDBLOCK,
    MODE_CHR, MODE_DIR, MODE_FILE, O_ACCMODE, O_DIRECTORY, O_STAT, O_WRONLY,
};
use xhcid_interface::{
    usb, PortId, PortReq, PortReqDirection, PortReqRecipient, PortReqTy, PortState,
    XhciEndpCtlDirection, XhciEndpCtlReq, XhciEndpCtlRes,
};

use crate::hcd::{CtrlData, HostController};
use crate::ohci::{EndpIfState, Ohci};

#[derive(Debug)]
enum PortReqState {
    Init,
    WaitingForDeviceBytes(usb::Setup),
    WaitingForHostBytes(usb::Setup),
}

#[derive(Debug)]
enum Handle {
    SchemeRoot,
    TopLevel(Vec<u8>),
    Port(PortId, Vec<u8>),
    PortDesc(PortId, Vec<u8>),
    PortState(PortId),
    PortReq(PortId, PortReqState),
    Endpoints(PortId, Vec<u8>),
    EndpointRoot(PortId, u8, Vec<u8>),
    EndpointCtl(PortId, u8),
    EndpointData(PortId, u8),
    Configure(PortId),
    Attach(PortId),
    Detach(PortId),
}

impl Handle {
    fn path(&self) -> String {
        match self {
            Handle::SchemeRoot | Handle::TopLevel(_) => String::new(),
            Handle::Port(p, _) => format!("port{}", p),
            Handle::PortDesc(p, _) => format!("port{}/descriptors", p),
            Handle::PortState(p) => format!("port{}/state", p),
            Handle::PortReq(p, _) => format!("port{}/request", p),
            Handle::Endpoints(p, _) => format!("port{}/endpoints", p),
            Handle::EndpointRoot(p, n, _) => format!("port{}/endpoints/{}", p, n),
            Handle::EndpointCtl(p, n) => format!("port{}/endpoints/{}/ctl", p, n),
            Handle::EndpointData(p, n) => format!("port{}/endpoints/{}/data", p, n),
            Handle::Configure(p) => format!("port{}/configure", p),
            Handle::Attach(p) => format!("port{}/attach", p),
            Handle::Detach(p) => format!("port{}/detach", p),
        }
    }

    fn contents(&self) -> Option<&[u8]> {
        match self {
            Handle::TopLevel(b)
            | Handle::Port(_, b)
            | Handle::PortDesc(_, b)
            | Handle::Endpoints(_, b)
            | Handle::EndpointRoot(_, _, b) => Some(b),
            _ => None,
        }
    }

    fn mode(&self) -> u16 {
        match self {
            Handle::SchemeRoot
            | Handle::TopLevel(_)
            | Handle::Port(..)
            | Handle::Endpoints(..)
            | Handle::EndpointRoot(..) => MODE_DIR,
            Handle::PortDesc(..) => MODE_FILE,
            Handle::Configure(_) | Handle::Attach(_) | Handle::Detach(_) => MODE_CHR | 0o200,
            _ => MODE_CHR,
        }
    }
}

/// Parsed scheme path.
enum Path {
    TopLevel,
    Port(PortId),
    PortSub(PortId, String),
    EndpointRoot(PortId, u8),
    EndpointSub(PortId, u8, String),
}

fn parse_path(path: &str) -> Result<Path> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return Ok(Path::TopLevel);
    }
    let mut parts = path.split('/');
    let port = parts
        .next()
        .and_then(|p| p.strip_prefix("port"))
        .and_then(|p| p.parse::<PortId>().ok())
        .ok_or(Error::new(ENOENT))?;
    let parts: Vec<&str> = parts.collect();
    match parts.as_slice() {
        [] => Ok(Path::Port(port)),
        ["endpoints", n] => Ok(Path::EndpointRoot(
            port,
            n.parse().map_err(|_| Error::new(ENOENT))?,
        )),
        ["endpoints", n, sub] => Ok(Path::EndpointSub(
            port,
            n.parse().map_err(|_| Error::new(ENOENT))?,
            sub.to_string(),
        )),
        [sub] => Ok(Path::PortSub(port, sub.to_string())),
        _ => Err(Error::new(ENOENT)),
    }
}

pub struct OhciScheme<H: HostController> {
    pub ohci: Ohci<H>,
    handles: BTreeMap<usize, Handle>,
    next_handle: usize,
    offline: bool,
}

impl<H: HostController> OhciScheme<H> {
    pub fn new(ohci: Ohci<H>) -> Self {
        Self {
            ohci,
            handles: BTreeMap::new(),
            next_handle: 1,
            offline: false,
        }
    }

    /// A port number can identify an entirely different device on wake.
    /// Retire all old descriptions, including deferred transfers. Keep
    /// the scheme root and never recycle the discarded handle numbers.
    pub fn restore(
        &mut self,
        power_on: impl FnOnce() -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        self.offline = true;
        self.handles.retain(|_, h| matches!(h, Handle::SchemeRoot));
        power_on()?;
        self.ohci
            .restart_after_resume()
            .map_err(|err| err.to_string())?;
        self.offline = false;
        Ok(())
    }

    fn open_path(&mut self, path: Path, flags: usize) -> Result<Handle> {
        let is_dir_open = flags & O_DIRECTORY != 0 || flags & O_STAT != 0;
        let reject_dir = flags & O_DIRECTORY != 0 && flags & O_STAT == 0;
        let write_only = flags & O_ACCMODE == O_WRONLY || flags & O_STAT != 0;
        Ok(match path {
            Path::TopLevel => {
                if !is_dir_open {
                    return Err(Error::new(EISDIR));
                }
                let mut contents = Vec::new();
                for port in self.ohci.devices.keys() {
                    writeln!(contents, "port{}", port).unwrap();
                }
                Handle::TopLevel(contents)
            }
            Path::Port(port) => {
                if !is_dir_open {
                    return Err(Error::new(EISDIR));
                }
                // Unlike xhcid, unattached ports (e.g. hub children before "attach") can be
                // opened, which usbhubd relies on.
                if !self.ohci.port_exists(&port) {
                    return Err(Error::new(ENOENT));
                }
                let mut contents = Vec::new();
                write!(contents, "descriptors\nendpoints\nstate\nrequest\nattach\ndetach\n").unwrap();
                if self
                    .ohci
                    .devices
                    .get(&port)
                    .is_some_and(|d| d.config.is_none())
                {
                    writeln!(contents, "configure").unwrap();
                }
                Handle::Port(port, contents)
            }
            Path::PortSub(port, sub) => {
                if reject_dir && sub != "endpoints" {
                    return Err(Error::new(ENOTDIR));
                }
                match sub.as_str() {
                    "descriptors" => {
                        let dev = self.ohci.devices.get(&port).ok_or(Error::new(ENOENT))?;
                        let json = serde_json::to_vec(&dev.dev_desc).or(Err(Error::new(EINVAL)))?;
                        Handle::PortDesc(port, json)
                    }
                    "state" => Handle::PortState(port),
                    "request" => Handle::PortReq(port, PortReqState::Init),
                    "endpoints" => self.open_endpoints_dir(port, flags)?,
                    "configure" | "attach" | "detach" => {
                        if !write_only {
                            return Err(Error::new(EACCES));
                        }
                        match sub.as_str() {
                            "configure" => Handle::Configure(port),
                            "attach" => Handle::Attach(port),
                            _ => Handle::Detach(port),
                        }
                    }
                    _ => return Err(Error::new(ENOENT)),
                }
            }
            Path::EndpointRoot(port, num) => {
                if !is_dir_open {
                    return Err(Error::new(EISDIR));
                }
                let dev = self.ohci.devices.get(&port).ok_or(Error::new(ENOENT))?;
                if !dev.endpoints.contains_key(&num) {
                    return Err(Error::new(ENOENT));
                }
                Handle::EndpointRoot(port, num, b"ctl\ndata\n".to_vec())
            }
            Path::EndpointSub(port, num, sub) => {
                if reject_dir {
                    return Err(Error::new(EISDIR));
                }
                let dev = self.ohci.devices.get(&port).ok_or(Error::new(ENOENT))?;
                if !dev.endpoints.contains_key(&num) {
                    return Err(Error::new(ENOENT));
                }
                match sub.as_str() {
                    "ctl" => Handle::EndpointCtl(port, num),
                    "data" => Handle::EndpointData(port, num),
                    _ => return Err(Error::new(ENOENT)),
                }
            }
        })
    }

    fn open_endpoints_dir(&self, port: PortId, flags: usize) -> Result<Handle> {
        if flags & O_DIRECTORY == 0 && flags & O_STAT == 0 {
            return Err(Error::new(EISDIR));
        }
        let dev = self.ohci.devices.get(&port).ok_or(Error::new(ENOENT))?;
        let mut contents = Vec::new();
        for num in dev.endpoints.keys() {
            writeln!(contents, "{}", num).unwrap();
        }
        Ok(Handle::Endpoints(port, contents))
    }

    fn port_state(&self, port: PortId) -> Result<PortState> {
        let dev = self.ohci.devices.get(&port).ok_or(Error::new(EBADF))?;
        Ok(if dev.config.is_some() {
            PortState::Configured
        } else {
            PortState::Addressed
        })
    }

    fn port_req_setup(req: &PortReq) -> usb::Setup {
        let direction = match req.direction {
            PortReqDirection::HostToDevice => 0,
            PortReqDirection::DeviceToHost => 1,
        };
        let ty = match req.req_type {
            PortReqTy::Standard => 0,
            PortReqTy::Class => 1,
            PortReqTy::Vendor => 2,
        };
        let recipient = match req.req_recipient {
            PortReqRecipient::Device => 0,
            PortReqRecipient::Interface => 1,
            PortReqRecipient::Endpoint => 2,
            PortReqRecipient::Other => 3,
            PortReqRecipient::VendorSpecific => 31,
        };
        usb::Setup {
            kind: (direction << 7) | (ty << 5) | recipient,
            request: req.request,
            value: req.value,
            index: req.index,
            length: if req.transfers_data { req.length } else { 0 },
        }
    }

    fn on_write_endp_ctl(&mut self, port: PortId, num: u8, buf: &[u8]) -> Result<usize> {
        let req = serde_json::from_slice::<XhciEndpCtlReq>(buf).or(Err(Error::new(EBADMSG)))?;
        let state = self
            .ohci
            .devices
            .get(&port)
            .ok_or(Error::new(EBADF))?
            .endpoints
            .get(&num)
            .ok_or(Error::new(EBADF))?
            .if_state;
        if !matches!(state, EndpIfState::Init) {
            debug!(
                "port {} endpoint {}: ctl request {:?} in state {:?}",
                port, num, req, state
            );
            return Err(Error::new(EBADF));
        }
        let new_state = match req {
            XhciEndpCtlReq::Status => EndpIfState::WaitingForStatus,
            XhciEndpCtlReq::Reset { no_clear_feature } => {
                self.ohci.reset_endpoint(port, num, !no_clear_feature)?;
                EndpIfState::Init
            }
            XhciEndpCtlReq::Transfer { direction, count } => {
                if direction == XhciEndpCtlDirection::NoData {
                    let status = self.ohci.endpoint_zero_length(port, num)?;
                    EndpIfState::WaitingForTransferResult(status)
                } else {
                    EndpIfState::WaitingForDataPipe {
                        direction,
                        bytes_to_transfer: count,
                        bytes_transferred: 0,
                    }
                }
            }
            _ => return Err(Error::new(EBADF)),
        };
        self.set_if_state(port, num, new_state)?;
        Ok(buf.len())
    }

    fn set_if_state(&mut self, port: PortId, num: u8, state: EndpIfState) -> Result<()> {
        self.ohci
            .devices
            .get_mut(&port)
            .ok_or(Error::new(EBADF))?
            .endpoints
            .get_mut(&num)
            .ok_or(Error::new(EBADF))?
            .if_state = state;
        Ok(())
    }

    fn on_read_endp_ctl(&mut self, port: PortId, num: u8, buf: &mut [u8]) -> Result<usize> {
        let state = self
            .ohci
            .devices
            .get(&port)
            .ok_or(Error::new(EBADF))?
            .endpoints
            .get(&num)
            .ok_or(Error::new(EBADF))?
            .if_state;
        let res = match state {
            EndpIfState::Init => XhciEndpCtlRes::Idle,
            EndpIfState::WaitingForStatus => {
                self.set_if_state(port, num, EndpIfState::Init)?;
                XhciEndpCtlRes::Status(self.ohci.endpoint_status(port, num)?)
            }
            EndpIfState::WaitingForDataPipe { .. } => XhciEndpCtlRes::Pending,
            EndpIfState::WaitingForTransferResult(status) => {
                self.set_if_state(port, num, EndpIfState::Init)?;
                XhciEndpCtlRes::TransferResult(status)
            }
        };
        let mut cursor = io::Cursor::new(buf);
        serde_json::to_writer(&mut cursor, &res).or(Err(Error::new(EINVAL)))?;
        Ok(cursor.position() as usize)
    }

    fn on_write_port_req(&mut self, fd: usize, port: PortId, buf: &[u8]) -> Result<usize> {
        let state = match self.handles.get_mut(&fd) {
            Some(Handle::PortReq(_, st)) => std::mem::replace(st, PortReqState::Init),
            _ => return Err(Error::new(EBADF)),
        };
        let (written, new_state) = match state {
            PortReqState::Init => {
                let req = serde_json::from_slice::<PortReq>(buf).or(Err(Error::new(EBADMSG)))?;
                let setup = Self::port_req_setup(&req);
                trace!("port {}: request {:?}", port, req);
                if !req.transfers_data {
                    self.ohci.device_request(port, setup, CtrlData::None)?;
                    (buf.len(), PortReqState::Init)
                } else if req.direction == PortReqDirection::DeviceToHost {
                    (buf.len(), PortReqState::WaitingForDeviceBytes(setup))
                } else {
                    (buf.len(), PortReqState::WaitingForHostBytes(setup))
                }
            }
            PortReqState::WaitingForHostBytes(setup) => {
                let length = setup.length;
                if buf.len() != usize::from(length) {
                    return Err(Error::new(EINVAL));
                }
                self.ohci.device_request(port, setup, CtrlData::Out(buf))?;
                (buf.len(), PortReqState::Init)
            }
            PortReqState::WaitingForDeviceBytes(_) => return Err(Error::new(EBADF)),
        };
        if let Some(Handle::PortReq(_, st)) = self.handles.get_mut(&fd) {
            *st = new_state;
        }
        Ok(written)
    }

    fn on_read_port_req(&mut self, fd: usize, port: PortId, buf: &mut [u8]) -> Result<usize> {
        let setup = match self.handles.get_mut(&fd) {
            Some(Handle::PortReq(_, st)) => match std::mem::replace(st, PortReqState::Init) {
                PortReqState::WaitingForDeviceBytes(setup) => setup,
                other => {
                    *st = other;
                    return Err(Error::new(EBADF));
                }
            },
            _ => return Err(Error::new(EBADF)),
        };
        let length = setup.length;
        if buf.len() != usize::from(length) {
            return Err(Error::new(EINVAL));
        }
        let n = self.ohci.device_request(port, setup, CtrlData::In(buf))?;
        // Like xhcid, a short data stage still returns the full (zero padded) buffer.
        buf[n..].fill(0);
        Ok(buf.len())
    }
}

impl<H: HostController> SchemeSync for OhciScheme<H> {
    fn scheme_root(&mut self) -> Result<usize> {
        let fd = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(fd, Handle::SchemeRoot);
        Ok(fd)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if self.offline {
            return Err(Error::new(syscall::ENODEV));
        }
        let full_path = match self.handles.get(&dirfd).ok_or(Error::new(EBADF))? {
            Handle::SchemeRoot | Handle::TopLevel(_) => path.trim_start_matches('/').to_string(),
            Handle::Port(port, _) => {
                let path = path.trim_start_matches('/');
                if path.is_empty() {
                    format!("port{}", port)
                } else {
                    format!("port{}/{}", port, path)
                }
            }
            _ => return Err(Error::new(EACCES)),
        };
        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        let flags = flags | fcntl_flags as usize;
        let handle = self.open_path(parse_path(&full_path)?, flags)?;
        let fd = self.next_handle;
        self.next_handle += 1;
        trace!("open {} -> fd {} {:?}", full_path, fd, handle);
        self.handles.insert(fd, handle);
        Ok(OpenResult::ThisScheme {
            number: fd,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;
        stat.st_mode = handle.mode();
        if let Some(contents) = handle.contents() {
            stat.st_size = contents.len() as u64;
        }
        Ok(())
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        // Directory handles hold their listing as newline-separated names
        // (what read() returns); ls and readdir() need getdents.
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;
        let listing = match handle {
            Handle::TopLevel(b)
            | Handle::Port(_, b)
            | Handle::Endpoints(_, b)
            | Handle::EndpointRoot(_, _, b) => b,
            _ => return Err(Error::new(ENOTDIR)),
        };
        let names = std::str::from_utf8(listing).map_err(|_| Error::new(EIO))?;
        for (i, name) in names
            .lines()
            .filter(|name| !name.is_empty())
            .enumerate()
            .skip(opaque_offset as usize)
        {
            buf.entry(DirEntry {
                inode: 0,
                name,
                kind: DirentKind::Unspecified,
                next_opaque_id: i as u64 + 1,
            })?;
        }
        Ok(buf)
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let path = self.handles.get(&id).ok_or(Error::new(EBADF))?.path();
        FpathWriter::with(buf, &self.ohci.scheme_name, |w| {
            w.push_str(&path);
            Ok(())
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
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;
        if let Some(contents) = handle.contents() {
            let offset = cmp::min(offset as usize, contents.len());
            let n = cmp::min(buf.len(), contents.len() - offset);
            buf[..n].copy_from_slice(&contents[offset..offset + n]);
            return Ok(n);
        }
        match *handle {
            Handle::PortState(port) => {
                let state = self.port_state(port)?;
                let s = state.as_str().as_bytes();
                let offset = cmp::min(offset as usize, s.len());
                let n = cmp::min(buf.len(), s.len() - offset);
                buf[..n].copy_from_slice(&s[offset..offset + n]);
                Ok(n)
            }
            Handle::PortReq(port, _) => self.on_read_port_req(id, port, buf),
            Handle::EndpointCtl(port, num) => self.on_read_endp_ctl(port, num, buf),
            Handle::EndpointData(port, num) => {
                let result = self.ohci.endpoint_data(port, num, Some(buf), None);
                if let Err(err) = &result {
                    if err.errno != EWOULDBLOCK {
                        warn!("port {} endpoint {}: data read failed: {}", port, num, err);
                    }
                }
                result
            }
            _ => Err(Error::new(EBADF)),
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
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;
        match *handle {
            Handle::Configure(port) => {
                self.ohci.configure_endpoints(port, buf)?;
                Ok(buf.len())
            }
            Handle::Attach(port) => {
                self.ohci.attach(port)?;
                Ok(buf.len())
            }
            Handle::Detach(port) => {
                self.ohci.detach(port);
                Ok(buf.len())
            }
            Handle::PortReq(port, _) => self.on_write_port_req(id, port, buf),
            Handle::EndpointCtl(port, num) => self.on_write_endp_ctl(port, num, buf),
            Handle::EndpointData(port, num) => {
                let result = self.ohci.endpoint_data(port, num, None, Some(buf));
                if let Err(err) = &result {
                    if err.errno != EWOULDBLOCK {
                        warn!("port {} endpoint {}: data write failed: {}", port, num, err);
                    }
                }
                result
            }
            _ => Err(Error::new(EBADF)),
        }
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::EndpointData(port, num)) = self.handles.remove(&id) {
            self.ohci.endpoint_closed(port, num);
        }
    }
}
