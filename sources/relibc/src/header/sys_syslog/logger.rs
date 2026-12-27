use alloc::{borrow::ToOwned, string::String};
use core::{ffi::VaList, ptr::null_mut};

use crate::{
    c_str::CStr,
    error::Result,
    header::{
        stdio::{fprintf, printf::printf, stderr},
        time::time,
        unistd::getpid,
    },
    io::Write,
    platform::{
        self,
        types::{c_char, c_int},
    },
    sync::Mutex,
};

use bitflags::bitflags;
use chrono::{DateTime, Utc};

use super::{
    LOG_CONS, LOG_DEBUG, LOG_NDELAY, LOG_NOWAIT, LOG_ODELAY, LOG_PERROR, LOG_PID, LOG_UPTO,
    LOG_USER, sys::LogFile,
};

pub(super) static LOGGER: Mutex<LogParams<LogFile>> = Mutex::new(LogParams::new(None));

pub(super) struct LogParams<L: LogSink> {
    /// Identity prepended to each log message. POSIX does not specific what to do when it's empty,
    /// but the program name is a common default.
    ident: String,
    pub opt: Config,
    /// The levels logged (setlogmask): LOG_MASK bits.
    pub mask: c_int,
    /// The facility of messages that name none (openlog).
    pub facility: c_int,
    writer: Option<L>,
}

impl<L: LogSink> LogParams<L> {
    pub const fn new(writer: Option<L>) -> Self {
        LogParams {
            ident: String::new(),
            opt: Config::DelayOpen,
            mask: LOG_UPTO(LOG_DEBUG),
            facility: LOG_USER,
            writer,
        }
    }

    /// Logs a message of `priority` (level, and facility if not the
    /// default) if its level is in the mask.
    pub fn write_log(&mut self, priority: c_int, message: CStr<'_>, ap: VaList) {
        // As musl: bits besides the level and facility make it invalid.
        if priority & !0x3ff != 0 || self.mask & (1 << (priority & 7)) == 0 {
            return;
        }
        let priority = if priority & 0x3f8 == 0 {
            priority | self.facility
        } else {
            priority
        };
        if message.is_empty() {
            return;
        }
        if self.ident.is_empty() {
            self.set_identity(None);
        }

        let epoch = unsafe { time(null_mut()) };
        let currtime: DateTime<Utc> = DateTime::from_timestamp(epoch, 0).unwrap_or_default();
        let currtime_s = currtime.format("%b %e %T %Y");
        let pid = self.opt.contains(Config::Pid).then(|| getpid());
        // `ident` keeps a NUL terminator for fprintf below.
        let ident = self.ident.trim_end_matches('\0');

        // journald from systemd rewrites log messages from syslog into its own style. We'll
        // still use the same style as other libc even though it's implementation specific.
        let mut buffer = if let Some(pid) = pid {
            format!("<{}>{} {}[{}]: ", priority, currtime_s, ident, pid).into_bytes()
        } else {
            format!("<{}>{} {}: ", priority, currtime_s, ident).into_bytes()
        };
        let prefix = buffer.len();

        // SAFETY:
        // * Assumes caller passed in a valid C string; printf should handle that invariant.
        // * `buffer` grows to fit the formatted string.
        unsafe { printf(&mut buffer, message, ap) };
        buffer.extend(b"\n\0");

        // The log gets the line without the NUL (only fprintf below needs
        // it), each message on its own: the sink is buffered, and an
        // unflushed message stayed in the buffer until closelog() (many
        // programs never call it), while Linux's datagram socket needs one
        // write per message.
        let line = &buffer[..buffer.len() - 1];
        let send = |writer: &mut Option<L>| {
            writer.as_mut().is_some_and(|w| {
                let sink = w.writer();
                sink.write_all(line).and_then(|()| sink.flush()).is_ok()
            })
        };
        if self.maybe_open_logger().is_ok() && !send(&mut self.writer) {
            // Try reopening the log file once and retrying as musl does.
            if !(self.open_logger().is_ok() && send(&mut self.writer))
                && self.opt.contains(Config::Console)
            {
                // TODO: Log error to /dev/console & Redox equivalent
            }
        }
        if self.opt.contains(Config::PError) {
            // SAFETY:
            // * `ident` is a valid byte string that is NUL terminated when set.
            // * `buffer` is a valid byte string that is NUL terminated above.
            unsafe {
                // musl and glibc only print the message rather than the prefix + message to stderr
                fprintf(
                    stderr,
                    c"%s: %s".as_ptr(),
                    self.ident.as_ptr().cast::<c_char>(),
                    buffer[prefix..].as_ptr().cast::<c_char>(),
                );
            }
        }
    }

    /// Set or clear log identity from a C string.
    ///
    /// Null or empty identities are valid as it just resets the global ident.
    pub fn set_identity_cstr(&mut self, ident: Option<CStr<'_>>) {
        let ident = ident
            .and_then(|ident| (!ident.is_empty()).then(|| ident.to_str().ok()))
            .flatten();
        self.set_identity(ident);
    }

    /// Set or clear log identity.
    ///
    /// The log identity is prepended to each message. If unset, the program name will be used as a
    /// default.
    pub fn set_identity(&mut self, ident: Option<&str>) {
        self.ident = ident
            .map(|ident| {
                let ident = ident.bytes().chain([0]).collect();
                // SAFETY: Already validated
                unsafe { String::from_utf8_unchecked(ident) }
            })
            .unwrap_or_else(|| {
                unsafe { CStr::from_nullable_ptr(platform::program_invocation_short_name) }
                    .and_then(|name| {
                        let name = name.to_str().ok()?.bytes().chain([0]).collect();
                        // SAFETY: Validated above
                        Some(unsafe { String::from_utf8_unchecked(name) })
                    })
                    .unwrap_or_else(|| "\0".to_owned())
            });
    }

    /// Open the internal [`LogFile`] if it's not open.
    pub fn maybe_open_logger(&mut self) -> Result<()> {
        if self.writer.is_none() {
            self.open_logger()
        } else {
            Ok(())
        }
    }

    /// Open or reopen the internal [`LogFile`].
    pub fn open_logger(&mut self) -> Result<()> {
        L::open().map(|file| {
            self.writer.replace(file);
        })
    }

    /// Close the open writer to the system logger (optional).
    pub fn close(&mut self) {
        self.writer.take();
    }
}

/// Operating system specific log handling.
pub(super) trait LogSink {
    type Sink: Write;

    fn open() -> Result<Self>
    where
        Self: Sized;

    fn writer(&mut self) -> &mut Self::Sink;
}

bitflags! {
    #[derive(Clone, Copy)]
    pub struct Config: c_int {
        const Pid = LOG_PID;
        const Console = LOG_CONS;
        const DelayOpen = LOG_ODELAY;
        const NoDelay = LOG_NDELAY;
        const NoWait = LOG_NOWAIT;
        const PError = LOG_PERROR;
    }
}

