use redox_rt::proc::FdGuard;

use crate::{
    error::{Errno, Result},
    header::{
        errno::EIO,
        signal,
        time::{CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, itimerspec, timespec},
        unistd::get_cpu_count,
    },
    out::Out,
    platform::{
        Pal, PalSignal, Sys,
        sys::event,
        types::{c_int, c_void, clockid_t, pid_t, pthread_t, timer_t},
    },
    sync::Mutex,
};
use alloc::collections::BTreeMap;
use core::{
    mem::{MaybeUninit, size_of},
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

pub(crate) static TIMERS: Mutex<BTreeMap<usize, RlctTimer>> = Mutex::new(BTreeMap::new());

static TIMER_ID: AtomicUsize = AtomicUsize::new(1);

/// timer_t internal data, ABI unstable
pub(crate) struct RlctTimer {
    /// The key to this struct. This is NOT to be dereferenced
    pub key: timer_t,
    pub clockid: clockid_t,
    pub timerfd: FdGuard<true>,
    pub eventfd: FdGuard<true>,
    pub evp: signal::sigevent,
    pub thread: pthread_t,
    /// relibc handles it_interval, not the kernel
    pub next_wake_time: itimerspec,
    /// kernel does not support unregistering timer
    pub next_wake_version: usize,
    // When non-zero, timer_routine delivers SIGALRM via kill(process_pid, sig)
    // instead of rlct_kill (thread-specific). Used by alarm().
    pub process_pid: pid_t,
    /// Expirations since the last signal was sent that sent none, as it was
    /// still pending (timer_getoverrun).
    pub overrun: c_int,
}

unsafe impl Send for RlctTimer {}
unsafe impl Sync for RlctTimer {}

impl RlctTimer {
    /// Get the new instance of [`RlctTimer`], get the key
    pub fn create(
        clockid: i32,
        evp: &signal::sigevent,
        timerfd: FdGuard<true>,
        eventfd: FdGuard<true>,
    ) -> timer_t {
        let id = TIMER_ID.fetch_add(1, Ordering::SeqCst);
        // TODO: how to avoid cast?
        let key: timer_t = id as _;
        let timer_st = RlctTimer {
            key,
            clockid,
            timerfd,
            eventfd,
            evp: evp.clone(),
            thread: ptr::null_mut(),
            next_wake_time: itimerspec::default(),
            next_wake_version: 0,
            process_pid: Sys::getpid(),
            overrun: 0,
        };
        assert!(TIMERS.lock().insert(id, timer_st).is_none());
        key
    }
}

pub extern "C" fn timer_routine(arg: *mut c_void) -> *mut c_void {
    unsafe {
        // do not deliver any signal to this thread
        let mut set: u64 = 0;
        signal::sigfillset(&raw mut set);
        signal::pthread_sigmask(signal::SIG_SETMASK, &raw mut set, ptr::null_mut());
    }
    let eventfd = {
        let timers = TIMERS.lock();
        let Some(timer_st) = timers.get(&arg.addr()) else {
            return ptr::null_mut();
        };
        timer_st.eventfd.as_raw_fd()
    };
    loop {
        let mut buf = MaybeUninit::uninit();
        let res = event::queue_get_events(eventfd, Out::from_uninit_mut(&mut buf), 1, 0);
        if let Ok(res) = res {
            assert_eq!(res, 1, "EOF is not yet well defined for event queues");
        } else {
            break;
        }

        let mut timers = TIMERS.lock();
        let Some(timer_st) = timers.get_mut(&arg.addr()) else {
            return ptr::null_mut();
        };
        // Whether this wake-up is the timer's expiry is decided from its state
        // now: timer_settime may have disarmed or re-armed it since the kernel
        // timeout was requested, and every request leaves its own wake-up.
        if timer_expired(timer_st).is_err() {
            timer_st.thread = ptr::null_mut();
            break;
        }
    }
    ptr::null_mut()
}

pub(crate) fn ns(t: &timespec) -> i128 {
    i128::from(t.tv_sec) * 1_000_000_000 + i128::from(t.tv_nsec)
}

/// Handle a wake-up of the timer thread (see timer_routine).
fn timer_expired(timer_st: &mut RlctTimer) -> Result<()> {
    let value = timer_st.next_wake_time.it_value.clone();
    if value.is_zero() {
        // Disarmed: the wake-up of an earlier arming.
        return Ok(());
    }
    let mut now = timespec::default();
    Sys::clock_gettime(timer_st.clockid, Out::from_mut(&mut now))?;
    if ns(&value) > ns(&now) {
        // Not due: the wake-up of an earlier arming. Ask for this one again,
        // in case the kernel keeps only the latest request.
        return timer_request_wakeup(timer_st);
    }

    if timer_st.evp.sigev_notify == signal::SIGEV_THREAD {
        if let Some(fun) = timer_st.evp.sigev_notify_function {
            fun(timer_st.evp.sigev_value);
        }
    } else if timer_st.evp.sigev_notify == signal::SIGEV_SIGNAL {
        // One signal at a time per timer: an expiry while it is still
        // pending is an overrun.
        let signo = timer_st.evp.sigev_signo;
        let pending = (1..=64).contains(&signo)
            && redox_rt::signal::process_pending() & (1 << (signo - 1)) != 0;
        if pending {
            timer_st.overrun = timer_st.overrun.saturating_add(1);
        } else {
            timer_st.overrun = 0;
            Sys::sigqueue(timer_st.process_pid, signo as _, timer_st.evp.sigev_value)?;
        }
    }

    let interval = ns(&timer_st.next_wake_time.it_interval);
    if interval == 0 {
        timer_st.next_wake_time.it_value = timespec::default();
        return Ok(());
    }
    // The next period starts where this one was due, not when the thread
    // woke up (no drift); periods already over are skipped (overruns).
    let periods = (ns(&now) - ns(&value)) / interval + 1;
    if timer_st.evp.sigev_notify == signal::SIGEV_SIGNAL {
        let missed = c_int::try_from(periods - 1).unwrap_or(c_int::MAX);
        timer_st.overrun = timer_st.overrun.saturating_add(missed);
    }
    let next = ns(&value) + periods * interval;
    timer_st.next_wake_time.it_value = timespec {
        tv_sec: (next / 1_000_000_000) as _,
        tv_nsec: (next % 1_000_000_000) as _,
    };
    timer_request_wakeup(timer_st)
}

/// Ask the kernel to wake the timer thread at next_wake_time.it_value.
/// The monotonic time at which the kernel should wake the timer thread.
///
/// The process CPU-time clock (ITIMER_PROF, ITIMER_VIRTUAL) has no kernel
/// timer: the thread wakes when the process could have used the CPU time
/// left with every CPU busy, and checks the clock again (timer_expired).
pub(crate) fn kernel_deadline(timer_st: &RlctTimer) -> Result<syscall::TimeSpec> {
    let due = &timer_st.next_wake_time.it_value;
    if timer_st.clockid != CLOCK_PROCESS_CPUTIME_ID {
        return Ok(syscall::TimeSpec::from(due));
    }
    static CPUS: AtomicUsize = AtomicUsize::new(0);
    let mut cpus = CPUS.load(Ordering::Relaxed);
    if cpus == 0 {
        cpus = get_cpu_count()
            .ok()
            .flatten()
            .map_or(1, |n| usize::try_from(n).unwrap_or(1).max(1));
        CPUS.store(cpus, Ordering::Relaxed);
    }
    let mut cpu_now = timespec::default();
    Sys::clock_gettime(CLOCK_PROCESS_CPUTIME_ID, Out::from_mut(&mut cpu_now))?;
    let mut mono_now = timespec::default();
    Sys::clock_gettime(CLOCK_MONOTONIC, Out::from_mut(&mut mono_now))?;
    let left = (ns(due) - ns(&cpu_now)).max(0);
    let at = ns(&mono_now) + (left / cpus as i128).max(1_000_000);
    Ok(syscall::TimeSpec {
        tv_sec: (at / 1_000_000_000) as _,
        tv_nsec: (at % 1_000_000_000) as _,
    })
}

/// timer_getoverrun().
pub(crate) fn overrun(timerid: timer_t) -> Result<c_int> {
    let timers = TIMERS.lock();
    let timer_st = timers
        .get(&(timerid as usize))
        .ok_or(Errno(crate::header::errno::EINVAL))?;
    Ok(timer_st.overrun)
}

fn timer_request_wakeup(timer_st: &mut RlctTimer) -> Result<()> {
    event::queue_ctl(
        timer_st.eventfd.as_raw_fd(),
        timer_st.timerfd.as_raw_fd(),
        1,
        0,
    )?;
    let buf_to_write = kernel_deadline(timer_st)?;
    let bytes_written = timer_st.timerfd.write(&buf_to_write)?;
    if bytes_written < size_of::<timespec>() {
        return Err(Errno(EIO));
    }
    Ok(())
}
