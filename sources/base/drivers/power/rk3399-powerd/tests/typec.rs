//! Run with rustc --edition=2021 --test tests/typec.rs -o /tmp/pbp-typec && /tmp/pbp-typec
//! Simulate a FUSB302 and the Pinebook Pro's VBUS switch through the driver API.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../src/typec.rs"]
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
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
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
        pub bmc: Rc<Cell<u8>>,
        pub toggle: Rc<Cell<u8>>,
        pub retry: Rc<Cell<u8>>,
        pub inta: Rc<Cell<u8>>,
        pub intb: Rc<Cell<u8>>,
        pub irq: Rc<Cell<u8>>,
        pub status1: Rc<Cell<u8>>,
        pub rx: Rc<RefCell<VecDeque<u8>>>,
        pub tx: Rc<RefCell<Vec<Vec<u8>>>>,
        pub bad_write: Rc<Cell<Option<u8>>>,
        pub resets: Rc<Cell<usize>>,
    }
    impl I2c {
        // CRC constants come from zlib.crc32(header_le + objects_le).
        pub fn packet(&self, header: u16, objects: &[u32], crc: u32) {
            let mut rx = self.rx.borrow_mut();
            rx.push_back(0xef);
            rx.extend(header.to_le_bytes());
            for obj in objects {
                rx.extend(obj.to_le_bytes());
            }
            rx.extend(crc.to_le_bytes());
            if header & 0x701f == 1 {
                self.inta.set(self.inta.get() | 4);
            } else {
                self.intb.set(1);
            }
        }
        pub fn read_regs(&self, addr: u8, reg: u8, buf: &mut [u8]) -> Result<(), &'static str> {
            assert_eq!((addr, reg), (0x22, 0x43));
            assert!(buf.len() <= 32);
            let mut rx = self.rx.borrow_mut();
            for b in buf {
                *b = rx.pop_front().ok_or("short read")?;
            }
            Ok(())
        }
        pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, &'static str> {
            assert_eq!(addr, 0x22);
            Ok(match reg {
                1 => 0x81,
                2 => self.switches.get(),
                0x0b => self.power.get(),
                0x3d => self.togss.get() << 3,
                0x3e => self.inta.replace(0),
                0x3f => self.intb.replace(0),
                0x40 => {
                    (u8::from(self.cc.get() > self.mdac.get()) << 5)
                        | (u8::from(self.vbus.get()) << 7)
                        | self.status.get()
                }
                0x41 => self.status1.get() | if self.rx.borrow().is_empty() { 0x20 } else { 0 },
                0x42 => self.irq.replace(0),
                _ => panic!("unexpected read {reg:#04x}"),
            })
        }
        pub fn write(&self, addr: u8, data: &[u8]) -> Result<(), &'static str> {
            assert_eq!(addr, 0x22);
            if self.bad_write.get() == data.first().copied() {
                return Err("timeout");
            }
            if data[0] == 0x43 {
                assert!(self.vbus.get());
                assert!(matches!(self.bmc.get(), 0x25 | 0x26));
                self.tx.borrow_mut().push(data.to_vec());
                return Ok(());
            }
            let [reg, val] = *data else {
                panic!("expected register and value")
            };
            match reg {
                2 => self.switches.set(val),
                3 => self.bmc.set(val),
                4 => self.mdac.set(val),
                7 if val & 4 != 0 => self.rx.borrow_mut().clear(),
                8 => self.toggle.set(val),
                9 => self.retry.set(val),
                0x0b => self.power.set(val),
                0x0c if val == 1 => {
                    self.power.set(0);
                    self.switches.set(0);
                    self.togss.set(0);
                    self.bmc.set(0);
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

fn pd_port() -> (TypeC, I2c) {
    let bus = I2c::default();
    let mut p = TypeC::new(bus.clone(), Some((0x040190fa, 1_000_000))).unwrap();
    assert!(!p.pd_enabled());
    assert_eq!(bus.toggle.get(), 3);
    p.set_pd_sink(true).unwrap();
    assert_eq!(bus.toggle.get(), 5);
    assert!(p.fast_poll());
    (p, bus)
}

fn pd_attached(cc: u8) -> (TypeC, I2c) {
    let (mut p, bus) = pd_port();
    bus.togss.set(cc + 4);
    tick(&mut p, 15);
    assert_eq!(bus.bmc.get(), 0);
    assert!(p.text().contains("vbus_out=0"));
    bus.vbus.set(true);
    p.tick();
    assert_eq!(bus.toggle.get(), 0);
    assert_eq!(bus.bmc.get(), 0x24 | cc);
    assert_eq!(bus.retry.get(), 7);
    assert_eq!(bus.power.get(), 15);
    assert!(p.text().contains("pd_state=waiting_for_capabilities"));
    (p, bus)
}

#[test]
fn pd_requires_board_limits_and_a_free_port_before_role_changes() {
    use typec::ModeError;
    for limits in [None, Some((0x040190fb, 1_000_000))] {
        let mut p = TypeC::new(I2c::default(), limits).unwrap();
        assert_eq!(p.set_pd_sink(true), Err(ModeError::NoLimits));
        assert!(!p.pd_enabled());
    }
    let (mut p, bus) = pd_port();
    bus.vbus.set(true);
    assert_eq!(p.set_pd_sink(false), Err(ModeError::Busy));
    bus.vbus.set(false);
    bus.togss.set(1);
    assert_eq!(p.set_pd_sink(false), Err(ModeError::Busy));
    bus.cc.set(15);
    p.tick();
    assert!(p.text().contains("vbus_out=0"));
    assert_eq!(bus.switches.get(), 0);
    assert_eq!(bus.toggle.get(), 5);
    bus.togss.set(0);
    p.set_pd_sink(false).unwrap();
    assert!(!p.fast_poll());
    bus.togss.set(1);
    tick(&mut p, 5);
    assert!(p.text().contains("vbus_out=1"));
    assert_eq!(p.set_pd_sink(true), Err(ModeError::Busy));
    assert!(p.text().contains("vbus_out=1"));
}

#[test]
fn pd_checked_wire_packets_and_lifetime_in_both_orientations() {
    for cc in [1, 2] {
        let (mut p, bus) = pd_attached(cc);
        assert_eq!(p.set_pd_sink(false), Err(typec::ModeError::Busy));
        let pulls = bus.switches.get();
        bus.packet(
            0x7161,
            &[
                0x0401912c, 0x99111100, 0x99111100, 0x99111100, 0x99111100, 0x99111100, 0x99111100,
            ],
            0x67f4818d,
        );
        p.tick();
        assert_eq!(
            bus.tx.borrow()[0],
            [
                0x43, 0x12, 0x12, 0x12, 0x13, 0x86, 0x42, 0x10, 0xfa, 0xe8, 0x03, 0x13, 0xff, 0x14,
                0xfe, 0xa1
            ]
        );
        bus.packet(0x0161, &[], 0x4a38788f); // GoodCRC
        bus.packet(0x0363, &[], 0x96007b21); // Accept in the same FIFO
        p.tick();
        assert!(p.text().contains("pd_state=waiting_for_power"));
        assert!(!p.text().contains("pd_contract"));
        bus.packet(0x0566, &[], 0x02142a51);
        p.tick();
        assert!(p
            .text()
            .contains("pd_contract_mv=5000\npd_contract_ma=2500"));
        assert!(p.text().contains("vbus_out=0"));
        assert_eq!(bus.tx.borrow().len(), 1);
        assert!(bus.rx.borrow().is_empty());
        p.stop();
        assert_eq!(bus.bmc.get(), 0);
        assert_eq!(bus.switches.get(), pulls);
        assert!(!p.text().contains("pd_contract"));
        bus.packet(0x0566, &[], 0x02142a51); // stale before resume
        p.resume();
        p.tick();
        assert!(bus.rx.borrow().is_empty());
        assert!(p.text().contains("pd_state=waiting_for_capabilities"));
        assert_eq!(bus.bmc.get(), 0x24 | cc);
        bus.vbus.set(false);
        p.tick();
        assert_eq!(bus.bmc.get(), 0);
        assert!(!p.text().contains("pd_state"));
        tick(&mut p, 74);
        assert_eq!(bus.toggle.get(), 5);
    }
}

#[test]
fn pd_faults_silence_transmissions_and_invalidate_contracts() {
    for (inta, irq, status1, reason) in [
        (0x01, 0, 0, "power_reset"),
        (0, 0x80, 0, "power_reset"),
        (0x10, 0, 0, "tx_failed"),
        (0x20, 0, 0, "tx_failed"),
        (0, 0x02, 0, "tx_failed"),
        (0x80, 0, 0, "controller_fault"),
        (0, 0x08, 0, "controller_fault"),
        (0, 0, 0x10, "controller_fault"),
    ] {
        let (mut p, bus) = pd_attached(1);
        bus.packet(0x1161, &[0x0401912c], 0x27a9f477);
        p.tick();
        bus.packet(0x0161, &[], 0x4a38788f);
        bus.packet(0x0363, &[], 0x96007b21);
        bus.packet(0x0566, &[], 0x02142a51);
        p.tick();
        assert!(p.text().contains("pd_contract_ma=2500"));
        bus.packet(0x0768, &[], 0x729966f3); // Get_Sink_Cap pending during fault
        bus.inta.set(inta);
        bus.irq.set(irq);
        bus.status1.set(status1);
        tick(&mut p, 15);
        assert_eq!(bus.tx.borrow().len(), 1);
        assert!(p.text().contains(&format!("pd_state={reason}")));
        assert!(!p.text().contains("pd_contract"));
        assert_eq!(bus.bmc.get(), 0);
        assert_eq!(bus.power.get(), 7);
        assert!(!p.fast_poll());
    }
}

#[test]
fn pd_checks_framing_limits_and_bus_errors_before_sending() {
    for fault in ["crc", "sop_prime", "short", "tx", "overrun"] {
        let (mut p, bus) = pd_attached(2);
        match fault {
            "overrun" => {
                for _ in 0..12 {
                    bus.packet(0x0161, &[], 0x4a38788f);
                }
            }
            _ => bus.packet(0x1161, &[0x0401912c], 0x27a9f477),
        }
        match fault {
            "crc" => bus.rx.borrow_mut()[3] ^= 1,
            "sop_prime" => bus.rx.borrow_mut()[0] = 0xc0,
            "short" => bus.rx.borrow_mut().truncate(4),
            "tx" => bus.bad_write.set(Some(0x43)),
            _ => (),
        }
        p.tick();
        assert!(bus.tx.borrow().is_empty());
        assert_eq!(bus.bmc.get(), 0);
        assert!(p.text().contains("vbus_out=0"));
        assert!(p.text().contains(match fault {
            "short" | "tx" => "restarting detection",
            "overrun" => "pd_state=fifo_overrun",
            _ => "pd_state=bad_packet",
        }));
    }
}

#[test]
fn pd_failed_mode_switch_keeps_previous_role_policy_on_recovery() {
    let (mut p, bus) = pd_port();
    bus.bad_write.set(Some(8));
    assert!(matches!(p.set_pd_sink(false), Err(typec::ModeError::Io(_))));
    bus.bad_write.set(None);
    tick(&mut p, 50);
    assert!(p.pd_enabled());
    assert_eq!(bus.toggle.get(), 5);
    assert!(p.text().contains("vbus_out=0"));
}
