//! Physically mapped register windows.

use common::{MemoryType, PhysBorrowed, Prot};

const PAGE_SIZE: usize = 4096;

/// A physically mapped register window (device memory, 32-bit accesses).
pub struct Mmio {
    pages: PhysBorrowed,
    offset: usize,
    len: usize,
    phys: usize,
}

impl Mmio {
    /// Map `len` bytes of physical address space starting at `phys`.
    /// `phys` does not need to be page aligned.
    pub fn map(phys: usize, len: usize, writable: bool) -> Result<Self, String> {
        let page_base = phys & !(PAGE_SIZE - 1);
        let offset = phys - page_base;
        if phys % 4 != 0 || len < 4 {
            return Err(format!("invalid register window {phys:#x}+{len:#x}"));
        }
        let map_len = offset
            .checked_add(len)
            .and_then(|n| n.checked_next_multiple_of(PAGE_SIZE))
            .filter(|n| page_base.checked_add(*n).is_some())
            .ok_or("register window overflow")?;
        let prot = if writable { Prot::RW } else { Prot::RO };
        let pages = PhysBorrowed::map(page_base, map_len, prot, MemoryType::DeviceMemory)
            .map_err(|err| format!("failed to map {phys:#x}+{len:#x}: {err}"))?;
        Ok(Self {
            pages,
            offset,
            len,
            phys,
        })
    }

    #[inline]
    fn register(&self, off: usize) -> *mut u32 {
        assert!(
            off.is_multiple_of(4) && off <= self.len - 4,
            "MMIO access out of range: {off:#x} in window {:#x}+{:#x}",
            self.phys,
            self.len
        );
        self.pages
            .as_ptr()
            .cast::<u8>()
            .wrapping_add(self.offset + off)
            .cast()
    }

    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        unsafe { self.register(off).read_volatile() }
    }

    #[inline]
    pub fn w32(&self, off: usize, val: u32) {
        unsafe { self.register(off).write_volatile(val) }
    }
}

/// Rockchip GRF/CRU "hiword mask" write value: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}
