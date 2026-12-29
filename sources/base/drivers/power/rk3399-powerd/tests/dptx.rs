//! rustc --edition=2021 --test tests/dptx.rs -o /tmp/pbp-dptx && /tmp/pbp-dptx
#[path = "../src/dptx.rs"]
mod dptx;

extern crate self as common;
mod resume {
    use super::BUS;
    pub struct SuspendLock;
    pub struct SuspendGuard;
    impl SuspendLock {
        pub fn hold(&self) -> std::io::Result<SuspendGuard> {
            BUS.with_borrow_mut(|b| {
                if b.busy {
                    return Err(std::io::ErrorKind::ResourceBusy.into());
                }
                assert!(!b.held);
                b.held = true;
                Ok(SuspendGuard)
            })
        }
    }
    impl Drop for SuspendGuard {
        fn drop(&mut self) {
            BUS.with_borrow_mut(|b| {
                assert!(b.held);
                b.held = false;
            });
        }
    }
}
use dptx::Transmitter;
use std::cell::RefCell;
use std::collections::BTreeMap;

const PMU: usize = 0xff31_0000;
const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;
const VOP: usize = 0xff8f_0000;

#[derive(Default)]
struct Bus {
    busy: bool,
    held: bool,
    regs: BTreeMap<usize, u32>,
    writes: Vec<(usize, u32)>,
    stuck: Option<(usize, u32)>,
}

thread_local! {
    static BUS: RefCell<Bus> = RefCell::new(Bus::default());
}

mod mmio {
    use super::*;

    pub struct Mmio(usize, usize, bool);

    impl Mmio {
        pub fn map(base: usize, len: usize, writable: bool) -> Result<Self, String> {
            BUS.with_borrow(|b| assert!(b.held));
            assert!(matches!(base, PMU | CRU | GRF | VOP));
            assert_eq!(writable, base != PMU);
            Ok(Self(base, len, writable))
        }

        pub fn r32(&self, offset: usize) -> u32 {
            BUS.with_borrow(|b| assert!(b.held));
            assert!(offset < self.1 && offset % 4 == 0);
            read(self.0 + offset)
        }

        pub fn w32(&self, offset: usize, value: u32) {
            BUS.with_borrow(|b| assert!(b.held));
            assert!(self.2);
            let addr = self.0 + offset;
            if self.0 == VOP {
                assert!(matches!(offset, 0 | 8 | 0x14));
                BUS.with_borrow_mut(|bus| {
                    bus.writes.push((addr, value));
                    if offset != 0 {
                        bus.regs.insert(addr, value);
                    }
                });
                return;
            }
            let mut mask = value >> 16;
            assert_ne!(mask, 0);
            assert_eq!(value & 0xffff & !mask, 0);
            let old = self.r32(offset);
            BUS.with_borrow_mut(|bus| {
                bus.writes.push((addr, value));
                if let Some((stuck, bits)) = bus.stuck {
                    if stuck == addr {
                        mask &= !bits;
                    }
                }
                bus.regs.insert(addr, (old & !mask) | (value & mask));
            });
        }
    }
}

fn read(addr: usize) -> u32 {
    BUS.with_borrow(|bus| bus.regs.get(&addr).copied().unwrap_or(0))
}

fn prepare(pll: usize, fb: u32) {
    BUS.with_borrow_mut(|bus| {
        *bus = Bus::default();
        bus.regs.extend([
            (CRU + pll, fb),
            (CRU + pll + 4, 0x1103),
            (CRU + pll + 8, 1 << 31),
            (CRU + pll + 12, 0x108),
            (CRU + 0x1b8, 0xbeef),
            (CRU + 0x32c, 0xffff),
            (CRU + 0x374, 0xafff),
            (CRU + 0x43c, 0x50),
            (CRU + 0x450, 0x1000),
            (GRF + 0x6268, 0x4210),
        ]);
    });
}

#[test]
fn core_clock_reset_hpd_and_close_preserve_all_unowned_fields() {
    for (pll, fb, expected) in [(0x80, 100, 0x87), (0x60, 125, 0x49), (0xa0, 75, 5)] {
        prepare(pll, fb);
        let before = BUS.with_borrow(|b| b.regs.clone());
        let mut tx = Transmitter::open(8, &resume::SuspendLock).unwrap();
        assert_eq!(read(CRU + 0x1b8) & 0xdf, expected);
        assert_eq!(read(CRU + 0x32c), 0xeaf7);
        assert_eq!(read(CRU + 0x374), 0xaf47);
        // The USB Type-C PHY reset shares the register with APB and DPTX.
        assert_eq!(read(CRU + 0x450), 0x1000);
        assert_eq!(read(GRF + 0x6268), 0x4210);
        tx.hpd(true);
        tx.observe(Some(8));
        assert_eq!(read(GRF + 0x6268), 0x7210);
        tx.observe(Some(9));
        assert_eq!(tx.session, 0);
        assert_eq!(read(GRF + 0x6268), 0x6210);
        tx.observe(Some(8));
        assert_eq!(tx.session, 0);
        drop(tx);
        BUS.with_borrow(|b| {
            assert_eq!(b.regs, before);
            let reset: Vec<_> = b
                .writes
                .iter()
                .filter(|(addr, _)| *addr == CRU + 0x450)
                .map(|(_, v)| *v)
                .collect();
            assert_eq!(
                reset,
                [0x1000100, 0x4000400, 0x1000000, 0x4000000, 0x5000000]
            );
        });
    }
}

#[test]
fn powered_down_idle_or_transitioning_domains_block_register_writes() {
    for (reg, bit) in [(0x14, 24), (0x18, 24), (0x60, 11), (0x64, 11), (0x68, 11)] {
        prepare(0x80, 100);
        BUS.with_borrow_mut(|b| b.regs.insert(PMU + reg, 1 << bit));
        assert!(Transmitter::open(1, &resume::SuspendLock).is_err());
        BUS.with_borrow(|b| assert!(b.writes.is_empty()));
    }
}

#[test]
fn reject_unlocked_fractional_and_inexact_sources() {
    for (reg, value) in [(0, 74), (4, 0), (8, 0), (12, 8), (12, 0x100), (12, 0x109)] {
        prepare(0x80, 100);
        BUS.with_borrow_mut(|b| b.regs.insert(CRU + 0x80 + reg, value));
        assert!(Transmitter::open(1, &resume::SuspendLock).is_err());
        BUS.with_borrow(|b| assert!(b.writes.is_empty()));
    }
}

#[test]
fn failed_clock_readback_rolls_back() {
    prepare(0x80, 100);
    let before = BUS.with_borrow(|b| b.regs.clone());
    BUS.with_borrow_mut(|b| b.stuck = Some((CRU + 0x374, 1 << 7)));
    assert!(Transmitter::open(1, &resume::SuspendLock).is_err());
    BUS.with_borrow(|b| {
        assert_eq!(b.regs, before);
        assert!(b.writes.iter().all(|(addr, _)| *addr < GRF));
    });
}

fn panel() {
    prepare(0x80, 100);
    BUS.with_borrow_mut(|b| {
        b.regs.extend([
            (VOP + 4, 0x03080000),
            (VOP + 8, 0x4002),
            (VOP + 0x10, 0),
            (VOP + 0x14, 0x0a8f0101),
            (GRF + 0x6224, 0x0220),
            (VOP + 0x188, (2200 << 16) | 32),
            (VOP + 0x18c, (232 << 16) | 2152),
            (VOP + 0x190, (1125 << 16) | 5),
            (VOP + 0x194, (42 << 16) | 1122),
            (CRU + 0xc0, 99),
            (CRU + 0xc4, 0x1202),
            (CRU + 0xc8, 0x80000000),
            (CRU + 0xcc, 0x108),
            (CRU + 0x1c8, 3),
        ])
    });
}

#[test]
fn mirror_latches_only_dp_output_and_restores_it_on_drop_or_disconnect() {
    for detach in [false, true] {
        panel();
        let before = BUS.with_borrow(|b| b.regs.clone());
        let mut tx = Transmitter::open(2, &resume::SuspendLock).unwrap();
        assert!(!tx.describe().contains("htotal="));
        tx.inspect_panel().unwrap();
        assert!(tx
            .describe()
            .contains("htotal=2200\nvtotal=1125\npixel_khz=148500"));
        assert!(tx.mirror(3).is_err());
        tx.hpd(true);
        assert!(tx.mirror(4).is_err());
        tx.mirror(3).unwrap();
        assert!(tx.mirror(0).is_err());
        assert_eq!(read(VOP + 8), 0x4802);
        assert_eq!(read(VOP + 0x14), 0x0a830101);
        assert_eq!(read(GRF + 0x6224), 0x1220);
        if detach {
            tx.observe(None);
            assert_eq!(read(VOP + 8), 0x4002);
            assert_eq!(read(GRF + 0x6224), 0x220);
        }
        drop(tx);
        BUS.with_borrow(|b| {
            assert_eq!(b.regs, before);
            assert_eq!(b.writes.iter().filter(|w| **w == (VOP, 1)).count(), 2);
        });
    }
}

#[test]
fn fractional_panel_clock_and_unrelated_changes_survive_teardown() {
    panel();
    BUS.with_borrow_mut(|b| {
        b.regs
            .extend([(CRU + 0x1c8, 0x800), (CRU + 0x2ac, (1 << 16) | 4)])
    });
    let mut tx = Transmitter::open(1, &resume::SuspendLock).unwrap();
    tx.inspect_panel().unwrap();
    assert!(tx.describe().contains("pixel_khz=148500"));
    tx.hpd(true);
    tx.mirror(0).unwrap();
    BUS.with_borrow_mut(|b| {
        b.regs.extend([
            (VOP + 8, 0x4806),
            (VOP + 0x14, 0x0a800102),
            (GRF + 0x6224, 0x1222),
        ])
    });
    tx.hpd(false);
    assert_eq!(read(VOP + 8), 0x4006);
    assert_eq!(read(VOP + 0x14), 0x0a8f0102);
    assert_eq!(read(GRF + 0x6224), 0x222);
}

#[test]
fn inactive_unsafe_or_changed_panel_never_enables_the_display_route() {
    for (addr, value) in [
        (PMU + 0x18, 1 << 20),
        (CRU + 0x328, 1 << 13),
        (CRU + 0x370, 1 << 6),
        (VOP + 4, 0),
        (VOP + 8, 0),
        (VOP + 8, 0x404002),
        (VOP + 0x10, 1 << 10),
        (VOP + 0x10, 13),
        (VOP + 0x18c, 123),
        (CRU + 0xc4, 0),
        (CRU + 0xc8, 0),
        (CRU + 0x1c8, 0x800),
        (CRU + 0xc0, 4095),
    ] {
        panel();
        let mut tx = Transmitter::open(1, &resume::SuspendLock).unwrap();
        tx.hpd(true);
        tx.inspect_panel().unwrap();
        BUS.with_borrow_mut(|b| b.regs.insert(addr, value));
        assert!(tx.mirror(1).is_err());
        drop(tx);
        let mut tx = Transmitter::open(2, &resume::SuspendLock).unwrap();
        assert!(tx.inspect_panel().is_err());
        BUS.with_borrow(|b| assert!(b.writes.iter().all(|w| w.0 < VOP && w.0 != GRF + 0x6224)));
    }
}

#[test]
fn lease_requires_power_hold_through_the_last_register_write() {
    prepare(0x80, 100);
    BUS.with_borrow_mut(|b| b.busy = true);
    assert!(Transmitter::open(1, &resume::SuspendLock).is_err());
    BUS.with_borrow_mut(|b| {
        assert!(!b.held && b.writes.is_empty());
        b.busy = false;
    });
    let tx = Transmitter::open(1, &resume::SuspendLock).unwrap();
    BUS.with_borrow(|b| assert!(b.held));
    drop(tx);
    BUS.with_borrow(|b| assert!(!b.held));
}
