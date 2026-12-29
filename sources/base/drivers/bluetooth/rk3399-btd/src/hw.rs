//! MMIO and timing helpers.

use std::time::Duration;
use std::thread;

pub use common::io::MmioRegion as Mmio;

/// Sleep for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

/// Write-mask helper for Rockchip GRF/CRU registers: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}
