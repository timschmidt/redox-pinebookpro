//! rustc --edition=2021 --test tests/rk3399_wake.rs -o /tmp/pbp-wake && /tmp/pbp-wake
//! Exercise the driver's real suspend guard against two simulated MMIO windows.
#![allow(dead_code)]
extern crate self as libc;
extern crate self as log;
pub const O_NONBLOCK: i32 = 0;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../sources/base/drivers/power/rk3399-powerd/src/wake.rs"]
mod wake;

mod mmio {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Default)]
    pub struct Bank {
        words: RefCell<[u32; 32]>,
        pub writes: RefCell<Vec<(usize, u32)>>,
        pub ignore: Cell<Option<usize>>,
    }
    impl Bank {
        pub fn get(&self, off: usize) -> u32 {
            self.words.borrow()[off / 4]
        }
        pub fn set(&self, off: usize, value: u32) {
            self.words.borrow_mut()[off / 4] = value;
        }
    }
    thread_local! {
        static GPIO: Rc<Bank> = Rc::default();
        static PMU: Rc<Bank> = Rc::default();
    }
    pub fn gpio() -> Rc<Bank> {
        GPIO.with(Rc::clone)
    }
    pub fn pmu() -> Rc<Bank> {
        PMU.with(Rc::clone)
    }
    pub struct Mmio(Rc<Bank>, bool);
    impl Mmio {
        pub fn map(base: usize, size: usize, writable: bool) -> Result<Self, String> {
            assert_eq!(size, 0x100);
            let bank = match base {
                0xff72_0000 => gpio(),
                0xff31_0000 => pmu(),
                _ => panic!("unexpected address {base:#x}"),
            };
            Ok(Self(bank, writable))
        }
        pub fn w32(&self, off: usize, value: u32) {
            assert!(self.1);
            self.0.writes.borrow_mut().push((off, value));
            if self.0.ignore.get() != Some(off) {
                self.0.set(off, value);
            }
        }
        pub fn r32(&self, off: usize) -> u32 {
            self.0.get(off)
        }
    }
}

use mmio::{gpio, pmu};
use wake::{KeyMode, Request, Wake};

const KEY: u32 = 1 << 5;
const GREEN: u32 = 1 << 11;
const PEER: u32 = 1 << 19;

#[test]
fn foreground_check_touches_only_one_wake_bit() {
    gpio().set(0x50, KEY);
    pmu().set(4, PEER);
    wake::check().unwrap();
    assert!(gpio().writes.borrow().is_empty());
    assert_eq!(&*pmu().writes.borrow(), &[(4, PEER | KEY), (4, PEER)]);
}

#[test]
fn reject_a_held_key_or_output_before_any_write() {
    let mut wake = Wake::new(None).unwrap();
    assert!(wake.arm(KeyMode::Level).is_err());
    gpio().set(0x04, KEY);
    gpio().set(0x50, KEY);
    assert!(wake.arm(KeyMode::Level).is_err());
    assert!(gpio().writes.borrow().is_empty());
    assert!(pmu().writes.borrow().is_empty());
}

#[test]
fn failed_readback_rolls_back_before_touching_gpio() {
    gpio().set(0x50, KEY);
    pmu().set(4, PEER);
    pmu().ignore.set(Some(4));
    assert!(Wake::new(None).unwrap().arm(KeyMode::Level).is_err());
    assert!(gpio().writes.borrow().is_empty());
    assert_eq!(&*pmu().writes.borrow(), &[(4, PEER | KEY), (4, PEER)]);
}

#[test]
fn every_mode_preserves_peers_and_restores_existing_enables_and_led() {
    let mut wake = Wake::new(None).unwrap();
    let g = gpio();
    for mode in [KeyMode::Edge, KeyMode::LevelDebounce, KeyMode::Level] {
        for enabled in [0, KEY] {
            let led = if enabled == 0 { GREEN } else { 0 };
            g.set(0x50, KEY);
            g.set(0, led | 4);
            let regs = [0x30, 0x34, 0x38, 0x3c, 0x48];
            for reg in regs {
                g.set(reg, enabled | 1);
            }
            pmu().set(4, enabled);
            {
                let armed = wake.arm(mode).unwrap();
                assert!(armed.released());
                assert_eq!(pmu().get(4), KEY);
                assert_eq!(g.get(0), 4);
                assert_eq!(g.get(0x30), 1 | KEY);
                assert_eq!(g.get(0x34), 1);
                assert_eq!(g.get(0x38), if mode == KeyMode::Edge { KEY | 1 } else { 1 });
                assert_eq!(g.get(0x3c), 1);
                assert_eq!(
                    g.get(0x48),
                    if mode == KeyMode::LevelDebounce {
                        KEY | 1
                    } else {
                        1
                    }
                );
                assert_eq!(g.get(0x4c), KEY);
                g.set(0x50, 0);
                assert!(!armed.released());
                // Another pin changes while the guard is alive.
                pmu().set(4, KEY | PEER);
                for reg in regs {
                    g.set(reg, g.get(reg) | PEER);
                }
            }
            assert_eq!(g.get(0), led | 4);
            assert_eq!(pmu().get(4), enabled | PEER);
            for reg in regs {
                assert_eq!(g.get(reg), enabled | PEER | 1);
            }
        }
    }
}

#[test]
fn only_complete_suspend_commands_are_accepted() {
    for cmd in [
        "",
        "memory",
        "memxyz",
        "park-test",
        "mem unknown",
        "mem edge debounce",
        "mem debounce debounce",
        "mem rails-off rails-off",
        "mem led=0,2,3",
    ] {
        assert!(Request::parse(cmd.as_bytes()).is_none(), "{cmd}");
    }
    assert!(Request::parse(b"mem \xff").is_none());
    let req = Request::parse(b"mem\tdebounce rails-off\n").unwrap();
    assert_eq!(req.mode, KeyMode::LevelDebounce);
    assert!(req.rails_off);
    assert_eq!(req.kernel, b"mem");
    let led = Request::parse(b"mem led=0xff720000,2,11 edge").unwrap();
    assert_eq!(led.kernel, b"mem led=0xff720000,2,11");
}
