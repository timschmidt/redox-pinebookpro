//! rustc --edition=2021 --test tests/dptx.rs -o /tmp/pbp-dptx && /tmp/pbp-dptx
#[path = "../src/dptx.rs"]
mod dptx;

use dptx::Transmitter;
use std::cell::RefCell;
use std::collections::BTreeMap;

const PMU: usize = 0xff31_0000;
const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;

#[derive(Default)]
struct Bus {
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
            assert!(matches!(base, PMU | CRU | GRF));
            assert_eq!(writable, base != PMU);
            Ok(Self(base, len, writable))
        }

        pub fn r32(&self, offset: usize) -> u32 {
            assert!(offset < self.1 && offset % 4 == 0);
            read(self.0 + offset)
        }

        pub fn w32(&self, offset: usize, value: u32) {
            assert!(self.2);
            let addr = self.0 + offset;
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
        let mut tx = Transmitter::open(8).unwrap();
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
        assert!(Transmitter::open(1).is_err());
        BUS.with_borrow(|b| assert!(b.writes.is_empty()));
    }
}

#[test]
fn reject_unlocked_fractional_and_inexact_sources() {
    for (reg, value) in [(0, 74), (4, 0), (8, 0), (12, 8), (12, 0x100), (12, 0x109)] {
        prepare(0x80, 100);
        BUS.with_borrow_mut(|b| b.regs.insert(CRU + 0x80 + reg, value));
        assert!(Transmitter::open(1).is_err());
        BUS.with_borrow(|b| assert!(b.writes.is_empty()));
    }
}

#[test]
fn failed_clock_readback_rolls_back() {
    prepare(0x80, 100);
    let before = BUS.with_borrow(|b| b.regs.clone());
    BUS.with_borrow_mut(|b| b.stuck = Some((CRU + 0x374, 1 << 7)));
    assert!(Transmitter::open(1).is_err());
    BUS.with_borrow(|b| {
        assert_eq!(b.regs, before);
        assert!(b.writes.iter().all(|(addr, _)| *addr < GRF));
    });
}
