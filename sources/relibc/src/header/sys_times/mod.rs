//! `sys/times.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_times.h.html>.

use core::mem::MaybeUninit;

use crate::{
    error::ResultExt,
    header::{
        sys_resource::{RUSAGE_CHILDREN, RUSAGE_SELF, rusage},
        sys_select::timeval,
        time::{CLOCK_MONOTONIC, timespec},
        unistd::{_SC_CLK_TCK, sysconf},
    },
    out::Out,
    platform::{
        Pal, Sys,
        types::clock_t,
    },
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_times.h.html>.
#[repr(C)]
pub struct tms {
    pub tms_utime: clock_t,
    pub tms_stime: clock_t,
    pub tms_cutime: clock_t,
    pub tms_cstime: clock_t,
}

fn ticks(sec: i64, usec: i64, hz: i64) -> clock_t {
    (sec * hz + usec * hz / 1_000_000) as clock_t
}

fn usage(who: i32, hz: i64) -> Result<(clock_t, clock_t), crate::error::Errno> {
    let mut r = MaybeUninit::<rusage>::uninit();
    Sys::getrusage(who, Out::from_uninit_mut(&mut r))?;
    // SAFETY: getrusage succeeded and initialized it.
    let r = unsafe { r.assume_init() };
    let t = |tv: timeval| ticks(tv.tv_sec as i64, tv.tv_usec as i64, hz);
    Ok((t(r.ru_utime), t(r.ru_stime)))
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/times.html>.
///
/// Returns the elapsed real time in clock ticks since an arbitrary point
/// (the monotonic clock's epoch) and fills `out` with the CPU times of the
/// process and of its waited-for children.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn times(out: *mut tms) -> clock_t {
    let hz = i64::from(unsafe { sysconf(_SC_CLK_TCK) }).max(1);
    let result = (|| {
        let (utime, stime) = usage(RUSAGE_SELF, hz)?;
        let (cutime, cstime) = usage(RUSAGE_CHILDREN, hz)?;
        let mut now = MaybeUninit::<timespec>::uninit();
        Sys::clock_gettime(CLOCK_MONOTONIC, Out::from_uninit_mut(&mut now))?;
        // SAFETY: clock_gettime succeeded and initialized it.
        let now = unsafe { now.assume_init() };
        if !out.is_null() {
            unsafe {
                out.write(tms {
                    tms_utime: utime,
                    tms_stime: stime,
                    tms_cutime: cutime,
                    tms_cstime: cstime,
                });
            }
        }
        Ok(ticks(now.tv_sec as i64, (now.tv_nsec / 1000) as i64, hz))
    })();
    result.or_minus_one_errno()
}
