//! Physically mapped register windows.

use std::ptr;

const PAGE_SIZE: usize = 4096;

/// A physically mapped register window (device memory, 32-bit accesses).
pub struct Mmio {
    base: *mut u8,
    len: usize,
    phys: usize,
}

impl Mmio {
    /// Map `len` bytes of physical address space starting at `phys`.
    /// `phys` does not need to be page aligned.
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
            phys,
        })
    }

    #[inline]
    fn check(&self, off: usize) {
        assert!(
            off.is_multiple_of(4) && off + 4 <= self.len,
            "MMIO access out of range: {off:#x} in window {:#x}+{:#x}",
            self.phys,
            self.len
        );
    }

    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        self.check(off);
        unsafe { ptr::read_volatile(self.base.add(off) as *const u32) }
    }

    #[inline]
    pub fn w32(&self, off: usize, val: u32) {
        self.check(off);
        unsafe { ptr::write_volatile(self.base.add(off) as *mut u32, val) }
    }
}

/// Rockchip GRF/CRU "hiword mask" write value: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}
