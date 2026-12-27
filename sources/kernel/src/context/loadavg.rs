//! Load averages: the number of runnable contexts (queued, or on a CPU), as
//! exponentially decaying averages over 1, 5 and 15 minutes, sampled every
//! 5 seconds, in the fixed-point arithmetic Linux uses.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use alloc::{format, vec::Vec};

use crate::{
    cpu_stats::CpuState, percpu::all_percpu_blocks, sync::CleanLockToken, syscall::error::Result,
};

const FSHIFT: u32 = 11;
const FIXED_1: u64 = 1 << FSHIFT;
/// e^(-5/60), e^(-5/300) and e^(-5/900) in fixed point.
const EXP: [u64; 3] = [1884, 2014, 2037];
const INTERVAL_NS: u128 = 5_000_000_000;

static AVERAGES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// When the next sample is due (monotonic nanoseconds); 0 before the first.
static NEXT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static RUNNABLE: AtomicUsize = AtomicUsize::new(0);

/// Called from the bootstrap CPU's timer interrupt; samples every 5 seconds.
pub fn sample(token: &mut CleanLockToken) {
    let now = crate::time::monotonic(token);
    let next = u128::from(NEXT_SAMPLE.load(Ordering::Relaxed));
    if now < next {
        return;
    }
    NEXT_SAMPLE.store((now + INTERVAL_NS) as u64, Ordering::Relaxed);
    if next == 0 {
        return;
    }

    let mut runnable = 0;
    for percpu in all_percpu_blocks() {
        // An interrupt handler must not wait for a lock: a run queue that
        // is busy at this instant is left out of this one sample.
        if let Some(run_queue) = percpu.switch_internals.run_queue.try_lock() {
            runnable += run_queue.queue.len();
        }
        if percpu.stats.get_state() as u8 != CpuState::Idle as u8 {
            runnable += 1;
        }
    }
    RUNNABLE.store(runnable, Ordering::Relaxed);

    let active = runnable as u64 * FIXED_1;
    for (average, exp) in AVERAGES.iter().zip(EXP) {
        let load = average.load(Ordering::Relaxed);
        let mut new = load * exp + active * (FIXED_1 - exp);
        // Linux's calc_load rounds up while the load rises.
        if active >= load {
            new += FIXED_1 - 1;
        }
        average.store(new / FIXED_1, Ordering::Relaxed);
    }
}

/// The 1, 5 and 15 minute averages in hundredths.
pub fn averages_centi() -> [u64; 3] {
    core::array::from_fn(|i| {
        let load = AVERAGES[i].load(Ordering::Relaxed) + FIXED_1 / 200;
        (load >> FSHIFT) * 100 + (((load & (FIXED_1 - 1)) * 100) >> FSHIFT)
    })
}

/// /scheme/sys/loadavg, in /proc/loadavg's format: the three averages, then
/// runnable/all contexts (the last field, the last process ID, is left out).
pub fn resource(token: &mut CleanLockToken) -> Result<Vec<u8>> {
    let [one, five, fifteen] = averages_centi();
    let alive = super::contexts(token.downgrade()).len();
    Ok(format!(
        "{}.{:02} {}.{:02} {}.{:02} {}/{}\n",
        one / 100,
        one % 100,
        five / 100,
        five % 100,
        fifteen / 100,
        fifteen % 100,
        RUNNABLE.load(Ordering::Relaxed),
        alive,
    )
    .into_bytes())
}
