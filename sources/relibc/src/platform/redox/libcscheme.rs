use crate::{c_str::CStr, header::stdlib::getenv, platform::types::c_char};
use redox_protocols::protocol::{F_DUPFD, F_DUPFD_CLOEXEC, O_CLOEXEC};
use syscall::{EIO, ENOENT, Error, Result, flag::O_SYMLINK};

pub const LIBC_SCHEME: &str = "/scheme/libc";

const ENV_MAX_LEN: i32 = i32::MAX;

macro_rules! env_str {
    ($lit:expr) => {
        #[allow(unused_unsafe)]
        {
            let val_bytes = unsafe { getenv(concat!($lit, "\0").as_ptr().cast::<c_char>()) };
            if val_bytes.is_null() {
                None
            } else if let Ok(val_str) = unsafe { CStr::from_ptr(val_bytes) }.to_str() {
                Some(val_str)
            } else {
                None
            }
        }
    };
}

pub fn open(path: &str, flags: usize) -> Result<usize> {
    assert!(path.starts_with(LIBC_SCHEME));

    if flags & O_SYMLINK != 0 {
        return Err(Error::new(ENOENT));
    }

    let basename = match path.strip_prefix(LIBC_SCHEME) {
        Some(path) => path.trim_matches('/'),
        _ => return Err(Error::new(EIO)),
    };

    // A new descriptor for an open one, as the BSDs' /dev/fd (Linux reopens
    // the file instead); O_CLOEXEC applies to the new descriptor.
    let duplicate = |fd: usize| {
        let cmd = if flags & O_CLOEXEC != 0 {
            F_DUPFD_CLOEXEC
        } else {
            F_DUPFD
        };
        redox_rt::sys::fcntl(fd, cmd, 0)
    };

    // Linux seems to allow you to read from or write to any of /dev/{stdin,stderr,stdout}
    match basename {
        "stderr" => duplicate(2),
        "stdin" => duplicate(0),
        "stdout" => duplicate(1),
        // /dev/fd/N (bash's process substitution, `diff <(a) <(b)`).
        fd if fd.starts_with("fd/") => match fd["fd/".len()..].parse::<usize>() {
            Ok(fd) => duplicate(fd),
            Err(_) => Err(Error::new(ENOENT)),
        },
        "tty" => {
            // The controlling terminal; without one, the terminal in $TTY
            // (the only /dev/tty before sessions had terminals).
            if let Ok(sid) = redox_rt::sys::posix_getsid(0)
                && let Ok(fd) = redox_rt::sys::open(format!("/scheme/pty/ctty/{sid}"), flags)
            {
                return Ok(fd);
            }
            if let Some(tty) = env_str!("TTY") {
                return redox_rt::sys::open(tty, flags);
            }
            Err(Error::new(ENOENT))
        }
        _ => Err(Error::new(ENOENT)),
    }
}
