//! MMIO and timing helpers.

use std::time::{Duration, Instant};
use std::thread;

pub use common::io::MmioRegion as Mmio;

/// Sleep for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

/// Poll `cond` until it returns true or `timeout` elapses.
///
/// The condition is always evaluated once more after the deadline, so a
/// descheduled thread does not cause a spurious timeout.
pub fn poll_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    let mut spins: u32 = 0;
    loop {
        if cond() {
            return true;
        }
        if start.elapsed() > timeout {
            return cond();
        }
        spins = spins.wrapping_add(1);
        if spins.is_multiple_of(1024) {
            thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
}

/// Simple deadline helper for loops that do more than just poll a condition.
pub struct Deadline {
    start: Instant,
    timeout: Duration,
}

impl Deadline {
    pub fn new(timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            timeout,
        }
    }

    pub fn expired(&self) -> bool {
        self.start.elapsed() > self.timeout
    }
}

/// Write-mask helper for Rockchip GRF/CRU registers: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}
