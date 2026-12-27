//! USB video class (webcam) driver.
//!
//! Spawned by the USB host controller driver for a VideoControl interface:
//! `uvcd <scheme> <port> <interface>`. It serves `/scheme/camera`:
//!
//! - `info`: the current mode, `WIDTH HEIGHT FORMAT FPS` (FORMAT is `YUYV` or `MJPEG`).
//! - `modes`: one supported mode per line, `WIDTHxHEIGHT@FPS FORMAT`.
//! - `mode`: read the current mode; write a mode (`640x480`, `320x240@15`, `1280x720 YUYV`)
//!   to select it.
//! - `frame`: the camera streams while this is open. Each read returns the next part of a
//!   frame; once a frame has been read to its end, the next read waits for a new frame.
//!   A read with a buffer of at least the frame size returns one whole frame. YUYV frames are
//!   `WIDTH * HEIGHT * 2` bytes.
//!
//! Isochronous packets come from the host controller driver's endpoint data file as records
//! of `[length: u16 LE][flags: u16 LE][packet]`.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use std::{env, process, thread};

use redox_scheme::scheme::{SchemeSync, register_sync_scheme};
use redox_scheme::{CallerCtx, OpenResult, Socket};
use scheme_utils::{Blocking, FpathWriter};
use syscall::data::Stat;
use syscall::error::{EBADF, EINVAL, EIO, EISDIR, ENOENT, Error, Result};
use syscall::flag::{MODE_CHR, MODE_DIR, MODE_FILE};
use syscall::schemev2::NewFdFlags;
use xhcid_interface::{ConfigureEndpointsReq, PortId, XhciClientHandle};

mod uvc;

use uvc::{Assembler, Camera, Mode};

/// Packet record flags (ohcid `hcd::iso_flags`).
const ISO_ERROR: u16 = 1 << 0;
const ISO_GAP: u16 = 1 << 1;

/// How long a frame read waits for the camera.
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

struct State {
    mode: Mode,
    /// Open `frame` handles; the camera streams while there are any.
    clients: usize,
    /// The mode changed while streaming.
    restart: bool,
    frame: Arc<Vec<u8>>,
    /// Counts published frames.
    seq: u64,
    error: Option<String>,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

fn configure(handle: &XhciClientHandle, camera: &Camera, interface: u8, alt: u8) -> std::result::Result<(), String> {
    handle
        .configure_endpoints(&ConfigureEndpointsReq {
            config_desc: camera.config_value,
            interface_desc: Some(interface),
            alternate_setting: Some(alt),
            hub_ports: None,
        })
        .map_err(|err| format!("selecting alternate setting {alt} of interface {interface}: {err}"))
}

/// Streams `mode` until there are no clients or the mode changes.
fn stream(handle: &XhciClientHandle, camera: &Camera, mode: Mode, shared: &Shared) -> std::result::Result<(), String> {
    let neg = uvc::negotiate(handle, camera, &mode).map_err(|err| format!("negotiating {mode}: {err}"))?;
    let alt = camera
        .alts
        .iter()
        .find(|a| a.bandwidth >= neg.max_payload)
        .or(camera.alts.last())
        .copied()
        .ok_or("the streaming interface has no isochronous endpoint")?;
    log::info!(
        "uvcd: streaming {mode}: max frame {} bytes, max payload {} bytes, alternate setting {} ({} bytes per microframe)",
        neg.max_frame_size,
        neg.max_payload,
        alt.alt,
        alt.bandwidth
    );
    configure(handle, camera, camera.streaming_if, alt.alt)?;
    let mut data = handle
        .open_endpoint_data(alt.endpoint)
        .map_err(|err| format!("opening endpoint {}: {err}", alt.endpoint))?;

    let capacity = mode.frame_size().unwrap_or(neg.max_frame_size as usize);
    let mut assembler = Assembler::new(mode.frame_size(), capacity);
    let mut buf = vec![0u8; 256 * 1024];
    let mut result = Ok(());
    loop {
        {
            let state = shared.0.lock().unwrap();
            if state.clients == 0 || state.restart {
                break;
            }
        }
        let n = match data.read(&mut buf) {
            Ok(n) => n,
            Err(err) => {
                result = Err(format!("reading endpoint {}: {err}", alt.endpoint));
                break;
            }
        };
        let mut pos = 0;
        while pos + 4 <= n {
            let len = usize::from(u16::from_le_bytes([buf[pos], buf[pos + 1]]));
            let flags = u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]);
            let packet = &buf[pos + 4..(pos + 4 + len).min(n)];
            pos += 4 + len;
            if flags & (ISO_GAP | ISO_ERROR) != 0 {
                assembler.lost();
            }
            assembler.packet(packet, &mut |frame| {
                let (lock, cond) = &**shared;
                let mut state = lock.lock().unwrap();
                state.frame = Arc::new(frame.to_vec());
                state.seq += 1;
                state.error = None;
                cond.notify_all();
            });
        }
    }
    log::info!(
        "uvcd: stopped streaming: {} frames, {} dropped",
        assembler.frames,
        assembler.dropped
    );
    drop(data);
    configure(handle, camera, camera.streaming_if, 0)?;
    result
}

fn stream_thread(handle: XhciClientHandle, camera: Camera, shared: Shared) {
    loop {
        let mode = {
            let (lock, cond) = &*shared;
            let mut state = lock.lock().unwrap();
            while state.clients == 0 {
                state = cond.wait(state).unwrap();
            }
            state.restart = false;
            state.mode
        };
        if let Err(err) = stream(&handle, &camera, mode, &shared) {
            log::error!("uvcd: {err}");
            let (lock, cond) = &*shared;
            lock.lock().unwrap().error = Some(err);
            cond.notify_all();
            thread::sleep(Duration::from_secs(1));
        }
    }
}

enum Handle {
    Root,
    Text(Vec<u8>),
    Mode,
    Frame {
        seq: u64,
        frame: Option<Arc<Vec<u8>>>,
        offset: usize,
    },
}

struct CameraScheme {
    name: String,
    camera: Camera,
    shared: Shared,
    handles: BTreeMap<usize, Handle>,
    next_id: usize,
}

impl CameraScheme {
    fn info(&self) -> String {
        let mode = self.shared.0.lock().unwrap().mode;
        format!(
            "{} {} {} {}\n",
            mode.width,
            mode.height,
            mode.pixel.name(),
            (mode.fps() * 10.0).round() / 10.0
        )
    }

    fn modes(&self) -> String {
        self.camera.modes().iter().map(|m| format!("{m}\n")).collect()
    }

    fn insert(&mut self, handle: Handle) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.handles.insert(id, handle);
        id
    }

    fn read_frame(&mut self, id: usize, buf: &mut [u8]) -> Result<usize> {
        let shared = self.shared.clone();
        let Some(Handle::Frame { seq, frame, offset }) = self.handles.get_mut(&id) else {
            return Err(Error::new(EBADF));
        };
        if frame.as_ref().is_none_or(|f| *offset >= f.len()) {
            let (lock, cond) = &*shared;
            let state = lock.lock().unwrap();
            let (state, timeout) = cond
                .wait_timeout_while(state, FRAME_TIMEOUT, |s| s.seq <= *seq)
                .unwrap();
            if timeout.timed_out() {
                if let Some(err) = &state.error {
                    log::warn!("uvcd: frame read failed: {err}");
                }
                return Err(Error::new(EIO));
            }
            *seq = state.seq;
            *frame = Some(state.frame.clone());
            *offset = 0;
        }
        let f = frame.as_ref().unwrap();
        let n = buf.len().min(f.len() - *offset);
        buf[..n].copy_from_slice(&f[*offset..*offset + n]);
        *offset += n;
        Ok(n)
    }
}

impl SchemeSync for CameraScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.insert(Handle::Root))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.handles.get(&dirfd), Some(Handle::Root)) {
            return Err(Error::new(EBADF));
        }
        let handle = match path.trim_matches('/') {
            "" => Handle::Text(b"frame\ninfo\nmode\nmodes\n".to_vec()),
            "info" => Handle::Text(self.info().into_bytes()),
            "modes" => Handle::Text(self.modes().into_bytes()),
            "mode" => Handle::Mode,
            "frame" => {
                let (lock, cond) = &*self.shared;
                let mut state = lock.lock().unwrap();
                state.clients += 1;
                cond.notify_all();
                Handle::Frame {
                    // Only frames that start after the open.
                    seq: state.seq,
                    frame: None,
                    offset: 0,
                }
            }
            _ => return Err(Error::new(ENOENT)),
        };
        Ok(OpenResult::ThisScheme {
            number: self.insert(handle),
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
        let text = match self.handles.get(&id).ok_or(Error::new(EBADF))? {
            Handle::Root => return Err(Error::new(EISDIR)),
            Handle::Text(text) => text.clone(),
            Handle::Mode => self.info().into_bytes(),
            Handle::Frame { .. } => return self.read_frame(id, buf),
        };
        let offset = (offset as usize).min(text.len());
        let n = buf.len().min(text.len() - offset);
        buf[..n].copy_from_slice(&text[offset..offset + n]);
        Ok(n)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match self.handles.get(&id).ok_or(Error::new(EBADF))? {
            Handle::Mode => {
                let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
                let mode = self.camera.parse_mode(text).ok_or(Error::new(EINVAL))?;
                let (lock, cond) = &*self.shared;
                let mut state = lock.lock().unwrap();
                if state.mode != mode {
                    log::info!("uvcd: mode {mode}");
                    state.mode = mode;
                    state.restart = true;
                    cond.notify_all();
                }
                Ok(buf.len())
            }
            _ => Err(Error::new(EBADF)),
        }
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;
        stat.st_mode = match handle {
            Handle::Root => MODE_DIR | 0o755,
            Handle::Text(text) => {
                stat.st_size = text.len() as u64;
                MODE_FILE | 0o444
            }
            Handle::Mode => MODE_FILE | 0o666,
            Handle::Frame { .. } => MODE_CHR | 0o444,
        };
        Ok(())
    }

    fn fpath(&mut self, _id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, &self.name, |_| Ok(()))
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Frame { .. }) = self.handles.remove(&id) {
            let (lock, cond) = &*self.shared;
            let mut state = lock.lock().unwrap();
            state.clients = state.clients.saturating_sub(1);
            cond.notify_all();
        }
    }
}

fn fail(msg: String) -> ! {
    log::error!("uvcd: {msg}");
    eprintln!("uvcd: {msg}");
    process::exit(1);
}

fn main() {
    const USAGE: &str = "uvcd <scheme> <port> <interface>";
    let mut args = env::args().skip(1);
    let scheme = args.next().expect(USAGE);
    let port: PortId = args.next().expect(USAGE).parse().expect("invalid port");
    let interface: u8 = args.next().expect(USAGE).parse().expect("invalid interface");

    let log_name = format!("{scheme}_{port}_{interface}_uvc");
    common::setup_logging("usb", "uvc", &log_name, common::output_level(), common::file_level());

    let handle = XhciClientHandle::new(scheme.clone(), port)
        .unwrap_or_else(|err| fail(format!("opening port {port}: {err}")));
    let desc = handle
        .get_standard_descs()
        .unwrap_or_else(|err| fail(format!("reading descriptors: {err}")));
    let camera = Camera::from_descriptors(&desc, interface)
        .unwrap_or_else(|| fail(format!("interface {interface} is not a supported video function")));
    log::info!(
        "uvcd: {} (UVC {:x}.{:02x}), streaming interface {}, {} alternate settings",
        camera.name,
        camera.uvc_version >> 8,
        camera.uvc_version & 0xFF,
        camera.streaming_if,
        camera.alts.len()
    );
    for mode in camera.modes() {
        log::debug!("uvcd: mode {mode}");
    }
    let mode = camera
        .default_mode()
        .unwrap_or_else(|| fail("no supported video format (YUYV or MJPEG)".into()));

    // Selects the configuration, then idles the streaming interface.
    if let Err(err) = configure(&handle, &camera, camera.control_if, 0)
        .and_then(|()| configure(&handle, &camera, camera.streaming_if, 0))
    {
        fail(err);
    }

    let shared: Shared = Arc::new((
        Mutex::new(State {
            mode,
            clients: 0,
            restart: false,
            frame: Arc::new(Vec::new()),
            seq: 0,
            error: None,
        }),
        Condvar::new(),
    ));
    {
        let camera = camera.clone();
        let shared = shared.clone();
        thread::spawn(move || stream_thread(handle, camera, shared));
    }

    let socket = Socket::create().unwrap_or_else(|err| fail(format!("creating scheme socket: {err}")));
    let handler = Blocking::new(Box::new(socket), 16);
    let mut name = String::from("camera");
    let mut scheme = CameraScheme {
        name: name.clone(),
        camera,
        shared,
        handles: BTreeMap::new(),
        next_id: 0,
    };
    let mut n = 0;
    while let Err(err) = register_sync_scheme(handler.socket(), &name, &mut scheme) {
        n += 1;
        if n > 8 {
            fail(format!("registering scheme {name}: {err}"));
        }
        name = format!("camera{n}");
    }
    scheme.name = name.clone();
    log::info!("uvcd: serving /scheme/{name}, default mode {mode}");

    // Like `Blocking::process_requests_blocking`, but an interrupted read of the scheme
    // socket (a cancelled request, a signal) is retried instead of ending the driver.
    let mut handler = handler;
    loop {
        match handler.process_requests_nonblocking(&mut scheme) {
            Ok(_) => {}
            Err(err) => fail(format!("processing scheme requests: {err}")),
        }
    }
}
