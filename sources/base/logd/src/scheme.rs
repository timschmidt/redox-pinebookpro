use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::mem;
use std::os::fd::{FromRawFd, RawFd};
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use redox_scheme::{CallerCtx, SendFdRequest, Socket};
use scheme_utils::{resource_scheme, FpathWriter, ResourceOpenResult, ResourceSync};
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Stat, MODE_FILE};

/// Lines kept for new sinks and for /scheme/log/backlog.
const BACKLOG_LINES: usize = 2000;

resource_scheme! {
   pub(crate) LogScheme<>;
   type SchemeData = LogSchemeData;

   pub(crate) enum LogResource {
       SchemeRoot(SchemeRoot),
       AddSink(AddSink),
       Backlog(Backlog),
       Log(Log),
   }
}

pub struct LogSchemeData {
    socket: Rc<Socket>,
    kernel_debug: File,
    output_tx: Sender<OutputCmd>,
    backlog: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

enum OutputCmd {
    Log(Vec<u8>),
    AddSink(usize),
}

impl LogSchemeData {
    pub fn new(socket: Rc<Socket>) -> Self {
        let kernel_debug = OpenOptions::new()
            .write(true)
            .open("/scheme/debug")
            .unwrap();

        let mut kernel_sys_log = std::fs::File::open("/scheme/sys/log").unwrap();

        let (output_tx, output_rx) = mpsc::channel::<OutputCmd>();
        let backlog = Arc::new(Mutex::new(VecDeque::new()));
        let logs = Arc::clone(&backlog);

        std::thread::spawn(move || {
            let mut files: Vec<File> = vec![];
            for cmd in output_rx {
                match cmd {
                    OutputCmd::Log(line) => {
                        // A sink whose reader is gone (EPIPE) is dropped;
                        // it used to stay and be written to forever.
                        files.retain_mut(|file| {
                            !matches!(file.write(&line), Err(e) if e.raw_os_error() == Some(EPIPE))
                        });
                        let mut logs = logs.lock().unwrap();
                        logs.push_back(line);
                        // Keep a limited amount of logs for backfilling to bound memory usage
                        while logs.len() > BACKLOG_LINES {
                            logs.pop_front();
                        }
                    }
                    OutputCmd::AddSink(log_fd) => {
                        let mut file = unsafe { File::from_raw_fd(log_fd as RawFd) };
                        let ok = logs
                            .lock()
                            .unwrap()
                            .iter()
                            .all(|line| file.write(line).is_ok());
                        if ok {
                            files.push(file)
                        }
                    }
                }
            }
        });

        let output_tx2 = output_tx.clone();
        std::thread::spawn(move || {
            let mut handle_buf = vec![];
            let mut buf = [0; 4096];
            buf[.."kernel: ".len()].copy_from_slice(b"kernel: ");
            loop {
                let n = kernel_sys_log.read(&mut buf["kernel: ".len()..]).unwrap();
                if n == 0 {
                    // FIXME currently possible as /scheme/log/kernel presents a snapshot of the log queue
                    break;
                }
                Self::write_logs(&output_tx2, &mut handle_buf, "kernel", &buf, None);
            }
        });

        LogSchemeData {
            socket,
            kernel_debug,
            output_tx,
            backlog,
        }
    }

    fn write_logs(
        output_tx: &Sender<OutputCmd>,
        handle_buf: &mut Vec<u8>,
        context: &str,
        buf: &[u8],
        mut kernel_debug: Option<&mut File>,
    ) {
        let mut i = 0;
        while i < buf.len() {
            let b = buf[i];

            if handle_buf.is_empty() && !context.is_empty() {
                handle_buf.extend_from_slice(context.as_bytes());
                handle_buf.extend_from_slice(b": ");
            }

            handle_buf.push(b);

            if b == b'\n' {
                if let Some(kernel_debug) = kernel_debug.as_mut() {
                    // Writing to the kernel debug log never blocks
                    let _ = kernel_debug.write(handle_buf);
                    let _ = kernel_debug.flush();
                }

                // fbbootlogd requires \r\n
                handle_buf.pop();
                handle_buf.extend(b"\r\n");

                output_tx
                    .send(OutputCmd::Log(mem::take(handle_buf)))
                    .unwrap();
            }

            i += 1;
        }
    }
}

#[derive(Debug)]
pub(crate) struct SchemeRoot;

impl ResourceSync for SchemeRoot {
    type ResourceEnum = LogResource;
    type SchemeData = LogSchemeData;

    fn openat<'a>(
        &mut self,
        scheme_data: &mut Self::SchemeData,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<ResourceOpenResult<Self::ResourceEnum>> {
        let data = if path == "add_sink" {
            LogResource::AddSink(AddSink)
        } else if path == "backlog" {
            // A snapshot of the kept lines, with Unix line ends.
            let mut text = Vec::new();
            for line in scheme_data.backlog.lock().unwrap().iter() {
                let line = line.strip_suffix(b"\r\n").unwrap_or(line);
                text.extend_from_slice(line);
                text.push(b'\n');
            }
            return Ok(ResourceOpenResult::ThisScheme {
                data: LogResource::Backlog(Backlog(text)),
                flags: NewFdFlags::POSITIONED,
            });
        } else {
            LogResource::Log(Log {
                context: path.to_string().into_boxed_str(),
                bufs: BTreeMap::new(),
            })
        };

        Ok(ResourceOpenResult::ThisScheme {
            data,
            flags: NewFdFlags::empty(),
        })
    }
}

#[derive(Debug)]
struct AddSink;

impl ResourceSync for AddSink {
    type ResourceEnum = LogResource;
    type SchemeData = LogSchemeData;

    fn on_sendfd(
        &mut self,
        scheme_data: &mut Self::SchemeData,
        sendfd_request: &SendFdRequest,
    ) -> Result<usize> {
        let mut new_fd = usize::MAX;
        if let Err(e) = sendfd_request.obtain_fd(
            &scheme_data.socket,
            syscall::FobtainFdFlags::CLOEXEC,
            std::slice::from_mut(&mut new_fd),
        ) {
            return Err(e);
        }
        scheme_data
            .output_tx
            .send(OutputCmd::AddSink(new_fd))
            .unwrap();

        Ok(1)
    }

    fn fpath(&mut self, _scheme_data: &mut Self::SchemeData, w: &mut FpathWriter) -> Result<()> {
        w.push_str("add_sink");
        Ok(())
    }
}

/// /scheme/log/backlog: the lines logd keeps (the boot log, daemon and
/// syslog messages, kernel messages), read-only, for dmesg.
struct Backlog(Vec<u8>);

impl std::fmt::Debug for Backlog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Backlog({} bytes)", self.0.len())
    }
}

impl ResourceSync for Backlog {
    type ResourceEnum = LogResource;
    type SchemeData = LogSchemeData;

    fn read(
        &mut self,
        _scheme_data: &mut Self::SchemeData,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
    ) -> Result<usize> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }

    fn fstat(&mut self, _scheme_data: &mut Self::SchemeData, stat: &mut Stat) -> Result<()> {
        stat.st_mode = MODE_FILE | 0o444;
        stat.st_size = self.0.len() as u64;
        Ok(())
    }

    fn fpath(&mut self, _scheme_data: &mut Self::SchemeData, w: &mut FpathWriter) -> Result<()> {
        w.push_str("backlog");
        Ok(())
    }
}

#[derive(Debug)]
struct Log {
    context: Box<str>,
    bufs: BTreeMap<usize, Vec<u8>>,
}

impl ResourceSync for Log {
    type ResourceEnum = LogResource;
    type SchemeData = LogSchemeData;

    fn read(
        &mut self,
        _scheme_data: &mut Self::SchemeData,
        _buf: &mut [u8],
        _offset: u64,
        _fcntl_flags: u32,
    ) -> Result<usize> {
        Ok(0)
    }

    fn write_with_ctx(
        &mut self,
        scheme_data: &mut Self::SchemeData,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx_do_not_use: &CallerCtx,
    ) -> Result<usize> {
        // FIXME remove CallerCtx usage
        let handle_buf = self
            .bufs
            .entry(ctx_do_not_use.pid)
            .or_insert_with(|| Vec::new());

        LogSchemeData::write_logs(
            &scheme_data.output_tx,
            handle_buf,
            &self.context,
            buf,
            Some(&mut scheme_data.kernel_debug),
        );

        Ok(buf.len())
    }

    fn fcntl(
        &mut self,
        _scheme_data: &mut Self::SchemeData,
        _cmd: usize,
        _arg: usize,
    ) -> Result<usize> {
        Ok(0)
    }

    fn fpath(&mut self, _scheme_data: &mut Self::SchemeData, w: &mut FpathWriter) -> Result<()> {
        w.push_str(&self.context);
        Ok(())
    }

    fn fsync(&mut self, _scheme_data: &mut Self::SchemeData) -> Result<()> {
        //TODO: flush remaining data?

        Ok(())
    }
}
