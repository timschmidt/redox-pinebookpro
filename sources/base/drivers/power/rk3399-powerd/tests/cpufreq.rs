//! Run with rustc --edition=2021 --test tests/cpufreq.rs -o /tmp/pbp-freq && /tmp/pbp-freq
//! Exercise the actual PLL and regulator ordering with fake register banks.
#![allow(dead_code, unused_imports)]

extern crate self as libredox;
extern crate self as log;

#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
pub use info as debug;
pub use info as error;
pub use info as warn;

// With no load samples, update applies the requested thermal cap immediately.
pub mod flag {
    pub const O_CLOEXEC: usize = 0;
    pub const O_DIRECTORY: usize = 0;
    pub const O_RDONLY: usize = 0;
}
pub struct Fd;
impl Fd {
    pub fn open(_: &str, _: usize, _: usize) -> Result<Self, &'static str> {
        Err("no sys")
    }
    pub fn openat(&self, _: &str, _: usize, _: usize) -> Result<Self, ()> {
        unreachable!()
    }
    pub fn read(&self, _: &mut [u8]) -> Result<usize, ()> {
        unreachable!()
    }
}

mod mmio {
    use std::cell::Cell;
    pub struct Mmio(Vec<Cell<u32>>);
    pub fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
        ((mask << 16) | (val & mask)) << shift
    }
    impl Mmio {
        pub fn map(_: usize, size: usize, _: bool) -> Result<Self, String> {
            let regs = vec![Cell::new(0); size / 4];
            for base in [0, 0x20 / 4] {
                regs[base].set(50);
                regs[base + 1].set(0x1201);
                regs[base + 2].set(1 << 31);
                regs[base + 3].set(1 << 8);
            }
            Ok(Self(regs))
        }
        pub fn r32(&self, off: usize) -> u32 {
            self.0[off / 4].get()
        }
        pub fn w32(&self, off: usize, val: u32) {
            let mask = val >> 16;
            self.0[off / 4].set((self.r32(off) & !mask) | (val & mask));
        }
    }
}

mod i2c {
    use std::cell::Cell;
    #[derive(Debug)]
    pub enum I2cError {
        Timeout { state: &'static str, ipd: u32 },
        Nak,
    }
    impl std::fmt::Display for I2cError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{self:?}")
        }
    }
    const STOP: I2cError = I2cError::Timeout {
        state: "STOP",
        ipd: 3,
    };

    #[derive(Default)]
    pub struct I2c {
        regs: [Cell<u8>; 3],
        pub reads: Cell<usize>,
        pub writes: Cell<usize>,
        pub timeouts: Cell<usize>,
        pub nak: Cell<bool>,
        pub fail_write: Cell<bool>,
        pub wrong: Cell<bool>,
    }
    impl I2c {
        pub fn boot() -> Self {
            let bus = Self::default();
            for (r, v) in bus.regs.iter().zip([0x0f, 0x97, 0x97]) {
                r.set(v);
            }
            bus
        }
        fn index(addr: u8, reg: u8) -> usize {
            match (addr, reg) {
                (0x1b, 0x33) => 0,
                (0x40, 0) => 1,
                (0x40, 1) => 2,
                _ => panic!("unexpected regulator"),
            }
        }
        pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
            let i = Self::index(addr, reg);
            if i == 1 {
                let count = self.reads.get() + 1;
                self.reads.set(count);
                if self.timeouts.get() & (1 << (count - 1)) != 0 {
                    return Err(STOP);
                }
                if self.nak.get() {
                    return Err(I2cError::Nak);
                }
                if self.wrong.get() && self.writes.get() > 0 {
                    return Ok(0x97);
                }
            }
            Ok(self.regs[i].get())
        }
        pub fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
            let i = Self::index(addr, reg);
            if i == 1 {
                self.writes.set(self.writes.get() + 1);
                if self.fail_write.get() {
                    return Err(STOP);
                }
            }
            self.regs[i].set(val);
            Ok(())
        }
    }
}

#[path = "../src/cpufreq.rs"]
mod cpufreq;
use cpufreq::CpuFreq;
use i2c::I2c;

fn boot() -> (I2c, CpuFreq) {
    let bus = I2c::boot();
    let cpu = CpuFreq::new(0, &bus).unwrap();
    assert!(cpu.status().contains("big_mhz=600\n"));
    bus.reads.set(0);
    (bus, cpu)
}

#[test]
fn retry_a_timed_out_initial_read_or_verification_without_replaying_writes() {
    for (mask, reads) in [(0, 2), (1, 3), (2, 3)] {
        let (bus, mut cpu) = boot();
        bus.timeouts.set(mask);
        cpu.update(&bus, 46_250);
        assert_eq!(bus.reads.get(), reads);
        assert_eq!(bus.writes.get(), 2);
        assert!(cpu.status().contains("big_mhz=1800\n"));
        cpu.update(&bus, 81_000);
        assert!(cpu.status().contains("big_mhz=600\n"));
    }
}

#[test]
fn never_speed_up_on_persistent_timeout_nak_or_mismatched_readback() {
    for (mask, nak, wrong, reads) in [
        (3, false, false, 2),
        (6, false, false, 3),
        (0, true, false, 1),
        (2, false, true, 3),
    ] {
        let (bus, mut cpu) = boot();
        bus.timeouts.set(mask);
        bus.nak.set(nak);
        bus.wrong.set(wrong);
        cpu.update(&bus, 46_250);
        assert_eq!(bus.reads.get(), reads);
        assert!(cpu.status().contains("big_mhz=600\n"));
        assert!(cpu.status().contains("cpufreq=disabled\n"));
    }
}

#[test]
fn never_retry_a_timed_out_regulator_write() {
    let (bus, mut cpu) = boot();
    bus.fail_write.set(true);
    cpu.update(&bus, 46_250);
    assert_eq!(bus.writes.get(), 1);
    assert!(cpu.status().contains("big_mhz=600\n"));
    assert!(cpu.status().contains("cpufreq=disabled\n"));
}
