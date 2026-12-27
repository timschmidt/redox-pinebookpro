//! `sys/wait.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_wait.h.html>.

use crate::{
    error::ResultExt,
    out::Out,
    header::signal::{
        CLD_CONTINUED, CLD_DUMPED, CLD_EXITED, CLD_KILLED, CLD_STOPPED, SIGCHLD, SIGCONT,
        siginfo_t,
    },
    platform::{
        ERRNO, Pal, Sys,
        types::{c_int, id_t, pid_t},
    },
};

/// The kind of ID `waitid` waits for.
pub type idtype_t = c_int;
/// Any child.
pub const P_ALL: idtype_t = 0;
/// The child with the process ID.
pub const P_PID: idtype_t = 1;
/// Any child in the process group (the caller's for ID 0).
pub const P_PGID: idtype_t = 2;

/// Redox: with waitid() flags, report no terminated children (it was
/// called without WEXITED). Not part of the API.
#[cfg(target_os = "redox")]
pub(crate) const WAIT_NOEXITED: usize = 0x0200_0000;

/// Do not hang if no status is available; return immediately.
pub const WNOHANG: c_int = 1;
/// Report status of stopped child process.
pub const WUNTRACED: c_int = 2;
/// Report status of continued child process.
pub const WCONTINUED: c_int = 8;

/// Status is returned for any child that has stopped upon receipt of a signal.
pub const WSTOPPED: c_int = 2;
/// Wait for processes that have terminated.
pub const WEXITED: c_int = 4;
/// Keep the process whose status is returned in `infop` in a waitable state.
pub const WNOWAIT: c_int = 0x0100_0000;

/// Non-POSIX, see <https://www.man7.org/linux/man-pages/man2/waitpid.2.html>.
///
/// Do not wait for children of other threads in the same thread group.
pub const __WNOTHREAD: c_int = 0x2000_0000;
/// Non-POSIX, see <https://www.man7.org/linux/man-pages/man2/waitpid.2.html>.
///
/// Wait for all children regardless of type ("clone" or "non-clone").
pub const __WALL: c_int = 0x4000_0000;
/// Non-POSIX, see <https://www.man7.org/linux/man-pages/man2/waitpid.2.html>.
///
/// Wait for "clone" children only.
#[expect(overflowing_literals, reason = "intentional")]
pub const __WCLONE: c_int = 0x8000_0000;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/wait.html>.
///
/// Obtains status information pertaining to one of the caller's child
/// processes.
///
/// If returning because the status of a child process is available, returns a
/// value equal to the process ID of the child process for which status is
/// reported. If returning due to the delivery of a signal to the calling
/// process, returns `-1` and sets errno to `EINTR`. If otherwise failing,
/// returns `-1` and sets errno.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wait(stat_loc: *mut c_int) -> pid_t {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();
    unsafe { waitpid(!0, stat_loc, 0) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/waitid.html>.
#[cfg(target_os = "redox")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn waitid(
    idtype: idtype_t,
    id: id_t,
    infop: *mut siginfo_t,
    options: c_int,
) -> c_int {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();

    let einval = || {
        ERRNO.set(crate::header::errno::EINVAL);
        -1
    };
    if options & !(WNOHANG | WEXITED | WSTOPPED | WCONTINUED | WNOWAIT) != 0
        || options & (WEXITED | WSTOPPED | WCONTINUED) == 0
        || infop.is_null()
    {
        return einval();
    }
    let pid = match (idtype, pid_t::try_from(id)) {
        (P_ALL, _) => -1,
        (P_PID, Ok(pid)) if pid > 0 => pid,
        (P_PGID, Ok(pgid)) if pgid >= 0 => -pgid,
        _ => return einval(),
    };
    // WSTOPPED is WUNTRACED; WEXITED is implied for waitpid.
    let mut flags = options & !WEXITED;
    if options & WEXITED == 0 {
        flags |= WAIT_NOEXITED as c_int;
    }

    let mut status: c_int = 0;
    let child = match Sys::waitpid(pid, Some(Out::from_mut(&mut status)), flags) {
        Ok(child) => child,
        Err(err) => {
            ERRNO.set(err.0);
            return -1;
        }
    };
    let mut info: siginfo_t = unsafe { core::mem::zeroed() };
    if child > 0 {
        let (code, value) = if status & 0x7f == 0 {
            (CLD_EXITED, (status >> 8) & 0xff)
        } else if status & 0xff == 0x7f {
            (CLD_STOPPED, (status >> 8) & 0xff)
        } else if status == 0xffff {
            (CLD_CONTINUED, SIGCONT as c_int)
        } else if status & 0x80 != 0 {
            (CLD_DUMPED, status & 0x7f)
        } else {
            (CLD_KILLED, status & 0x7f)
        };
        info.si_signo = SIGCHLD as c_int;
        info.si_code = code;
        info.si_pid = child;
        info.si_status = value;
    }
    // No child with a status (WNOHANG): si_pid and si_signo are zero.
    unsafe { infop.write(info) };
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/waitpid.html>.
///
/// Obtains status information pertaining to one of the caller's child
/// processes.
///
/// If returning because the status of a child process is available, returns a
/// value equal to the process ID of the child process for which status is
/// reported. If returning due to the delivery of a signal to the calling
/// process, returns `-1` and sets errno to `EINTR`. if invoked with `WNOHANG`
/// set in `options`, it has at least one child process specified by `pid` for
/// wchich status is not available, and status is not available for any process
/// specified by `pid`, `0` is returned. If otherwise failing, returns `-1` and
/// sets errno.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn waitpid(pid: pid_t, stat_loc: *mut c_int, options: c_int) -> pid_t {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();
    Sys::waitpid(pid, unsafe { Out::nullable(stat_loc) }, options).or_minus_one_errno()
}
