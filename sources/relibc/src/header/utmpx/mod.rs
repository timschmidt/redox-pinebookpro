//! `utmpx.h` implementation: the login records.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/utmpx.h.html>.
//!
//! The records are kept in `/var/run/utmp` (who is logged in, cleared at
//! boot) and appended to `/var/log/wtmp` (the history, for `last`), as
//! arrays of `struct utmpx`. `login` writes them.

use core::{mem, ptr, slice};

use crate::{
    c_str::CStr,
    fs::File,
    header::{bits_timeval::timeval, fcntl, string::strncmp},
    io::{Read, Seek, SeekFrom, Write},
    platform::types::{c_char, c_int, c_long, c_short, pid_t},
    sync::Mutex,
};

pub const __UT_LINESIZE: usize = 32;
pub const __UT_NAMESIZE: usize = 32;
pub const __UT_HOSTSIZE: usize = 256;
pub const UT_LINESIZE: usize = __UT_LINESIZE;
pub const UT_NAMESIZE: usize = __UT_NAMESIZE;
pub const UT_HOSTSIZE: usize = __UT_HOSTSIZE;

pub const EMPTY: c_short = 0;
pub const RUN_LVL: c_short = 1;
pub const BOOT_TIME: c_short = 2;
pub const NEW_TIME: c_short = 3;
pub const OLD_TIME: c_short = 4;
pub const INIT_PROCESS: c_short = 5;
pub const LOGIN_PROCESS: c_short = 6;
pub const USER_PROCESS: c_short = 7;
pub const DEAD_PROCESS: c_short = 8;
pub const ACCOUNTING: c_short = 9;

const PATH_UTMPX: &core::ffi::CStr = c"/var/run/utmp";
const PATH_MAX_LEN: usize = 256;

/// How a process recorded as DEAD_PROCESS ended.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct exit_status {
    pub e_termination: c_short,
    pub e_exit: c_short,
}

/// A login record.
#[repr(C)]
pub struct utmpx {
    /// The kind of record (USER_PROCESS, DEAD_PROCESS, BOOT_TIME, ...).
    pub ut_type: c_short,
    /// The process ID of the login session.
    pub ut_pid: pid_t,
    /// The terminal, without "/dev/".
    pub ut_line: [c_char; __UT_LINESIZE],
    /// The terminal's identifier (the end of its name).
    pub ut_id: [c_char; 4],
    /// The user name.
    pub ut_user: [c_char; __UT_NAMESIZE],
    /// The remote host, if any.
    pub ut_host: [c_char; __UT_HOSTSIZE],
    pub ut_exit: exit_status,
    pub ut_session: c_long,
    /// When the record was made.
    pub ut_tv: timeval,
    pub ut_addr_v6: [c_int; 4],
    pub __unused: [c_char; 20],
}

impl utmpx {
    const EMPTY: Self = Self {
        ut_type: EMPTY,
        ut_pid: 0,
        ut_line: [0; __UT_LINESIZE],
        ut_id: [0; 4],
        ut_user: [0; __UT_NAMESIZE],
        ut_host: [0; __UT_HOSTSIZE],
        ut_exit: exit_status {
            e_termination: 0,
            e_exit: 0,
        },
        ut_session: 0,
        ut_tv: timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ut_addr_v6: [0; 4],
        __unused: [0; 20],
    };

    /// A copy (timeval is not Copy; the record is plain old data).
    fn copy(&self) -> Self {
        // SAFETY: plain old data.
        unsafe { ptr::read(self) }
    }

    fn as_bytes(&self) -> &[u8] {
        // SAFETY: plain old data.
        unsafe { slice::from_raw_parts((self as *const Self).cast(), mem::size_of::<Self>()) }
    }

    fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: plain old data; any bytes are a valid record.
        unsafe { slice::from_raw_parts_mut((self as *mut Self).cast(), mem::size_of::<Self>()) }
    }

    fn is_process(&self) -> bool {
        matches!(
            self.ut_type,
            INIT_PROCESS | LOGIN_PROCESS | USER_PROCESS | DEAD_PROCESS
        )
    }

    /// POSIX's getutxid() match.
    fn matches_id(&self, id: &utmpx) -> bool {
        match id.ut_type {
            RUN_LVL | BOOT_TIME | OLD_TIME | NEW_TIME => self.ut_type == id.ut_type,
            INIT_PROCESS | LOGIN_PROCESS | USER_PROCESS | DEAD_PROCESS => {
                self.is_process() && self.ut_id == id.ut_id
            }
            _ => false,
        }
    }

    /// POSIX's getutxline() match.
    fn matches_line(&self, line: &utmpx) -> bool {
        matches!(self.ut_type, LOGIN_PROCESS | USER_PROCESS)
            && unsafe { strncmp(self.ut_line.as_ptr(), line.ut_line.as_ptr(), __UT_LINESIZE) } == 0
    }
}

struct State {
    path: [u8; PATH_MAX_LEN],
    file: Option<File>,
    writable: bool,
    entry: utmpx,
}

impl State {
    fn path(&self) -> CStr<'_> {
        // No utmpxname(): the default file.
        match CStr::from_chars_until_nul(&self.path) {
            Ok(path) if !path.is_empty() => path,
            _ => PATH_UTMPX.into(),
        }
    }

    /// Opens the file if needed: read-only, or read-write (created) to
    /// write records.
    fn open(&mut self, write: bool) -> Option<&mut File> {
        if self.file.is_none() || (write && !self.writable) {
            let pos = self
                .file
                .as_mut()
                .and_then(|f| f.seek(SeekFrom::Current(0)).ok());
            let file = if write {
                File::create(self.path(), fcntl::O_RDWR | fcntl::O_CLOEXEC, 0o644).ok()?
            } else {
                File::open(self.path(), fcntl::O_RDONLY | fcntl::O_CLOEXEC).ok()?
            };
            self.file = Some(file);
            self.writable = write;
            if let Some(pos) = pos {
                let _ = self.file.as_mut()?.seek(SeekFrom::Start(pos));
            }
        }
        self.file.as_mut()
    }

    /// The next record, into `entry`.
    fn next(&mut self) -> bool {
        let Some(file) = self.open(false) else {
            return false;
        };
        let mut entry = utmpx::EMPTY;
        let bytes = entry.as_bytes_mut();
        let mut done = 0;
        while done < bytes.len() {
            match file.read(&mut bytes[done..]) {
                Ok(0) | Err(_) => return false,
                Ok(n) => done += n,
            }
        }
        self.entry = entry;
        true
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    path: [0; PATH_MAX_LEN],
    file: None,
    writable: false,
    entry: utmpx::EMPTY,
});

/// The record buffer returned by the get functions: the state is static,
/// so the pointer stays valid (until the next call, as POSIX says).
fn entry_ptr(state: &mut State) -> *mut utmpx {
    &mut state.entry
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
#[unsafe(no_mangle)]
pub extern "C" fn endutxent() {
    let mut state = STATE.lock();
    state.file = None;
    state.writable = false;
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
#[unsafe(no_mangle)]
pub extern "C" fn setutxent() {
    let mut state = STATE.lock();
    if let Some(file) = state.file.as_mut() {
        let _ = file.seek(SeekFrom::Start(0));
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
#[unsafe(no_mangle)]
pub extern "C" fn getutxent() -> *mut utmpx {
    let mut state = STATE.lock();
    if state.next() {
        entry_ptr(&mut state)
    } else {
        ptr::null_mut()
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutxid(id: *const utmpx) -> *mut utmpx {
    let Some(id) = (unsafe { id.as_ref() }) else {
        return ptr::null_mut();
    };
    let id = id.copy();
    let mut state = STATE.lock();
    while state.next() {
        if state.entry.matches_id(&id) {
            return entry_ptr(&mut state);
        }
    }
    ptr::null_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutxline(line: *const utmpx) -> *mut utmpx {
    let Some(line) = (unsafe { line.as_ref() }) else {
        return ptr::null_mut();
    };
    let line = line.copy();
    let mut state = STATE.lock();
    while state.next() {
        if state.entry.matches_line(&line) {
            return entry_ptr(&mut state);
        }
    }
    ptr::null_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/endutxent.html>.
///
/// Replaces the record that getutxid() would find (searching the whole
/// file), or appends the record.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pututxline(ut: *const utmpx) -> *mut utmpx {
    let Some(ut) = (unsafe { ut.as_ref() }) else {
        return ptr::null_mut();
    };
    let ut = ut.copy();
    let mut state = STATE.lock();
    if state.open(true).is_none() {
        return ptr::null_mut();
    }
    let size = mem::size_of::<utmpx>() as i64;
    let _ = state.file.as_mut().map(|f| f.seek(SeekFrom::Start(0)));
    let mut found = false;
    while state.next() {
        if state.entry.matches_id(&ut) {
            found = true;
            break;
        }
    }
    let Some(file) = state.file.as_mut() else {
        return ptr::null_mut();
    };
    let position = if found {
        file.seek(SeekFrom::Current(-size))
    } else {
        // A partial record at the end (a write cut short) is overwritten.
        file.seek(SeekFrom::End(0))
            .map(|end| end - end % size as u64)
            .and_then(|end| file.seek(SeekFrom::Start(end)))
    };
    if position.is_err() || file.write_all(ut.as_bytes()).is_err() {
        return ptr::null_mut();
    }
    state.entry = ut;
    entry_ptr(&mut state)
}

/// Uses `file` instead of /var/run/utmp (GNU). Returns 0, or -1 if the
/// name is too long.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utmpxname(file: *const c_char) -> c_int {
    let Some(file) = (unsafe { CStr::from_nullable_ptr(file) }) else {
        return -1;
    };
    let bytes = file.to_bytes();
    if bytes.len() >= PATH_MAX_LEN {
        return -1;
    }
    let mut state = STATE.lock();
    state.path = [0; PATH_MAX_LEN];
    state.path[..bytes.len()].copy_from_slice(bytes);
    state.file = None;
    state.writable = false;
    0
}

/// Appends a record to `file`, such as /var/log/wtmp (GNU).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn updwtmpx(file: *const c_char, ut: *const utmpx) {
    let (Some(file), Some(ut)) = (unsafe { CStr::from_nullable_ptr(file) }, unsafe {
        ut.as_ref()
    }) else {
        return;
    };
    if let Ok(mut file) = File::create(
        file,
        fcntl::O_WRONLY | fcntl::O_APPEND | fcntl::O_CLOEXEC,
        0o644,
    ) {
        let _ = file.write_all(ut.as_bytes());
    }
}
