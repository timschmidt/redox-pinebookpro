//! rustc --edition=2021 --test tests/rk3399_wake.rs -o /tmp/pbp-wake && /tmp/pbp-wake
//! Exercise the driver's real suspend guard against two simulated MMIO windows.
#![allow(dead_code)]
extern crate self as libc;
extern crate self as log;
pub const O_NONBLOCK: i32 = 0;
pub const EIO: i32 = 5;
pub const EBUSY: i32 = 16;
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

    pub struct Bank {
        words: RefCell<[u32; 64]>,
        pub writes: RefCell<Vec<(usize, u32)>>,
        pub ignore: Cell<Option<usize>>,
    }
    impl Default for Bank {
        fn default() -> Self {
            Self {
                words: RefCell::new([0; 64]),
                writes: RefCell::default(),
                ignore: Cell::default(),
            }
        }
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
use wake::{Freeze, KeyMode, Request, Wake};

const KEY: u32 = 1 << 5;
const GREEN: u32 = 1 << 11;
const PEER: u32 = 1 << 19;

#[test]
fn light_sleep_needs_a_bounded_timeout_and_a_claimed_irq() {
    for cmd in ["freeze", "mem timeout=1", "timeout=0", "timeout=11",
                "timeout=+1", "timeout=10 wake-spi=46", "timeout=1 edge",
                "timeout=1 rails-off", "timeout=1 timeout=1"] {
        assert!(Freeze::parse(cmd.as_bytes()).is_none(), "{cmd}");
    }
    let mut wake = Wake::new(None).unwrap();
    gpio().set(0x50, KEY);
    assert!(wake.freeze(Freeze::parse(b"timeout=1").unwrap()).is_err());
    assert!(gpio().writes.borrow().is_empty());
    assert!(pmu().writes.borrow().is_empty());
}

#[test]
fn light_sleep_arms_only_the_gpio_falling_edge() {
    let path = std::env::temp_dir().join(format!("pbp-wake-irq-{}", std::process::id()));
    let file = std::fs::File::create_new(&path).unwrap();
    let mut wake = Wake::new(Some((path.to_string_lossy().into_owned(), Some(46)))).unwrap();
    std::fs::remove_file(path).unwrap();
    drop(file);
    let request = || Freeze::parse(b"timeout=10\n").unwrap();
    assert!(wake.freeze(request()).is_err()); // key already pressed
    assert!(gpio().writes.borrow().is_empty());
    gpio().set(0x50, KEY);
    gpio().set(0x00, GREEN | PEER);
    gpio().set(0x30, PEER);
    gpio().set(0x34, KEY);
    {
        let (armed, command) = wake.freeze(request()).unwrap();
        assert_eq!(command, "timeout=10 wake-spi=46");
        assert!(armed.released());
        assert_eq!(gpio().get(0x00), PEER);
        assert_eq!(gpio().get(0x30), PEER | KEY);
        assert_eq!(gpio().get(0x34), 0);
        assert_eq!(gpio().get(0x38), KEY);
        assert_eq!(gpio().get(0x3c), 0);
    }
    assert_eq!(gpio().get(0x00), GREEN | PEER);
    assert_eq!(gpio().get(0x30), PEER);
    assert_eq!(gpio().get(0x34), KEY);
    assert_eq!(gpio().get(0x38), 0);
    assert!(pmu().writes.borrow().is_empty());

    gpio().ignore.set(Some(0x38));
    assert!(wake.freeze(request()).is_err());
    assert_eq!(gpio().get(0x00), GREEN | PEER);
    assert_eq!(gpio().get(0x30), PEER);
    assert_eq!(gpio().get(0x34), KEY);
    assert!(pmu().writes.borrow().is_empty());
}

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
    assert!(wake.arm(KeyMode::Level, None).is_err());
    gpio().set(0x04, KEY);
    gpio().set(0x50, KEY);
    assert!(wake.arm(KeyMode::Level, None).is_err());
    assert!(gpio().writes.borrow().is_empty());
    assert!(pmu().writes.borrow().is_empty());
}

#[test]
fn failed_readback_rolls_back_before_touching_gpio() {
    gpio().set(0x50, KEY);
    pmu().set(4, PEER);
    pmu().ignore.set(Some(4));
    assert!(Wake::new(None).unwrap().arm(KeyMode::Level, None).is_err());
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
                let armed = wake.arm(mode, None).unwrap();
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
        "mem timeout=",
        "mem timeout=0",
        "mem timeout=32",
        "mem timeout=+1",
        "mem timeout=-1",
        "mem timeout=131073",
        "mem timeout=9999999999",
        "mem timeout=1 timeout=2",
        "mem timeout=1s",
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

const CFG4: usize = 0x10;
const CNT: usize = 0xbc;
const ENABLE: u32 = 1 << 10;

#[test]
fn timeout_check_sets_count_before_enable_and_restores_both() {
    pmu().set(CFG4, 4);
    pmu().set(CNT, 0x5dc0);
    wake::check_timeout().unwrap();
    assert!(gpio().writes.borrow().is_empty());
    assert_eq!(
        &*pmu().writes.borrow(),
        &[
            (CNT, 10 * 32768),
            (CFG4, 4 | ENABLE),
            (CFG4, 4),
            (CNT, 0x5dc0)
        ]
    );
}

#[test]
fn timeout_handles_both_failed_entry_and_firmware_clearing_the_enable() {
    gpio().set(0x50, KEY);
    let mut wake = Wake::new(None).unwrap();
    for seconds in [1, 31] {
        let args = format!("mem edge timeout={seconds} led=0xff720000,2,11");
        let req = Request::parse(args.as_bytes()).unwrap();
        assert_eq!(req.kernel, b"mem led=0xff720000,2,11");
        pmu().set(CFG4, 4);
        pmu().set(CNT, 0x8000_1234);
        {
            let _armed = wake.arm(req.mode, req.timeout).unwrap();
            assert_eq!(pmu().get(CNT), 0x8000_0000 | (seconds * 32768));
            assert_eq!(pmu().get(CFG4), 4 | ENABLE);
            pmu().set(CFG4, if seconds == 1 { 4 | PEER | ENABLE } else { 0 });
        }
        assert_eq!(pmu().get(4), 0);
        assert_eq!(pmu().get(CFG4), if seconds == 1 { 4 | PEER } else { 0 });
        assert_eq!(pmu().get(CNT), 0x8000_1234);
    }
}

#[test]
fn timer_in_use_is_untouched_and_requests_without_timeout_remain_valid() {
    gpio().set(0x50, KEY);
    pmu().set(CFG4, ENABLE | PEER);
    pmu().set(CNT, 65536);
    assert!(wake::check_timeout().is_err());
    assert!(pmu().writes.borrow().is_empty());
    let mut wake = Wake::new(None).unwrap();
    let req = Request::parse(b"mem timeout=10").unwrap();
    assert!(wake.arm(req.mode, req.timeout).is_err());
    assert!(gpio().writes.borrow().is_empty());
    let req = Request::parse(b"mem").unwrap();
    drop(wake.arm(req.mode, req.timeout).unwrap());
    assert_eq!(pmu().get(CFG4), ENABLE | PEER);
    assert_eq!(pmu().get(CNT), 65536);
    assert!(pmu().writes.borrow().iter().all(|&(reg, _)| reg == 4));
}

#[test]
fn timeout_readback_failure_unwinds_edge_and_never_changes_gpio() {
    gpio().set(0x50, KEY);
    pmu().set(4, PEER);
    pmu().set(CFG4, 4);
    pmu().set(CNT, 3);
    let mut wake = Wake::new(None).unwrap();
    let req = Request::parse(b"mem timeout=10").unwrap();
    for reg in [CNT, CFG4] {
        pmu().ignore.set(Some(reg));
        assert!(wake.arm(req.mode, req.timeout).is_err());
        assert_eq!(pmu().get(4), PEER);
        assert_eq!(pmu().get(CFG4), 4);
        assert_eq!(pmu().get(CNT), 3);
        assert!(gpio().writes.borrow().is_empty());
    }
}

#[test]
fn wake_report_survives_firmware_status_clear_and_gpio_ack() {
    let req = Request::parse(b"mem edge timeout=10").unwrap();
    let mut wake = Wake::new(None).unwrap();
    gpio().set(0x50, KEY);
    gpio().set(0x44, PEER);
    pmu().set(0x44, PEER);
    let armed = wake.arm(req.mode, req.timeout).unwrap();
    let writes = (gpio().writes.borrow().len(), pmu().writes.borrow().len());
    let attempt = armed.attempt(|| {
        // As in TF-A, clear WAKEUP_STATUS and CFG4 before the OS sees them.
        pmu().set(0x58, 0);
        pmu().set(0x10, 0);
        pmu().set(0x44, KEY | PEER);
        pmu().set(0x2c, 6);
        gpio().set(0x50, 0);
        gpio().set(0x44, KEY);
        Ok(())
    });
    assert!(attempt.result.is_ok());
    assert_eq!(writes, (gpio().writes.borrow().len(), pmu().writes.borrow().len()));
    drop(armed);
    gpio().set(0x44, 0);
    pmu().set(0x44, 0);
    assert_eq!(attempt.report(&req, true, (Some(99), Some(101))), concat!(
        "mode=Edge timeout_s=10 rails_off=0 requested=1 resumed=1 errno=0 rtc_elapsed_s=2\n",
        "before released=1 gpio_raw=0 pmu_falling=0 status=0x0 int_status=0x0 cfg4=0x400\n",
        "after released=0 gpio_raw=1 pmu_falling=1 status=0x0 int_status=0x6 cfg4=0x0\n",
    ));
    for rtc in [(None, Some(20)), (Some(20), None), (Some(20), Some(19))] {
        assert!(attempt.report(&req, true, rtc).contains("rtc_elapsed_s=unknown"));
    }
}

#[test]
fn a_press_during_setup_cancels_entry_even_after_release() {
    let req = Request::parse(b"mem edge").unwrap();
    let mut wake = Wake::new(None).unwrap();
    for (ext, raw) in [(0, 0), (KEY, KEY)] {
        gpio().set(0x50, KEY);
        let armed = wake.arm(req.mode, req.timeout).unwrap();
        gpio().set(0x50, ext);
        gpio().set(0x44, raw);
        let attempt = armed.attempt(|| panic!("must not enter PSCI"));
        let text = attempt.report(&req, false, (Some(1), Some(2)));
        assert!(text.contains("requested=0 resumed=0 errno=16 rtc_elapsed_s=unknown"));
    }
}

#[test]
fn report_keeps_kernel_error_separate_from_actual_resume() {
    let req = Request::parse(b"mem").unwrap();
    let mut wake = Wake::new(None).unwrap();
    gpio().set(0x50, KEY);
    // A stale PMU edge is evidence, not a pending GPIO bank interrupt.
    pmu().set(0x44, KEY);
    let armed = wake.arm(req.mode, req.timeout).unwrap();
    let attempt = armed.attempt(|| Err(std::io::Error::from_raw_os_error(EIO)));
    let report = attempt.report(&req, true, (Some(1), Some(11)));
    assert!(report.contains("requested=1 resumed=1 errno=5 rtc_elapsed_s=10"));
    assert_eq!(report.matches("pmu_falling=1").count(), 2);
    let report = attempt.report(&req, false, (Some(1), Some(11)));
    assert!(report.contains("requested=1 resumed=0 errno=5 rtc_elapsed_s=unknown"));
}
