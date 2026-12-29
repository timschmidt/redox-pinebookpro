//! Exercise the real gauge reads and power scheme reports without hardware.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

mod i2c {
    pub type I2cError = ();
    pub struct I2c {
        pub samples: std::cell::RefCell<Vec<u16>>,
        pub config: u8,
    }
    impl I2c {
        pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
            assert_eq!(addr, 0x62);
            Ok(match reg {
                0x00 => 0x70,
                0x08 => self.config,
                0x0a => 0,
                _ => panic!("unexpected register {reg:#x}"),
            })
        }
        pub fn read_regs(&self, addr: u8, reg: u8, out: &mut [u8]) -> Result<(), I2cError> {
            assert_eq!(addr, 0x62);
            let word = match reg {
                0x02 => self.samples.borrow_mut().pop().unwrap(),
                0x04 => 100 << 8,
                0x06 => 0x800a,
                _ => panic!("unexpected register {reg:#x}"),
            };
            out.copy_from_slice(&word.to_be_bytes());
            Ok(())
        }
        pub fn write_reg(&self, _: u8, _: u8, _: u8) -> Result<(), I2cError> {
            panic!("unexpected gauge write")
        }
    }
}

#[allow(unused_imports)]
#[path = "../sources/base/drivers/power/rk3399-powerd/src/cw2015.rs"]
mod cw2015;
use cw2015::{BatteryStatus, Cw2015, Reading};

const MAX: Option<u32> = Some(4_350_000);

fn reading(voltage_uv: u32, soc: u8) -> Reading {
    Reading {
        voltage_uv,
        soc,
        profile_loaded: true,
        rrt_min: 42,
        alert: false,
    }
}

#[test]
fn measured_high_voltage_overrides_full_charge_but_preserves_evidence() {
    let gauge = Cw2015::new(0x62);
    let bus = i2c::I2c {
        samples: vec![15789, 15790 | 0xc000, 15791].into(),
        config: 0x18,
    };
    gauge.init(&bus).unwrap();
    let sample = gauge.read(&bus).unwrap();
    assert_eq!(sample.voltage_uv, 4_815_950);
    assert!(bus.samples.borrow().is_empty());
    let mut state = BatteryStatus::default();
    for ac in [Some(true), Some(false), None] {
        let report = state.report(sample, ac, MAX);
        assert!(report.starts_with("capacity=unknown\nvoltage_uv=4815950\nstatus=unknown\n"));
        assert!(report
            .contains("alert=1\nprofile_loaded=0\ngauge_soc=100\nvoltage_max_design_uv=4350000\n"));
        assert!(report.contains("error=voltage above design maximum\n"));
        assert!(!report.contains("time_to_empty"));
    }
}

#[test]
fn invalid_voltage_breaks_the_cached_capacity_chain() {
    let mut state = BatteryStatus::default();
    let report =
        |state: &mut BatteryStatus, uv, soc| state.report(reading(uv, soc), Some(true), MAX);
    assert!(report(&mut state, 4_350_000, 100).contains("status=full\n"));
    assert!(report(&mut state, 4_300_000, 255).contains("capacity=100\n"));
    assert!(report(&mut state, 4_350_001, 100).contains("status=unknown\n"));
    assert!(report(&mut state, 4_000_000, 255).contains("capacity=unknown\n"));
    let back = report(&mut state, 4_000_000, 82);
    assert!(back.contains("capacity=82\n") && back.contains("status=charging\n"));
    assert!(!back.contains("error="));
}

#[test]
fn missing_profile_does_not_turn_dc_detect_into_a_full_charge() {
    let mut state = BatteryStatus::default();
    let previous = reading(4_140_000, 90);
    assert!(state
        .report(previous, Some(false), MAX)
        .contains("capacity=90\n"));

    // GPIO4_D0 stayed low with the barrel jack disconnected. The unprofiled
    // gauge still indicated 100 percent with the voltage falling.
    for (uv, ac) in [(4_145_255, true), (4_140_070, false), (4_130_615, true)] {
        let r = Reading {
            profile_loaded: false,
            ..reading(uv, 100)
        };
        let text = state.report(r, Some(ac), MAX);
        assert!(
            text.starts_with(&format!(
                "capacity=unknown\nvoltage_uv={uv}\nstatus=unknown\n"
            )),
            "{text}"
        );
        assert!(text.contains("profile_loaded=0\n"));
        assert!(text.contains("gauge_soc=100\n"));
        assert!(!text.contains("time_to_empty"));
    }
    // A transient 255 after a new profile loads cannot reuse pre-reset data.
    let invalid = state.report(reading(4_100_000, 255), Some(false), MAX);
    assert!(invalid.contains("capacity=unknown\n"));
    assert!(state
        .report(previous, Some(false), MAX)
        .contains("capacity=90\n"));
}

#[test]
fn unprofiled_high_voltage_is_reported_even_without_a_gauge_alert() {
    let mut state = BatteryStatus::default();
    for uv in [
        4_352_960, 4_284_335, 4_356_620, 4_365_465, 4_372_785, 4_367_600, 4_361_500, 4_902_570,
    ] {
        let r = Reading {
            profile_loaded: false,
            alert: false,
            ..reading(uv, 100)
        };
        let text = state.report(r, Some(true), MAX);
        assert!(text.starts_with(&format!(
            "capacity=unknown\nvoltage_uv={uv}\nstatus=unknown\n"
        )));
        assert!(text.contains("alert=0\n"));
        assert_eq!(
            text.contains("error=voltage above design maximum\n"),
            uv > MAX.unwrap()
        );
    }
}

#[test]
fn use_the_attached_pack_limit_and_retain_discharge_time() {
    let mut state = BatteryStatus::default();
    let r = reading(4_210_000, 60);
    let valid = state.report(r, Some(false), MAX);
    assert!(valid.contains("status=discharging\ntime_to_empty_min=42\n"));
    assert!(valid.contains("profile_loaded=1\n"));
    assert!(state
        .report(r, Some(false), Some(4_200_000))
        .contains("status=unknown\n"));
    let no_limit = state.report(r, None, None);
    assert!(no_limit.contains("capacity=60\n"));
    assert!(!no_limit.contains("voltage_max_design_uv="));
}
