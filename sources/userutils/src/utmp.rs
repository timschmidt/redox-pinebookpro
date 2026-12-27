//! Login records (utmpx): who is logged in (/var/run/utmp) and the history
//! (/var/log/wtmp), through relibc's utmpx functions, for who, w and last.

use std::ffi::{c_char, c_int, c_long, c_short};
use std::time::{SystemTime, UNIX_EPOCH};

const USER_PROCESS: c_short = 7;
const DEAD_PROCESS: c_short = 8;
const WTMP: &std::ffi::CStr = c"/var/log/wtmp";

#[repr(C)]
struct ExitStatus {
    e_termination: c_short,
    e_exit: c_short,
}

#[repr(C)]
struct TimeVal {
    tv_sec: i64,
    tv_usec: c_long,
}

/// relibc's struct utmpx.
#[repr(C)]
struct Utmpx {
    ut_type: c_short,
    ut_pid: c_int,
    ut_line: [c_char; 32],
    ut_id: [c_char; 4],
    ut_user: [c_char; 32],
    ut_host: [c_char; 256],
    ut_exit: ExitStatus,
    ut_session: c_long,
    ut_tv: TimeVal,
    ut_addr_v6: [c_int; 4],
    unused: [c_char; 20],
}

unsafe extern "C" {
    fn setutxent();
    fn endutxent();
    fn pututxline(ut: *const Utmpx) -> *mut Utmpx;
    fn updwtmpx(file: *const c_char, ut: *const Utmpx);
}

fn fill(dst: &mut [c_char], src: &str) {
    for (d, s) in dst.iter_mut().zip(src.bytes()) {
        *d = s as c_char;
    }
}

/// The terminal of standard input as a utmp line: its path without
/// "/scheme/" (debug/no-preserve, fbcon/2, pty/3).
pub fn terminal_line() -> Option<String> {
    let mut buf = [0u8; 256];
    let len = libredox::call::fpath(0, &mut buf).ok()?;
    let path = std::str::from_utf8(&buf[..len]).ok()?;
    let line = path
        .strip_prefix("/scheme/")
        .or_else(|| path.strip_prefix("/dev/"))
        .unwrap_or(path);
    Some(line.to_string())
}

fn record(ut_type: c_short, pid: u32, line: &str, user: &str, exit: Option<i32>) -> Utmpx {
    let mut ut = Utmpx {
        ut_type,
        ut_pid: pid as c_int,
        ut_line: [0; 32],
        ut_id: [0; 4],
        ut_user: [0; 32],
        ut_host: [0; 256],
        ut_exit: ExitStatus {
            e_termination: 0,
            e_exit: exit.unwrap_or(0) as c_short,
        },
        ut_session: pid as c_long,
        ut_tv: TimeVal {
            tv_sec: 0,
            tv_usec: 0,
        },
        ut_addr_v6: [0; 4],
        unused: [0; 20],
    };
    fill(&mut ut.ut_line, line);
    // The id is the end of the line (as getty does on Linux).
    let id_start = line.len().saturating_sub(4);
    fill(&mut ut.ut_id, line.get(id_start..).unwrap_or(line));
    fill(&mut ut.ut_user, user);
    if let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) {
        ut.ut_tv.tv_sec = now.as_secs() as i64;
        ut.ut_tv.tv_usec = now.subsec_micros() as c_long;
    }
    ut
}

fn write(ut: &Utmpx) {
    unsafe {
        setutxent();
        pututxline(ut);
        endutxent();
        updwtmpx(WTMP.as_ptr(), ut);
    }
}

/// Records that `user` logged in on `line` with session process `pid`.
pub fn login(line: &str, user: &str, pid: u32) {
    write(&record(USER_PROCESS, pid, line, user, None));
}

/// Records the end of the session on `line`.
pub fn logout(line: &str, pid: u32, exit: Option<i32>) {
    write(&record(DEAD_PROCESS, pid, line, "", exit));
}
