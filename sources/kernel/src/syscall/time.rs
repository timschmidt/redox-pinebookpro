use crate::{
    context,
    sync::CleanLockToken,
    syscall::{
        data::TimeSpec,
        error::*,
        flag::{CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME, CLOCK_THREAD_CPUTIME_ID},
    },
    time,
};

use super::usercopy::{UserSliceRo, UserSliceWo};

pub fn clock_gettime(clock: usize, buf: UserSliceWo, token: &mut CleanLockToken) -> Result<()> {
    let arch_time = match clock {
        CLOCK_REALTIME => time::realtime(token),
        CLOCK_MONOTONIC => time::monotonic(token),
        CLOCK_THREAD_CPUTIME_ID => {
            let now = time::monotonic(token);
            let current = context::current();
            let context = current.read(token.token());
            cpu_time(&context, now)
        }
        CLOCK_PROCESS_CPUTIME_ID => {
            let now = time::monotonic(token);
            let pid = context::current().read(token.token()).pid;
            let mut contexts = context::contexts(token.downgrade());
            let (contexts, mut token) = contexts.token_split();
            contexts
                .iter()
                .map(|context_ref| {
                    let context = context_ref.read(token.token());
                    if context.pid == pid {
                        cpu_time(&context, now)
                    } else {
                        0
                    }
                })
                .sum()
        }
        _ => return Err(Error::new(EINVAL)),
    };

    buf.copy_exactly(&TimeSpec::from_nanos(arch_time))
}

/// CPU time a context has used, including its current slice if it is running.
pub(crate) fn cpu_time(context: &context::Context, now: u128) -> u128 {
    let current_slice = if context.running {
        now.saturating_sub(context.switch_time)
    } else {
        0
    };
    context.active_cpu_time + current_slice
}

/// Nanosleep will sleep by switching the current context
pub fn nanosleep(
    req_buf: UserSliceRo,
    rem_buf_opt: Option<UserSliceWo>,
    token: &mut CleanLockToken,
) -> Result<()> {
    let req = unsafe { req_buf.read_exact::<TimeSpec>()? };

    if req.tv_sec < 0 || req.tv_nsec < 0 || req.tv_nsec >= time::NANOS_PER_SEC as i32 {
        return Err(Error::new(EINVAL));
    }

    let start = time::monotonic(token);
    let end = start + req.to_nanos();

    {
        let context_lock = context::current();
        let context = context_lock.upgradeable_read(token.token());

        if context.wait_interrupted() {
            return Err(Error::new(EINTR));
        }
        let mut context = context.upgrade();
        context.wake = Some(end);
        context.block("nanosleep");
    }

    // TODO: The previous wakeup reason was most likely signals, but is there any other possible
    // reason?
    context::switch(token);

    let was_interrupted = context::current()
        .write(token.token())
        .wake
        .take()
        .is_some();

    if let Some(rem_buf) = rem_buf_opt {
        let current = time::monotonic(token);

        rem_buf.copy_exactly(&if current < end {
            let diff = end - current;
            TimeSpec::from_nanos(diff)
        } else {
            TimeSpec::default()
        })?;
    }

    if was_interrupted {
        Err(Error::new(EINTR))
    } else {
        Ok(())
    }
}

pub fn sched_yield(token: &mut CleanLockToken) -> Result<()> {
    context::switch(token);
    // TODO: Do this check in userspace
    // AArch64 saves x0 in Sigcontrol when redirecting to a signal handler.
    // Its exception return path must install the syscall result first, or
    // sigreturn restores the syscall's old x0 over the successful result.
    #[cfg(not(target_arch = "aarch64"))]
    context::signal::signal_handler(token);
    Ok(())
}
