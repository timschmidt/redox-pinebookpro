//! Exercise the driver's RK808 register accesses against an in-memory bus.
#![allow(dead_code, unused_imports)]
extern crate self as log;

#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! debug { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[path = "../src/rk808.rs"]
mod rk808;
#[path = "../src/time.rs"]
mod time;

mod dt {
    pub struct AlwaysOnLdo {
        pub num: u8,
        pub name: String,
        pub microvolts: Option<u32>,
    }
}

mod i2c {
    use std::cell::{Cell, RefCell};

    #[derive(Debug)]
    pub enum I2cError {
        Invalid(&'static str),
        Nak,
    }

    impl std::fmt::Display for I2cError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{self:?}")
        }
    }

    pub struct I2c {
        pub regs: RefCell<[u8; 128]>,
        pub writes: RefCell<Vec<(u8, u8)>>,
        pub ignore: Cell<Option<u8>>,
        pub fail_read: Cell<Option<u8>>,
        pub fail_write: Cell<Option<u8>>,
    }

    impl I2c {
        pub fn new() -> Self {
            Self {
                regs: RefCell::new([0; 128]),
                writes: RefCell::default(),
                ignore: Cell::default(),
                fail_read: Cell::default(),
                fail_write: Cell::default(),
            }
        }

        pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
            assert_eq!(addr, 0x1b);
            if self.fail_read.get() == Some(reg) {
                self.fail_read.set(None);
                return Err(I2cError::Nak);
            }
            Ok(self.regs.borrow()[reg as usize])
        }

        pub fn write_reg(&self, addr: u8, reg: u8, value: u8) -> Result<(), I2cError> {
            assert_eq!(addr, 0x1b);
            self.writes.borrow_mut().push((reg, value));
            if self.ignore.get() != Some(reg) {
                self.regs.borrow_mut()[reg as usize] = value;
            }
            // A lost acknowledgement does not imply a lost write.
            if self.fail_write.get() == Some(reg) {
                self.fail_write.set(None);
                return Err(I2cError::Nak);
            }
            Ok(())
        }

        pub fn read_regs(&self, _: u8, _: u8, _: &mut [u8]) -> Result<(), I2cError> {
            unreachable!()
        }

        pub fn write(&self, _: u8, _: &[u8]) -> Result<(), I2cError> {
            unreachable!()
        }
    }
}

use i2c::I2c;
use rk808::Rk808;

fn enable(bus: &I2c, num: u8, microvolts: Option<u32>) {
    let ldo = dt::AlwaysOnLdo {
        num,
        microvolts,
        name: "test".into(),
    };
    Rk808::new(0x1b).enable_always_on_ldos(bus, &[ldo]);
}

#[test]
fn ldo3_preserves_high_bits_and_skips_ambiguous_codes() {
    for uv in [2_100_000, 2_200_000, 2_300_000, 2_400_000, 2_500_001] {
        let bus = I2c::new();
        enable(&bus, 3, Some(uv));
        assert!(bus.writes.borrow().is_empty());
    }
    for (uv, code) in [
        (800_000, 0),
        (1_800_000, 10),
        (2_000_000, 12),
        (2_500_000, 15),
    ] {
        let bus = I2c::new();
        bus.regs.borrow_mut()[0x3f] = 0xb1;
        enable(&bus, 3, Some(uv));
        assert_eq!(*bus.writes.borrow(), [(0x3f, 0xb0 | code), (0x24, 4)]);
    }
}

#[test]
fn preserve_live_supplies_and_program_only_disabled_fixed_ldos() {
    for (num, uv, code) in [
        (1, 1_800_000, 0),
        (4, 3_000_000, 12),
        (5, 3_400_000, 16),
        (6, 1_500_000, 7),
        (7, 2_500_000, 17),
        (8, 3_000_000, 12),
    ] {
        let bus = I2c::new();
        let vsel = 0x3b + (num - 1) * 2;
        let enabled = 1 << (num - 1);
        bus.regs.borrow_mut()[vsel as usize] = 0xe1;
        enable(&bus, num, Some(uv));
        enable(&bus, num, Some(uv + 100_000));
        assert_eq!(*bus.writes.borrow(), [(vsel, 0xe0 | code), (0x24, enabled)]);
    }
}

#[test]
fn ldo_enable_requires_verified_selector() {
    for failure in 0..3 {
        let bus = I2c::new();
        match failure {
            0 => bus.fail_read.set(Some(0x3f)),
            1 => bus.ignore.set(Some(0x3f)),
            _ => bus.fail_write.set(Some(0x3f)),
        }
        enable(&bus, 3, Some(1_800_000));
        assert_eq!(bus.regs.borrow()[0x24], 0);
    }
    let bus = I2c::new();
    bus.regs.borrow_mut()[0x3f] = 14;
    enable(&bus, 3, None);
    assert!(bus.writes.borrow().is_empty());
}
