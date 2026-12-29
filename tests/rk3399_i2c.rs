//! Run with rustc --edition=2021 --test tests/rk3399_i2c.rs -o /tmp/pbp-i2c && /tmp/pbp-i2c
//! Simulate a preemption while an operation is outstanding. The next
//! operation only completes on its second poll.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../sources/base/drivers/power/rk3399-powerd/src/i2c.rs"]
mod i2c;

mod mmio {
    use std::cell::Cell;
    use std::time::Duration;

    pub struct Mmio {
        con: Cell<u32>,
        polls: Cell<usize>,
        stalled: bool,
    }

    impl Mmio {
        pub fn map(base: usize, _: usize, _: bool) -> Result<Self, String> {
            Ok(Self {
                con: Cell::new(0),
                polls: Cell::new(0),
                stalled: base == 1,
            })
        }

        pub fn w32(&self, off: usize, value: u32) {
            if off == 0 {
                self.con.set(value);
            }
        }

        pub fn r32(&self, off: usize) -> u32 {
            match off {
                0 => self.con.get(),
                0x1c => {
                    let n = self.polls.get();
                    self.polls.set(n + 1);
                    match n {
                        0 | 2 => {
                            std::thread::sleep(Duration::from_millis(20));
                            0
                        }
                        _ if self.stalled => 0,
                        1 => 1 << 4, // START
                        3 => 1 << 3, // MBRF
                        5 => 1 << 5, // STOP
                        _ => 0,
                    }
                }
                0x200 => 0xab,
                _ => panic!("unexpected read {off:#x}"),
            }
        }
    }
}

#[test]
fn delayed_start_and_read_still_allow_stop() {
    let bus = i2c::I2c::new("delayed", 0).unwrap();
    assert_eq!(bus.read_reg(0x22, 0x3d), Ok(0xab));
}

#[test]
fn missing_start_still_times_out() {
    let bus = i2c::I2c::new("stalled", 1).unwrap();
    assert!(matches!(
        bus.read_reg(0x22, 0x3d),
        Err(i2c::I2cError::Timeout { state: "START", .. })
    ));
}
