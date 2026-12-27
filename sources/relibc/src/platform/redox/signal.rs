use super::{
    super::{Pal, PalSignal, types::*},
    Sys,
};
#[allow(deprecated)]
use crate::header::sys_time::{ITIMER_PROF, ITIMER_REAL, ITIMER_VIRTUAL, itimerval};
use crate::{
    error::{Errno, Result},
    header::{
        bits_sigset_t::sigset_t,
        errno::{EAGAIN, EINVAL},
        signal::{
            SIG_BLOCK, SIG_DFL, SIG_IGN, SIG_SETMASK, SIG_UNBLOCK, SIGEV_SIGNAL, SIGPROF,
            SIGVTALRM, SS_DISABLE, SS_ONSTACK, sigaction, sigevent, siginfo_t, sigval, stack_t,
            ucontext_t,
        },
        time::{CLOCK_PROCESS_CPUTIME_ID, itimerspec, timespec},
        unistd::alarm::real_timer,
    },
    sync::Mutex,
};
use core::mem::offset_of;
use redox_protocols::protocol::ProcKillTarget;
use redox_rt::signal::{
    PosixStackt, SigStack, Sigaction, SigactionFlags, SigactionKind, Sigaltstack, SignalHandler,
};

const _: () = {
    #[track_caller]
    const fn assert_eq(a: usize, b: usize) {
        if a != b {
            panic!("compile-time struct verification failed");
        }
    }
    assert_eq(offset_of!(ucontext_t, uc_link), offset_of!(SigStack, link));
    assert_eq(
        offset_of!(ucontext_t, uc_stack),
        offset_of!(SigStack, old_stack),
    );
    assert_eq(
        offset_of!(ucontext_t, uc_sigmask),
        offset_of!(SigStack, old_mask),
    );
    assert_eq(
        offset_of!(ucontext_t, uc_mcontext),
        offset_of!(SigStack, regs),
    );
};

impl PalSignal for Sys {
    #[allow(deprecated)]
    fn getitimer(which: c_int, out: &mut itimerval) -> Result<()> {
        check_itimer(which)?;
        *out = match itimer(which, false) {
            Some(timer) => to_itimerval(&Sys::timer_gettime(timer)?),
            None => itimerval::default(),
        };
        Ok(())
    }

    fn kill(pid: pid_t, sig: c_int) -> Result<()> {
        redox_rt::sys::posix_kill(ProcKillTarget::from_raw(pid as usize), sig as usize)?;
        Ok(())
    }
    fn sigqueue(pid: pid_t, sig: c_int, val: sigval) -> Result<()> {
        Ok(redox_rt::sys::posix_sigqueue(
            pid as usize,
            sig as usize,
            unsafe { val.sival_ptr } as usize,
        )?)
    }

    fn killpg(pgrp: pid_t, sig: c_int) -> Result<()> {
        if pgrp == 1 {
            return Err(Errno(EINVAL));
        }
        Self::kill(-pgrp, sig)
    }

    fn raise(sig: c_int) -> Result<()> {
        // TODO: Bypass kernel?
        unsafe { Self::rlct_kill(Self::current_os_tid(), sig as _) }
    }

    #[allow(deprecated)]
    fn setitimer(which: c_int, new: &itimerval, old: Option<&mut itimerval>) -> Result<()> {
        check_itimer(which)?;
        let valid = |t: &crate::header::sys_select::timeval| {
            t.tv_sec >= 0 && (0..1_000_000).contains(&t.tv_usec)
        };
        if !valid(&new.it_value) || !valid(&new.it_interval) {
            return Err(Errno(EINVAL));
        }
        let usec = |t: &crate::header::sys_select::timeval| timespec {
            tv_sec: t.tv_sec,
            tv_nsec: (t.tv_usec * 1000) as _,
        };
        let spec = itimerspec {
            it_interval: usec(&new.it_interval),
            it_value: usec(&new.it_value),
        };
        // Disarming needs no timer: only create one to arm it.
        let disarm = spec.it_value.tv_sec == 0 && spec.it_value.tv_nsec == 0;
        let timer = itimer(which, !disarm);
        if let Some(old) = old {
            *old = match timer {
                Some(timer) => to_itimerval(&Sys::timer_gettime(timer)?),
                None => itimerval::default(),
            };
        }
        match timer {
            Some(timer) => Sys::timer_settime(timer, 0, &spec, None),
            None if disarm => Ok(()),
            None => Err(Errno(EAGAIN)),
        }
    }

    fn sigaction(
        sig: c_int,
        c_act: Option<&sigaction>,
        c_oact: Option<&mut sigaction>,
    ) -> Result<(), Errno> {
        let sig = u8::try_from(sig).map_err(|_| syscall::Error::new(syscall::EINVAL))?;

        let new_action = c_act.map(|c_act| {
            let handler = c_act.sa_handler.map_or(0, |f| f as usize);

            let kind = if handler == SIG_DFL {
                SigactionKind::Default
            } else if handler == SIG_IGN {
                SigactionKind::Ignore
            } else {
                SigactionKind::Handled {
                    handler: if c_act.sa_flags & crate::header::signal::SA_SIGINFO as c_int != 0 {
                        SignalHandler {
                            sigaction: unsafe {
                                core::mem::transmute::<
                                    core::option::Option<extern "C" fn(i32)>,
                                    core::option::Option<
                                        unsafe extern "C" fn(i32, *const (), *mut ()),
                                    >,
                                >(c_act.sa_handler)
                            },
                        }
                    } else {
                        SignalHandler {
                            handler: c_act.sa_handler,
                        }
                    },
                }
            };

            Sigaction {
                kind,
                mask: c_act.sa_mask,
                flags: SigactionFlags::from_bits_retain(c_act.sa_flags as u32),
            }
        });
        let mut old_action = c_oact.as_ref().map(|_| Sigaction::default());

        redox_rt::signal::sigaction(sig, new_action.as_ref(), old_action.as_mut())?;

        if let (Some(c_oact), Some(old_action)) = (c_oact, old_action) {
            *c_oact = match old_action.kind {
                SigactionKind::Ignore => sigaction {
                    sa_handler: unsafe {
                        core::mem::transmute::<usize, core::option::Option<extern "C" fn(i32)>>(
                            SIG_IGN,
                        )
                    },
                    sa_flags: 0,
                    sa_restorer: None,
                    sa_mask: 0,
                },
                SigactionKind::Default => sigaction {
                    sa_handler: unsafe {
                        core::mem::transmute::<usize, core::option::Option<extern "C" fn(i32)>>(
                            SIG_DFL,
                        )
                    },
                    sa_flags: 0,
                    sa_restorer: None,
                    sa_mask: 0,
                },
                SigactionKind::Handled { handler } => sigaction {
                    sa_handler: if old_action.flags.contains(SigactionFlags::SIGINFO) {
                        unsafe {
                            core::mem::transmute::<
                                core::option::Option<unsafe extern "C" fn(i32, *const (), *mut ())>,
                                core::option::Option<extern "C" fn(i32)>,
                            >(handler.sigaction)
                        }
                    } else {
                        unsafe { handler.handler }
                    },
                    sa_restorer: None,
                    sa_flags: old_action.flags.bits() as c_int,
                    sa_mask: old_action.mask,
                },
            };
        }
        Ok(())
    }

    unsafe fn sigaltstack(
        new_c: Option<&stack_t>,
        old_c: Option<&mut stack_t>,
    ) -> Result<(), Errno> {
        let new = new_c
            .map(|c_stack| {
                let flags = usize::try_from(c_stack.ss_flags).map_err(|_| Errno(EINVAL))?;
                if flags != flags & (SS_DISABLE | SS_ONSTACK) {
                    return Err(Errno(EINVAL));
                }

                Ok(if flags & SS_DISABLE == SS_DISABLE {
                    Sigaltstack::Disabled
                } else {
                    Sigaltstack::Enabled {
                        onstack: false,
                        base: c_stack.ss_sp.cast(),
                        size: c_stack.ss_size,
                    }
                })
            })
            .transpose()?;

        let mut old = old_c.as_ref().map(|_| Sigaltstack::default());
        (unsafe { redox_rt::signal::sigaltstack(new.as_ref(), old.as_mut()) })?;

        if let (Some(old_c_stack), Some(old)) = (old_c, old) {
            let c_stack = PosixStackt::from(old);
            *old_c_stack = stack_t {
                ss_sp: c_stack.sp.cast(),
                ss_size: c_stack.size,
                ss_flags: c_stack.flags,
            };
        }
        Ok(())
    }

    fn sigpending(set: &mut sigset_t) -> Result<(), Errno> {
        *set = redox_rt::signal::currently_pending_blocked();
        Ok(())
    }

    fn sigprocmask(
        how: c_int,
        set: Option<&sigset_t>,
        oset: Option<&mut sigset_t>,
    ) -> Result<(), Errno> {
        match how {
            _ if set.is_none() => {
                if let Some(oset) = oset {
                    *oset = redox_rt::signal::get_sigmask()?;
                }
            }
            SIG_SETMASK => redox_rt::signal::set_sigmask(set.copied(), oset)?,
            SIG_BLOCK => redox_rt::signal::or_sigmask(set.copied(), oset)?,
            SIG_UNBLOCK => redox_rt::signal::andn_sigmask(set.copied(), oset)?,

            _ => return Err(Errno(EINVAL)),
        }
        Ok(())
    }

    fn sigsuspend(mask: &sigset_t) -> Errno {
        match redox_rt::signal::await_signal_async(!*mask) {
            Ok(_) => unreachable!(),
            Err(err) => err.into(),
        }
    }

    fn sigtimedwait(
        set: &sigset_t,
        info_out: Option<&mut siginfo_t>,
        timeout: Option<&timespec>,
    ) -> Result<c_int, Errno> {
        // TODO: deadline-based API
        let timeout = timeout.map(|timeout| syscall::TimeSpec {
            tv_sec: timeout.tv_sec,
            tv_nsec: timeout.tv_nsec as _,
        });
        let info = redox_rt::signal::await_signal_sync(*set, timeout.as_ref())?.into();
        if let Some(out) = info_out {
            *out = info;
        }
        Ok(info.si_signo)
    }
}

#[allow(deprecated)]
fn check_itimer(which: c_int) -> Result<()> {
    match which {
        ITIMER_REAL | ITIMER_VIRTUAL | ITIMER_PROF => Ok(()),
        _ => Err(Errno(EINVAL)),
    }
}

/// The POSIX timers (as addresses) behind ITIMER_VIRTUAL and ITIMER_PROF,
/// created on first arming. Both count the process CPU time: the kernel
/// does not tell user time from system time, so ITIMER_VIRTUAL also
/// counts time in syscalls.
static CPU_ITIMERS: Mutex<[Option<usize>; 2]> = Mutex::new([None, None]);

/// The timer of an interval timer, created if `create` (ITIMER_REAL is
/// alarm()'s).
#[allow(deprecated)]
fn itimer(which: c_int, create: bool) -> Option<timer_t> {
    let (slot, signal) = match which {
        ITIMER_VIRTUAL => (0, SIGVTALRM),
        ITIMER_PROF => (1, SIGPROF),
        _ => return real_timer(create),
    };
    let mut timers = CPU_ITIMERS.lock();
    if timers[slot].is_none() && create {
        let mut evp = unsafe { core::mem::zeroed::<sigevent>() };
        evp.sigev_notify = SIGEV_SIGNAL;
        evp.sigev_signo = signal as c_int;
        timers[slot] = Sys::timer_create(CLOCK_PROCESS_CPUTIME_ID, &evp)
            .ok()
            .map(|timer| timer.addr());
    }
    timers[slot].map(core::ptr::without_provenance_mut)
}

/// An interval timer's state as `itimerval`, rounding the time left up to a
/// whole microsecond: an armed timer never reads as zero (disarmed).
#[allow(deprecated)]
fn to_itimerval(spec: &itimerspec) -> itimerval {
    let tv = |t: &timespec| {
        let (mut sec, mut usec) = (t.tv_sec, (t.tv_nsec as i64 + 999) / 1000);
        if usec >= 1_000_000 {
            sec += 1;
            usec -= 1_000_000;
        }
        crate::header::sys_select::timeval {
            tv_sec: sec,
            tv_usec: usec as _,
        }
    };
    itimerval {
        it_interval: tv(&spec.it_interval),
        it_value: tv(&spec.it_value),
    }
}
