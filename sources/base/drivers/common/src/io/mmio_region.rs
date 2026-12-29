//! Device registers addressed by byte offset within an owned mapping.

use crate::{MemoryType, PhysBorrowed, Prot, PAGE_SIZE};

/// An aligned register window. Only the requested range is accessible,
/// even when the mapping includes parts of neighboring pages.
pub struct MmioRegion {
    pages: PhysBorrowed,
    offset: usize,
    len: usize,
    writable: bool,
}

// SAFETY: mappings are process-wide. Ownership can move between
// threads, but the raw pointer in PhysBorrowed keeps this type !Sync.
unsafe impl Send for MmioRegion {}

impl MmioRegion {
    /// Map a word-aligned range as device memory. The physical base
    /// need not be page aligned. Dropping the window releases its pages.
    pub fn map(phys: usize, len: usize, writable: bool) -> Result<Self, String> {
        if !phys.is_multiple_of(4) || len == 0 {
            return Err(format!("invalid register window {phys:#x}+{len:#x}"));
        }
        let base = phys & !(PAGE_SIZE - 1);
        let offset = phys - base;
        let span = offset
            .checked_add(len)
            .and_then(|n| n.checked_next_multiple_of(PAGE_SIZE))
            .filter(|n| base.checked_add(*n).is_some())
            .ok_or("register window overflow")?;
        let prot = if writable { Prot::RW } else { Prot::RO };
        let pages = PhysBorrowed::map(base, span, prot, MemoryType::DeviceMemory)
            .map_err(|err| format!("failed to map {phys:#x}+{len:#x}: {err}"))?;
        Ok(Self {
            pages,
            offset,
            len,
            writable,
        })
    }

    #[inline]
    fn register<T>(&self, off: usize, write: bool) -> *mut T {
        assert!(!write || self.writable, "read-only MMIO window");
        assert!(
            off.is_multiple_of(align_of::<T>())
                && off
                    .checked_add(size_of::<T>())
                    .is_some_and(|end| end <= self.len),
            "invalid MMIO offset {off:#x} in window of {:#x} bytes",
            self.len
        );
        self.pages
            .as_ptr()
            .cast::<u8>()
            .wrapping_add(self.offset + off)
            .cast()
    }

    // SAFETY: register checks bounds, alignment and direction. Only
    // integer types of at most four bytes are used for volatile access.
    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        unsafe { self.register::<u32>(off, false).read_volatile() }
    }

    #[inline]
    pub fn w32(&self, off: usize, value: u32) {
        unsafe { self.register::<u32>(off, true).write_volatile(value) }
    }

    #[inline]
    pub fn r16(&self, off: usize) -> u16 {
        unsafe { self.register::<u16>(off, false).read_volatile() }
    }

    #[inline]
    pub fn w16(&self, off: usize, value: u16) {
        unsafe { self.register::<u16>(off, true).write_volatile(value) }
    }

    #[inline]
    pub fn r8(&self, off: usize) -> u8 {
        unsafe { self.register::<u8>(off, false).read_volatile() }
    }

    #[inline]
    pub fn w8(&self, off: usize, value: u8) {
        unsafe { self.register::<u8>(off, true).write_volatile(value) }
    }
}
