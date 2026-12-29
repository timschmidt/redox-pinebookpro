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

fn running_board() -> I2c {
    let bus = I2c::new();
    {
        let mut regs = bus.regs.borrow_mut();
        regs[0x23] = 0x6f;
        regs[0x24] = 0xff;
        regs[0x25] = 0xff;
        regs[0x26] = 0xff;
        for (reg, code) in [
            (0x2f, 0x14),
            (0x33, 0x15),
            (0x38, 0),
            (0x3b, 0x13),
            (0x3d, 0x13), // unused
            (0x3f, 0x1a),
            (0x41, 12),
            (0x43, 12),
            (0x45, 7),
            (0x47, 10),
            (0x49, 12),
        ] {
            regs[reg] = code;
            regs[reg + 1] = 0xa1;
        }
    }
    bus
}

#[test]
fn sleep_matches_enabled_outputs_and_only_changes_sleep_registers() {
    let bus = running_board();
    let old = *bus.regs.borrow();
    {
        let _guard = Rk808::new(0x1b).prepare_suspend(&bus, false).unwrap();
        assert_eq!(
            *bus.writes.borrow(),
            [
                (0x30, 0x94),
                (0x34, 0x95),
                (0x39, 0xa0),
                (0x40, 0xaa),
                (0x42, 0xac),
                (0x44, 0xac),
                (0x46, 0xa7),
                (0x48, 0xaa),
                (0x4a, 0xac),
                (0x25, 0x90),
                (0x26, 3),
            ]
        );
    }
    assert_eq!(*bus.regs.borrow(), old);
    let writes = bus.writes.borrow();
    assert_eq!(writes.len(), 22);
    for i in 0..11 {
        let reg = writes[i].0;
        assert_eq!(writes[21 - i], (reg, old[reg as usize]));
    }
}

#[test]
fn rails_off_is_temporary_and_never_sets_unused_ldos() {
    let bus = running_board();
    let old = *bus.regs.borrow();
    let mut guard = Rk808::new(0x1b).prepare_suspend(&bus, true).unwrap();
    assert_eq!(
        *bus.writes.borrow(),
        [
            (0x39, 0xa0),
            (0x40, 0xaa),
            (0x42, 0xac),
            (0x46, 0xa7),
            (0x4a, 0xac),
            (0x25, 0xf3),
            (0x26, 0x53),
        ]
    );
    guard.restore().unwrap();
    assert_eq!(*bus.regs.borrow(), old);
    drop(guard);
    assert_eq!(bus.writes.borrow().len(), 14);
}

#[test]
fn no_writes_before_all_sleep_settings_are_known() {
    let bus = running_board();
    bus.fail_read.set(Some(0x26));
    assert!(Rk808::new(0x1b).prepare_suspend(&bus, false).is_err());
    bus.regs.borrow_mut()[0x3f] = 14;
    assert!(Rk808::new(0x1b).prepare_suspend(&bus, false).is_err());
    assert!(bus.writes.borrow().is_empty());
    // Disabled rails are not touched or validated.
    bus.regs.borrow_mut()[0x24] &= !4;
    let _guard = Rk808::new(0x1b).prepare_suspend(&bus, false).unwrap();
    assert_eq!(bus.regs.borrow()[0x26], 7);
    assert!(!bus.writes.borrow().iter().any(|w| w.0 == 0x40));
}

#[test]
fn lost_ack_and_ignored_sleep_writes_unwind_every_touched_register() {
    for off in [false, true] {
        let reference = running_board();
        let _guard = Rk808::new(0x1b).prepare_suspend(&reference, off).unwrap();
        for &(reg, _) in reference.writes.borrow().iter() {
            for lost_ack in [false, true] {
                let bus = running_board();
                let old = *bus.regs.borrow();
                if lost_ack {
                    bus.fail_write.set(Some(reg));
                } else {
                    bus.ignore.set(Some(reg));
                }
                assert!(Rk808::new(0x1b).prepare_suspend(&bus, off).is_err());
                assert_eq!(*bus.regs.borrow(), old);
            }
            let bus = running_board();
            let old = *bus.regs.borrow();
            let mut guard = Rk808::new(0x1b).prepare_suspend(&bus, off).unwrap();
            bus.ignore.set(Some(reg));
            assert!(guard.restore().is_err());
            let count = bus.writes.borrow().len();
            drop(guard);
            assert_eq!(bus.writes.borrow().len(), count);
            let mut actual = *bus.regs.borrow();
            assert_ne!(actual[reg as usize], old[reg as usize]);
            actual[reg as usize] = old[reg as usize];
            assert_eq!(actual, old);
        }
    }
}

#[test]
fn unchanged_settings_are_read_only() {
    let bus = running_board();
    let _guard = Rk808::new(0x1b).prepare_suspend(&bus, false).unwrap();
    bus.writes.borrow_mut().clear();
    drop(Rk808::new(0x1b).prepare_suspend(&bus, false).unwrap());
    assert!(bus.writes.borrow().is_empty());
}
