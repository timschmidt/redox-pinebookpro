//! MMIO and timing helpers (copied from rk3399-wifid).

use std::time::Duration;
use std::{ptr, thread};

const PAGE_SIZE: usize = 4096;

/// A physically mapped register window.
///
/// All accesses are volatile and bounds checked. The window is mapped as
/// device memory (nGnRE on aarch64), so accesses are neither merged nor
/// reordered with respect to each other.
pub struct Mmio {
    base: *mut u8,
    len: usize,
}

// SAFETY: the mapping is process-wide device memory; owners serialize
// access (the controller lives behind a mutex).
unsafe impl Send for Mmio {}

impl Mmio {
    /// Map `len` bytes of physical address space starting at `phys`.
    ///
    /// `phys` does not need to be page aligned; the mapping is extended to
    /// page boundaries internally.
    pub fn map(phys: usize, len: usize, writable: bool) -> Result<Self, String> {
        let page_base = phys & !(PAGE_SIZE - 1);
        let offset = phys - page_base;
        let map_len = (offset + len).next_multiple_of(PAGE_SIZE);
        let prot = if writable {
            common::Prot::RW
        } else {
            common::Prot::RO
        };
        let virt =
            unsafe { common::physmap(page_base, map_len, prot, common::MemoryType::DeviceMemory) }
                .map_err(|err| format!("failed to map {phys:#x}+{len:#x}: {err}"))?;
        Ok(Self {
            base: unsafe { (virt as *mut u8).add(offset) },
            len,
        })
    }

    #[inline]
    fn check(&self, off: usize, size: usize) {
        assert!(
            off.is_multiple_of(size) && off + size <= self.len,
            "MMIO access out of range: {off:#x} (size {size}) in window of {:#x}",
            self.len
        );
    }

    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        self.check(off, 4);
        unsafe { ptr::read_volatile(self.base.add(off) as *const u32) }
    }

    #[inline]
    pub fn w32(&self, off: usize, val: u32) {
        self.check(off, 4);
        unsafe { ptr::write_volatile(self.base.add(off) as *mut u32, val) }
    }
}

/// Sleep for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

/// Write-mask helper for Rockchip GRF/CRU registers: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}
