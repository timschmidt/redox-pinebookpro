//! Standalone test of register window ownership without physical I/O.
use std::cell::{Cell, UnsafeCell};
use std::panic::{catch_unwind, AssertUnwindSafe};

#[path = "../src/io/mmio_region.rs"]
mod mmio_region;
use mmio_region::MmioRegion;

const PAGE_SIZE: usize = 4096;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prot {
    RO,
    RW,
}
enum MemoryType {
    DeviceMemory,
}
struct PhysBorrowed(Vec<UnsafeCell<u32>>);
thread_local! {
    static MAP: Cell<Option<(usize, usize, Prot)>> = const { Cell::new(None) };
    static UNMAPS: Cell<usize> = const { Cell::new(0) };
}
impl PhysBorrowed {
    fn map(base: usize, len: usize, prot: Prot, _: MemoryType) -> Result<Self, &'static str> {
        MAP.set(Some((base, len, prot)));
        Ok(Self((0..len / 4).map(|_| UnsafeCell::new(0)).collect()))
    }
    fn as_ptr(&self) -> *mut () {
        self.0.as_ptr().cast_mut().cast()
    }
}
impl Drop for PhysBorrowed {
    fn drop(&mut self) {
        UNMAPS.set(UNMAPS.get() + 1);
    }
}

#[test]
fn two_pages_for_seven_bytes_and_one_unmap() {
    let regs = MmioRegion::map(0x1ffc, 7, true).unwrap();
    assert_eq!(MAP.get(), Some((0x1000, 8192, Prot::RW)));
    regs.w32(0, 0x12345678);
    regs.w16(4, 0xcafe);
    regs.w8(6, 0x99);
    assert_eq!(regs.r32(0), 0x12345678);
    assert_eq!(regs.r16(4), 0xcafe);
    assert_eq!(regs.r8(6), 0x99);
    assert!(catch_unwind(AssertUnwindSafe(|| regs.r32(2))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| regs.w16(3, 1))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| regs.r8(7))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| regs.r32(4))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| regs.w32(usize::MAX - 3, 0))).is_err());
    assert_eq!(UNMAPS.get(), 0);
    drop(regs);
    assert_eq!(UNMAPS.get(), 1);
}

#[test]
fn read_only_region_and_short_tail() {
    let regs = MmioRegion::map(0x3000, 1, false).unwrap();
    assert_eq!(MAP.get(), Some((0x3000, 4096, Prot::RO)));
    assert_eq!(regs.r8(0), 0);
    assert!(catch_unwind(AssertUnwindSafe(|| regs.w8(0, 1))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| regs.r16(0))).is_err());
    assert_eq!(regs.r8(0), 0);
}

#[test]
fn invalid_windows_are_rejected_before_mapping() {
    for (base, len) in [
        (0x1001, 4),
        (0x1000, 0),
        (0x1000, usize::MAX),
        (0x1004, usize::MAX),
        (usize::MAX - 3, 4),
    ] {
        assert!(MmioRegion::map(base, len, true).is_err());
    }
    assert_eq!(MAP.get(), None);
    assert_eq!(UNMAPS.get(), 0);
}
