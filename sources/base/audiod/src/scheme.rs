use std::collections::VecDeque;
use std::str;
use std::sync::{Arc, Condvar, Mutex};

use audiod::{AudioChunk, HANDLE_BUFFER_SIZE, HW_BUFFER_SIZE};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::error::{Error, Result, EACCES, EAGAIN, EBADF, EINVAL, ENODEV, ENOENT, EWOULDBLOCK};
use syscall::schemev2::NewFdFlags;

enum Handle {
    Audio { buffer: VecDeque<(i16, i16)> },
    // TODO: move volume to audiohw:?
    // TODO: Use SYS_CALL to handle this better?
    Volume,
    /// Microphone input: the driver's `capture` file, opened non-blocking.
    /// Reads give 16-bit stereo at 44.1 kHz from the moment of opening.
    Record(libredox::Fd),
    SchemeRoot,
}

pub struct AudioSchemeInner {
    handles: HandleMap<Handle>,
    volume: i32,
}

impl AudioSchemeInner {
    pub fn new() -> Self {
        Self {
            handles: HandleMap::new(),
            volume: 50,
        }
    }

    /// Whether a record handle is open. Its reads are retried when the
    /// mixing thread wakes this one, so that thread must keep running.
    pub fn recording(&self) -> bool {
        self.handles
            .iter()
            .any(|(_, handle)| matches!(handle, Handle::Record(_)))
    }

    /// Mix the next hardware block from every handle's queue, or `None`
    /// when no handle has samples: then nothing needs to reach the
    /// hardware, which plays silence once its ring runs empty.
    pub fn buffer(&mut self) -> Option<AudioChunk> {
        let mut mix_buffer = [(0i16, 0i16); HW_BUFFER_SIZE];
        let mut mixed = false;

        // Multiply each sample by the cube of volume divided by 100
        // This mimics natural perception of loudness
        let volume_factor = ((self.volume as f32) / 100.0).powi(3);
        for (_id, handle) in self.handles.iter_mut() {
            if let Handle::Audio { ref mut buffer } = handle {
                let mut i = 0;
                while i < mix_buffer.len() {
                    if let Some(sample) = buffer.pop_front() {
                        let left = (f32::from(sample.0) * volume_factor) as i16;
                        let right = (f32::from(sample.1) * volume_factor) as i16;
                        mix_buffer[i].0 = mix_buffer[i].0.saturating_add(left);
                        mix_buffer[i].1 = mix_buffer[i].1.saturating_add(right);
                    } else {
                        break;
                    }
                    i += 1;
                }
                mixed |= i > 0;
            }
        }

        mixed.then_some(mix_buffer)
    }
}

pub struct AudioScheme {
    pub inner: Arc<Mutex<AudioSchemeInner>>,
    /// Signalled (with `inner` locked) when a handle queues samples, to
    /// wake the mixing thread waiting for something to play.
    pub queued: Arc<Condvar>,
    /// The hardware driver's scheme root, for opening its `capture` file
    /// (audiod cannot open paths once it has entered its namespace).
    hw_dir: Option<libredox::Fd>,
}

impl AudioScheme {
    pub fn new(hw_dir: Option<libredox::Fd>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AudioSchemeInner::new())),
            queued: Arc::new(Condvar::new()),
            hw_dir,
        }
    }
}

impl SchemeSync for AudioScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        let mut inner = self.inner.lock().unwrap();
        Ok(inner.handles.insert(Handle::SchemeRoot))
    }
    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        let mut inner = self.inner.lock().unwrap();

        if !matches!(inner.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }

        let (handle, flags) = match path.trim_matches('/') {
            "" => (
                Handle::Audio {
                    buffer: VecDeque::new(),
                },
                NewFdFlags::empty(),
            ),
            "volume" => (Handle::Volume, NewFdFlags::POSITIONED),
            "record" => {
                let hw_dir = self.hw_dir.as_ref().ok_or(Error::new(ENODEV))?;
                let fd = hw_dir
                    .openat(
                        "capture",
                        libredox::flag::O_RDONLY | libredox::flag::O_NONBLOCK | libredox::flag::O_CLOEXEC,
                        0,
                    )
                    .map_err(|err| Error::new(err.errno()))?;
                // Keep the mixing thread running to retry its reads.
                self.queued.notify_one();
                (Handle::Record(fd), NewFdFlags::empty())
            }
            _ => return Err(Error::new(ENOENT)),
        };

        let id = inner.handles.insert(handle);

        Ok(OpenResult::ThisScheme { number: id, flags })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        off: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let mut inner = self.inner.lock().unwrap();

        //TODO: check flags for readable
        match inner.handles.get_mut(id)? {
            Handle::Audio { buffer: _ } => Err(Error::new(EBADF)),
            Handle::Record(fd) => match fd.read(buf) {
                Ok(n) => Ok(n),
                Err(err) if err.errno() == EAGAIN || err.errno() == EWOULDBLOCK => {
                    Err(Error::new(EWOULDBLOCK))
                }
                Err(err) => Err(Error::new(err.errno())),
            },
            Handle::Volume => {
                let Ok(off) = usize::try_from(off) else {
                    return Ok(0);
                };
                //TODO: should we allocate every time?
                let bytes = format!("{}", inner.volume).into_bytes();
                let src = bytes.get(off..).unwrap_or(&[]);
                let len = src.len().min(buf.len());
                buf[..len].copy_from_slice(&src[..len]);

                Ok(len)
            }
            Handle::SchemeRoot => Err(Error::new(EBADF)),
        }
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let mut inner = self.inner.lock().unwrap();

        //TODO: check flags for writable
        match inner.handles.get_mut(id)? {
            Handle::Audio { ref mut buffer } => {
                if buffer.len() >= HANDLE_BUFFER_SIZE {
                    Err(Error::new(EWOULDBLOCK))
                } else {
                    let mut i = 0;
                    while i + 4 <= buf.len() {
                        buffer.push_back((
                            i16::from(buf[i]) | (i16::from(buf[i + 1]) << 8),
                            i16::from(buf[i + 2]) | (i16::from(buf[i + 3]) << 8),
                        ));

                        i += 4;
                    }

                    self.queued.notify_one();
                    Ok(i)
                }
            }
            Handle::Volume => {
                //TODO: support other offsets?
                if offset == 0 {
                    let value = str::from_utf8(buf)
                        .map_err(|_| Error::new(EINVAL))?
                        .trim()
                        .parse::<i32>()
                        .map_err(|_| Error::new(EINVAL))?;
                    if (0..=100).contains(&value) {
                        inner.volume = value;
                        Ok(buf.len())
                    } else {
                        Err(Error::new(EINVAL))
                    }
                } else {
                    // EOF
                    Ok(0)
                }
            }
            Handle::Record(_) | Handle::SchemeRoot => Err(Error::new(EBADF)),
        }
    }

    fn fstat(&mut self, id: usize, stat: &mut syscall::Stat, _ctx: &CallerCtx) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        stat.st_mode = match inner.handles.get(id)? {
            Handle::Audio { .. } => syscall::MODE_CHR | 0o222,
            Handle::Record(_) => syscall::MODE_CHR | 0o444,
            Handle::Volume => syscall::MODE_FILE | 0o666,
            Handle::SchemeRoot => syscall::MODE_DIR | 0o555,
        };
        Ok(())
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let inner = self.inner.lock().unwrap();
        let name = match inner.handles.get(id)? {
            Handle::Audio { .. } | Handle::SchemeRoot => "",
            Handle::Record(_) => "record",
            Handle::Volume => "volume",
        };
        FpathWriter::with(buf, "audio", |w| {
            w.push_str(name);
            Ok(())
        })
    }

    fn on_close(&mut self, id: usize) {
        // Dropping a Record handle closes the driver's capture file.
        let _ = self.inner.lock().unwrap().handles.remove(id);
    }
}
