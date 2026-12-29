//! Run with rustc --edition=2021 --test tests/rk3399_typec.rs -o /tmp/pbp-typec && /tmp/pbp-typec
//! Simulate a FUSB302 and the Pinebook Pro's VBUS switch through the driver API.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../sources/base/drivers/power/rk3399-powerd/src/typec.rs"]
mod typec;

mod mmio {
    use std::cell::Cell;
    #[derive(Default)]
    pub struct Mmio([Cell<u32>; 2]);
    impl Mmio {
        pub fn map(phys: usize, _: usize, writable: bool) -> Result<Self, String> {
            assert_eq!(phys, 0xff73_0000);
            assert!(writable);
            Ok(Self::default())
        }
        pub fn r32(&self, off: usize) -> u32 {
            self.0[off / 4].get()
        }
        pub fn w32(&self, off: usize, value: u32) {
            assert_eq!(value & !(1 << 3), 0);
            self.0[off / 4].set(value);
        }
    }
}

mod i2c {
    use std::cell::Cell;
    use std::rc::Rc;
    #[derive(Default, Clone)]
    pub struct I2c {
        pub togss: Rc<Cell<u8>>,
        pub vbus: Rc<Cell<bool>>,
        pub status: Rc<Cell<u8>>,
        pub mdac: Rc<Cell<u8>>,
        pub cc: Rc<Cell<u8>>,
        pub power: Rc<Cell<u8>>,
        pub switches: Rc<Cell<u8>>,
        pub bad_write: Rc<Cell<Option<u8>>>,
        pub resets: Rc<Cell<usize>>,
    }
    impl I2c {
        pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, &'static str> {
            assert_eq!(addr, 0x22);
            Ok(match reg {
                1 => 0x81,
                2 => self.switches.get(),
                0x0b => self.power.get(),
                0x3d => self.togss.get() << 3,
                0x40 => {
                    (u8::from(self.cc.get() > self.mdac.get()) << 5)
                        | (u8::from(self.vbus.get()) << 7)
                        | self.status.get()
                }
                _ => panic!("unexpected read {reg:#04x}"),
            })
        }
        pub fn write(&self, addr: u8, data: &[u8]) -> Result<(), &'static str> {
            assert_eq!(addr, 0x22);
            let [reg, val] = *data else {
                panic!("expected register and value")
            };
            if self.bad_write.get() == Some(reg) {
                return Err("timeout");
            }
            match reg {
                2 => self.switches.set(val),
                4 => self.mdac.set(val),
                0x0b => self.power.set(val),
                0x0c => {
                    self.power.set(0);
                    self.switches.set(0);
                    self.togss.set(0);
                    self.resets.set(self.resets.get() + 1);
                }
                _ => (),
            }
            Ok(())
        }
    }
}
use i2c::I2c;
use typec::TypeC;

fn tick(p: &mut TypeC, count: u32) {
    for _ in 0..count {
        p.tick();
    }
}
fn sourcing() -> (TypeC, I2c) {
    let bus = I2c::default();
    let mut p = TypeC::new(bus.clone(), None).unwrap();
    bus.cc.set(15);
    bus.togss.set(1);
    tick(&mut p, 5);
    assert!(p.text().contains("vbus_out=1"));
    (p, bus)
}

#[test]
fn resume_requires_new_partner_detection_in_either_orientation() {
    for orientation in [1, 2] {
        let (mut p, bus) = sourcing();
        p.stop();
        bus.power.set(0);
        p.resume();
        assert_eq!(bus.power.get(), 7);
        assert!(p.text().contains("vbus_out=0"));
        assert!(!p.text().contains("supplying VBUS"));
        bus.togss.set(orientation);
        tick(&mut p, 5);
        assert!(p.text().contains("vbus_out=1"));
        assert!(p.text().contains(&format!("CC{orientation}")));
    }
}

#[test]
fn replacing_a_device_with_a_charger_or_accessory_keeps_vbus_off() {
    for (external, cc) in [(true, 15), (false, 1), (false, 60)] {
        let (mut p, bus) = sourcing();
        p.stop();
        bus.vbus.set(external);
        bus.cc.set(cc);
        p.resume();
        bus.togss.set(1);
        tick(&mut p, 5);
        assert!(p.text().contains("vbus_out=0"));
        assert!(!p.text().contains("supplying VBUS"));
    }
}

#[test]
fn charger_keeps_its_pulls_unless_configuration_was_lost() {
    for toggling in [5, 6] {
        let bus = I2c::default();
        let mut p = TypeC::new(bus.clone(), None).unwrap();
        bus.togss.set(toggling);
        bus.vbus.set(true);
        tick(&mut p, 5);
        let pulls = bus.switches.get();
        p.stop();
        p.resume();
        assert_eq!(bus.resets.get(), 1);
        assert_eq!(bus.switches.get(), pulls);
        assert!(p.text().contains("power source attached"));
        p.stop();
        bus.switches.set(0);
        p.resume();
        assert_eq!(bus.resets.get(), 2);
        assert!(p.text().contains("vbus_out=0"));
    }
}

#[test]
fn failed_reinitialization_retries_before_claiming_an_attachment() {
    let (mut p, bus) = sourcing();
    p.stop();
    bus.bad_write.set(Some(0x0b));
    p.resume();
    assert!(p.text().contains("restarting detection"));
    tick(&mut p, 50);
    assert!(p.text().contains("vbus_out=0"));
    assert_eq!(bus.resets.get(), 3);
    bus.bad_write.set(None);
    tick(&mut p, 50);
    assert_eq!(bus.power.get(), 7);
    assert!(p.text().contains("nothing attached"));
    bus.togss.set(2);
    tick(&mut p, 5);
    assert!(p.text().contains("vbus_out=1"));
}

#[test]
fn cc_level_and_board_limits_are_distinct() {
    let bus = I2c::default();
    let mut p = TypeC::new(bus.clone(), Some((0x040190fa, 1_000_000))).unwrap();
    assert!(p.text().contains("sink_max_ma_at_5v=2500"));
    assert!(!p.text().contains("cc_advertisement"));
    bus.togss.set(6);
    bus.vbus.set(true);
    tick(&mut p, 5);
    for (level, text) in [(0, "unknown"), (1, "default"), (2, "1500mA"), (3, "3000mA")] {
        bus.status.set(level);
        assert!(p.text().contains(&format!("cc_advertisement={text}")));
        assert!(p.text().contains("vbus_out=0"));
    }
    bus.status.set(0x40 | 3);
    assert!(!p.text().contains("cc_advertisement"));
    bus.status.set(3);
    bus.vbus.set(false);
    assert!(!p.text().contains("cc_advertisement"));
}
