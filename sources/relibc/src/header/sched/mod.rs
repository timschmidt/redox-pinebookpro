//! `sched.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sched.h.html>.

use crate::{
    error::{Errno, ResultExt},
    header::{
        errno::{EINVAL, EPERM},
        time::timespec,
    },
    platform::{
        Pal, Sys,
        types::{c_int, pid_t},
    },
};

// TODO: There are extensions, but adding more member is breaking ABI for pthread_attr_t
/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sched.h.html>.
///
/// Scheduling parameters required for each supported scheduling policy.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct sched_param {
    /// Process or thread execution scheduling priority.
    pub sched_priority: c_int,
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sched.h.html>.
///
/// First in first out (FIFO) scheduling policy.
pub const SCHED_FIFO: c_int = 0;
/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sched.h.html>.
///
/// Round robin scheduling policy.
pub const SCHED_RR: c_int = 1;
/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sched.h.html>.
///
/// Another scheduling policy.
pub const SCHED_OTHER: c_int = 2;

// Redox schedules every thread with the time-sharing policy (SCHED_OTHER,
// static priority 0). The real-time policies are known, so their priority
// ranges match Linux, but switching to them fails with EPERM, the error an
// unprivileged Linux process gets.

fn priority_range(policy: c_int) -> Result<(c_int, c_int), Errno> {
    match policy {
        SCHED_FIFO | SCHED_RR => Ok((1, 99)),
        SCHED_OTHER => Ok((0, 0)),
        _ => Err(Errno(EINVAL)),
    }
}

fn check_pid(pid: pid_t) -> Result<(), Errno> {
    if pid < 0 { Err(Errno(EINVAL)) } else { Ok(()) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_get_priority_max.html>.
#[unsafe(no_mangle)]
pub extern "C" fn sched_get_priority_max(policy: c_int) -> c_int {
    priority_range(policy).map(|(_, max)| max).or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_get_priority_max.html>.
#[unsafe(no_mangle)]
pub extern "C" fn sched_get_priority_min(policy: c_int) -> c_int {
    priority_range(policy).map(|(min, _)| min).or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_getparam.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sched_getparam(pid: pid_t, param: *mut sched_param) -> c_int {
    (|| {
        check_pid(pid)?;
        if param.is_null() {
            return Err(Errno(EINVAL));
        }
        unsafe { param.write(sched_param { sched_priority: 0 }) };
        Ok(0)
    })()
    .or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_getscheduler.html>.
#[unsafe(no_mangle)]
pub extern "C" fn sched_getscheduler(pid: pid_t) -> c_int {
    check_pid(pid).map(|()| SCHED_OTHER).or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_rr_get_interval.html>.
///
/// Threads have no fixed time slice to report (no SCHED_RR): zero, as Linux
/// gives for SCHED_FIFO.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sched_rr_get_interval(pid: pid_t, time: *mut timespec) -> c_int {
    (|| {
        check_pid(pid)?;
        let time = unsafe { time.as_mut() }.ok_or(Errno(EINVAL))?;
        *time = timespec::default();
        Ok(0)
    })()
    .or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_setparam.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sched_setparam(pid: pid_t, param: *const sched_param) -> c_int {
    match unsafe { sched_setscheduler(pid, SCHED_OTHER, param) } {
        -1 => -1,
        _ => 0,
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_setscheduler.html>.
///
/// Returns the previous policy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sched_setscheduler(
    pid: pid_t,
    policy: c_int,
    param: *const sched_param,
) -> c_int {
    (|| {
        check_pid(pid)?;
        if param.is_null() {
            return Err(Errno(EINVAL));
        }
        let (min, max) = priority_range(policy)?;
        let prio = unsafe { (*param).sched_priority };
        if prio < min || prio > max {
            return Err(Errno(EINVAL));
        }
        if policy != SCHED_OTHER {
            return Err(Errno(EPERM));
        }
        Ok(SCHED_OTHER)
    })()
    .or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sched_yield.html>.
///
/// Force the running thread to relinquish the processor until it again
/// becomes the head of its thread list.
#[unsafe(no_mangle)]
pub extern "C" fn sched_yield() -> c_int {
    Sys::sched_yield().map(|()| 0).or_minus_one_errno()
}
