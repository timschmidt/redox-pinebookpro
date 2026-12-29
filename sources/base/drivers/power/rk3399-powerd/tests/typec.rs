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
use typec::DisplayRequest;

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
        pub other: Rc<Cell<Option<(bool, u8)>>>,
        pub vbus_level: Rc<Cell<u8>>,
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
                3 => self.bmc.get(),
                0x0b => self.power.get(),
                0x3d => self.togss.get() << 3,
                0x3e => self.inta.replace(0),
                0x3f => self.intb.replace(0),
                0x40 => {
                    let sw = self.switches.get();
                    let level = if self.mdac.get() & 0x40 != 0 {
                        assert_eq!(sw & 0x0c, 0, "VBUS and CC share the comparator");
                        self.vbus_level.get()
                    } else if let Some((cc2, level)) = self.other.get() {
                        if (sw & 8 != 0) == cc2 { level } else { self.cc.get() }
                    } else {
                        self.cc.get()
                    };
                    (u8::from(level > self.mdac.get() & 63) << 5)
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
                assert!(matches!(self.bmc.get(), 0x25 | 0x26 | 0xb5 | 0xb6));
                assert_eq!(data[6] & 0x20 != 0, self.bmc.get() & 0x10 != 0);
                assert_eq!(data[7] & 1 != 0, self.bmc.get() & 0x80 != 0);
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
use typec::{PdMode, TypeC};
use std::time::{Duration, Instant};

fn tick(p: &mut TypeC, count: u32) {
    for _ in 0..count {
        p.tick();
    }
}
fn sourcing() -> (TypeC, I2c) {
    let bus = I2c::default();
    let mut p = TypeC::new(bus.clone(), None, None).unwrap();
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
        let mut p = TypeC::new(bus.clone(), None, None).unwrap();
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
    let mut p = TypeC::new(bus.clone(), Some((0x040190fa, 1_000_000)), None).unwrap();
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
    let mut p = TypeC::new(bus.clone(), Some((0x040190fa, 1_000_000)), None).unwrap();
    assert!(!p.pd_enabled());
    assert_eq!(bus.toggle.get(), 3);
    p.set_pd(PdMode::Sink).unwrap();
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
        let mut p = TypeC::new(I2c::default(), limits, None).unwrap();
        assert_eq!(p.set_pd(PdMode::Sink), Err(ModeError::NoLimits));
        assert!(!p.pd_enabled());
    }
    let (mut p, bus) = pd_port();
    bus.vbus.set(true);
    assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
    bus.vbus.set(false);
    bus.togss.set(1);
    assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
    bus.cc.set(15);
    p.tick();
    assert!(p.text().contains("vbus_out=0"));
    assert_eq!(bus.switches.get(), 0);
    assert_eq!(bus.toggle.get(), 5);
    bus.togss.set(0);
    p.set_pd(PdMode::Off).unwrap();
    assert!(!p.fast_poll());
    bus.togss.set(1);
    tick(&mut p, 5);
    assert!(p.text().contains("vbus_out=1"));
    assert_eq!(p.set_pd(PdMode::Sink), Err(ModeError::Busy));
    assert!(p.text().contains("vbus_out=1"));
}

#[test]
fn pd_checked_wire_packets_and_lifetime_in_both_orientations() {
    for cc in [1, 2] {
        let (mut p, bus) = pd_attached(cc);
        assert_eq!(p.set_pd(PdMode::Off), Err(typec::ModeError::Busy));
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
    assert!(matches!(p.set_pd(PdMode::Off), Err(typec::ModeError::Io(_))));
    bus.bad_write.set(None);
    tick(&mut p, 50);
    assert!(p.pd_enabled());
    assert_eq!(bus.toggle.get(), 5);
    assert!(p.text().contains("vbus_out=0"));
}

fn source_port(cc2: bool) -> (TypeC, I2c, Instant) {
    let bus = I2c::default();
    let mut p = TypeC::new(bus.clone(), None, Some(0x0401908c)).unwrap();
    assert!(p.text().contains("pd_mode=off"));
    assert_eq!(p.stop_source(), Err(typec::ModeError::Busy));
    assert!(p.text().contains("source_max_ma_at_5v=1400"));
    p.set_pd(PdMode::Source).unwrap();
    assert_eq!(bus.toggle.get(), 0x27);
    assert!(p.fast_poll());
    bus.other.set(Some((!cc2, 63)));
    bus.cc.set(15);
    bus.togss.set(if cc2 { 2 } else { 1 });
    (p, bus, Instant::now())
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn raise_vbus(p: &mut TypeC, start: Instant) {
    for step in (0..120).step_by(4) {
        p.tick_at(start + ms(step));
        assert!(p.text().contains("vbus_out=0"));
    }
    p.tick_at(start + ms(120));
    assert!(p.text().contains("vbus_out=1"), "{}", p.text());
}

fn attached_source(cc2: bool) -> (TypeC, I2c, Instant) {
    let (mut p, bus, start) = source_port(cc2);
    raise_vbus(&mut p, start);
    assert_eq!(bus.bmc.get(), 0);
    bus.vbus_level.set(11);
    bus.vbus.set(true);
    let time = start + ms(132);
    p.tick_at(time);
    assert_eq!(bus.switches.get(), if cc2 { 0x88 } else { 0x44 });
    assert_eq!(bus.bmc.get(), if cc2 { 0xb6 } else { 0xb5 });
    assert_eq!(bus.mdac.get(), 38);
    assert!(p.text().contains("pd_mode=source"));
    assert!(p.text().contains("pd_state=source_start"));
    (p, bus, time)
}

#[test]
fn pd_source_requires_limits_a_single_stable_sink_and_discharged_vbus() {
    use typec::ModeError;
    for limits in [None, Some(0x0401908d), Some(0x0402d08c)] {
        let mut p = TypeC::new(I2c::default(), None, limits).unwrap();
        assert_eq!(p.set_pd(PdMode::Source), Err(ModeError::NoLimits));
    }
    for cc2 in [false, true] {
        for (active, other, level, present) in [
            (3, 63, 0, false), (63, 63, 0, false), (15, 3, 0, false),
            (15, 15, 0, false), (15, 63, 1, false), (15, 63, 0, true),
        ] {
            let (mut p, bus, time) = source_port(cc2);
            bus.other.set(Some((!cc2, other)));
            bus.cc.set(active);
            bus.vbus_level.set(level);
            bus.vbus.set(present);
            p.tick_at(time);
            assert!(p.text().contains("pd_state=unsafe_attach"), "{}", p.text());
            assert!(!p.fast_poll());
            assert!(p.text().contains("vbus_out=0"));
            assert_eq!(bus.bmc.get(), 0);
            assert!(bus.tx.borrow().is_empty());
        }
        for scenario in ["lost_rd", "late_voltage", "second_rd", "delay", "bus"] {
            let (mut p, bus, time) = source_port(cc2);
            p.tick_at(time);
            assert!(p.text().contains("checking sink"));
            assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
            for step in (4..120).step_by(4) {
                p.tick_at(time + ms(step));
            }
            match scenario {
                "lost_rd" => bus.cc.set(3),
                "late_voltage" => bus.vbus_level.set(4),
                "second_rd" => bus.other.set(Some((!cc2, 15))),
                "delay" => (),
                _ => bus.bad_write.set(Some(4)),
            }
            p.tick_at(time + ms(if scenario == "delay" { 201 } else { 120 }));
            assert!(!p.fast_poll());
            assert!(p.text().contains("vbus_out=0"));
        }
    }
}

#[test]
fn pd_source_rejects_bad_rails_before_advertising() {
    for (level, vbus) in [(0, false), (10, true), (13, true), (11, false)] {
        let (mut p, bus, time) = source_port(false);
        raise_vbus(&mut p, time);
        bus.vbus.set(vbus);
        bus.vbus_level.set(level);
        p.tick_at(time + ms(132));
        assert!(p.text().contains("pd_state=invalid_supply"));
        assert!(p.text().contains("vbus_out=0"));
        assert_eq!(bus.bmc.get(), 0);
        assert!(bus.tx.borrow().is_empty());
    }
}

#[test]
fn pd_source_wire_contract_and_one_shot_lifetime() {
    use typec::ModeError;
    for cc2 in [false, true] {
        let (mut p, bus, time) = attached_source(cc2);
        p.tick_at(time + ms(99));
        assert!(bus.tx.borrow().is_empty());
        p.tick_at(time + ms(100));
        assert_eq!(bus.tx.borrow()[0],
            [0x43, 0x12, 0x12, 0x12, 0x13, 0x86, 0x61, 0x11,
             0x8c, 0x90, 0x01, 0x04, 0xff, 0x14, 0xfe, 0xa1]);
        bus.packet(0x41, &[], 0xa8bb6cbb);
        bus.packet(0x1042, &[0x1301908c], 0x548b5caa);
        p.tick_at(time + ms(104));
        assert_eq!(&bus.tx.borrow()[1][5..8], &[0x82, 0x63, 3]);
        bus.packet(0x241, &[], 0x46b50d97);
        p.tick_at(time + ms(108));
        p.tick_at(time + ms(142));
        assert_eq!(bus.tx.borrow().len(), 2);
        p.tick_at(time + ms(144));
        assert_eq!(&bus.tx.borrow()[2][5..8], &[0x82, 0x66, 5]);
        assert!(!p.text().contains("pd_contract"));
        bus.packet(0x441, &[], 0xafd6a8a2);
        p.tick_at(time + ms(148));
        assert!(p.text().contains("pd_contract_mv=5000\npd_contract_ma=1000"));
        assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
        bus.cc.set(63);
        p.tick_at(time + ms(152));
        assert!(p.text().contains("pd_state=detached"));
        assert!(p.text().contains("vbus_out=0"));
        assert!(!p.text().contains("pd_contract"));
        assert_eq!(bus.bmc.get(), 0);
        assert_eq!(p.set_pd(PdMode::Source), Err(ModeError::Busy));
        assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
        bus.vbus.set(false);
        assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
        bus.vbus_level.set(0);
        bus.cc.set(15);
        assert_eq!(p.set_pd(PdMode::Off), Err(ModeError::Busy));
        bus.cc.set(63);
        p.set_pd(PdMode::Off).unwrap();
        assert!(!p.pd_enabled());
        assert_eq!(bus.toggle.get(), 3);
    }
}

#[test]
fn pd_source_faults_drop_the_switch_and_cannot_auto_restart() {
    for scenario in [
        "lost_supply", "vbus_changed", "reset", "tx_failed", "collision", "bad_crc",
        "controller_fault", "no_ack", "lost_bmc", "lost_pulls", "bus", "suspend", "stop",
    ] {
        let (mut p, bus, t) = attached_source(false);
        p.tick_at(t + ms(100));
        match scenario {
            "lost_supply" => bus.vbus.set(false),
            "vbus_changed" => bus.irq.set(0x80),
            "reset" => bus.inta.set(1),
            "tx_failed" => bus.inta.set(0x10),
            "collision" => bus.irq.set(2),
            "bad_crc" => bus.packet(0x41, &[], 0xa8bb6cba),
            "controller_fault" => bus.inta.set(0x80),
            "no_ack" => p.tick_at(t + ms(131)),
            "lost_bmc" => bus.bmc.set(0),
            "lost_pulls" => bus.switches.set(0),
            "stop" => p.stop_source().unwrap(),
            "bus" => {
                bus.bad_write.set(Some(3));
                bus.inta.set(1);
            }
            _ => {
                p.stop();
                p.resume();
            }
        }
        p.tick_at(t + ms(135));
        assert!(p.text().contains("vbus_out=0"), "{scenario}");
        assert!(!p.fast_poll(), "{scenario}");
        assert!(!p.text().contains("pd_contract"), "{scenario}");
        bus.vbus.set(false);
        bus.vbus_level.set(0);
        bus.bad_write.set(None);
        tick(&mut p, 100);
        assert!(p.text().contains("vbus_out=0"), "{scenario}");
        assert_eq!(bus.tx.borrow().len(), 1, "{scenario}");
    }
}

fn source_contract(cc2: bool) -> (TypeC, I2c, Instant) {
    let (mut p, bus, time) = attached_source(cc2);
    assert_eq!(p.display_request(DisplayRequest::Discover), Err(typec::ModeError::Busy));
    p.tick_at(time + ms(100));
    bus.packet(0x41, &[], 0xa8bb6cbb);
    bus.packet(0x1042, &[0x1301908c], 0x548b5caa);
    p.tick_at(time + ms(104));
    bus.packet(0x241, &[], 0x46b50d97);
    p.tick_at(time + ms(108));
    p.tick_at(time + ms(144));
    bus.packet(0x441, &[], 0xafd6a8a2);
    p.tick_at(time + ms(148));
    assert!(p.text().contains("pd_contract_mv=5000\npd_contract_ma=1000"));
    assert!(!p.text().contains("dp_state="));
    (p, bus, time + ms(148))
}

fn discovered_display(cc2: bool) -> (TypeC, I2c, Instant) {
    let (mut p, bus, t) = source_contract(cc2);
    let sent = |index: usize, header: u16, object: u32| {
        let tx = bus.tx.borrow();
        let packet = &tx[index];
        assert_eq!(&packet[..6], &[0x43, 0x12, 0x12, 0x12, 0x13, 0x86]);
        assert_eq!(packet[6..8], header.to_le_bytes());
        assert_eq!(packet[8..12], object.to_le_bytes());
        assert_eq!(&packet[12..], &[0xff, 0x14, 0xfe, 0xa1]);
    };
    p.display_request(DisplayRequest::Discover).unwrap();
    assert_eq!(p.display_request(DisplayRequest::Discover), Err(typec::ModeError::Busy));
    assert_eq!(bus.tx.borrow().len(), 3);
    p.tick_at(t + ms(4));
    sent(3, 0x176f, 0xff008001);
    bus.packet(0x641, &[], 0x41d8c98e);
    bus.packet(0x424f, &[0xff008041, 0x54001234, 0, 0x56780001], 0x42b5f551);
    p.tick_at(t + ms(8));
    assert!(p.text().contains("partner_vid=1234\npartner_pid=5678"));
    sent(4, 0x196f, 0xff008002);
    bus.packet(0x841, &[], 0xa660e489);
    bus.packet(0x244f, &[0xff008042, 0x1234ff01], 0x345bde2d);
    p.tick_at(t + ms(12));
    sent(5, 0x1b6f, 0xff018003);
    bus.packet(0xa41, &[], 0x486e85a5);
    bus.packet(0x364f, &[0xff018043, 0x000c0046, 0x000c0045], 0x6fd4d3ca);
    p.tick_at(t + ms(16));
    assert!(p.text().contains("dp_state=available"));
    assert!(p.text().contains("dp_mode=2\ndp_sink_pins=CD"), "{}", p.text());
    p.tick_at(t + ms(60));
    assert_eq!(bus.tx.borrow().len(), 6); // no Enter Mode
    assert!(p.text().contains("pd_contract_ma=1000"));
    (p, bus, t + ms(60))
}

#[test]
fn discover_display_uses_existing_dfp_contract_and_message_ids() {
    for cc2 in [false, true] {
        let (mut p, bus, t) = discovered_display(cc2);
        bus.cc.set(63);
        p.tick_at(t + ms(4));
        assert!(!p.text().contains("dp_state="));
        assert_eq!(p.display_request(DisplayRequest::Discover), Err(typec::ModeError::Busy));
    }
}

#[test]
fn discovery_does_not_energize_the_port_or_survive_a_change_of_partner() {
    let (mut sink, bus) = pd_attached(1);
    assert_eq!(sink.display_request(DisplayRequest::Discover), Err(typec::ModeError::Busy));
    assert!(bus.tx.borrow().is_empty());
    for fault in ["detach", "soft_reset", "timeout", "no_ack"] {
        let (mut p, bus, t) = source_contract(false);
        p.display_request(DisplayRequest::Discover).unwrap();
        if fault == "detach" {
            bus.cc.set(63);
        }
        p.tick_at(t + ms(4));
        if fault == "detach" {
            assert_eq!(bus.tx.borrow().len(), 3);
            assert!(p.text().contains("vbus_out=0"));
            continue;
        }
        if fault != "no_ack" {
            bus.packet(0x641, &[], 0x41d8c98e);
        }
        if fault == "soft_reset" {
            bus.packet(0x24d, &[], 0xea00429b);
        }
        p.tick_at(t + ms(8));
        if fault == "soft_reset" {
            assert!(!p.text().contains("dp_state="));
            assert!(!p.text().contains("pd_contract"));
            continue;
        }
        p.tick_at(t + ms(40));
        if fault == "timeout" {
            assert!(p.text().contains("dp_state=no_response"));
            assert!(p.text().contains("pd_contract_ma=1000"));
        } else {
            assert!(p.text().contains("pd_state=no_goodcrc"));
            assert!(p.text().contains("vbus_out=0"));
        }
    }
}

#[test]
fn two_lane_configuration_attention_and_exit_share_the_pd_fifo() {
    for cc2 in [false, true] {
        let (mut p, bus, t) = discovered_display(cc2);
        p.display_request(DisplayRequest::Enter).unwrap();
        assert_eq!(p.display_request(DisplayRequest::Discover), Err(typec::ModeError::Busy));
        p.tick_at(t + ms(4));
        // The discovered mode was at position 2. Acknowledge IDs 6,
        // 7 and 0 in order to cross the three-bit MessageID wrap.
        assert_eq!(&bus.tx.borrow()[6][5..12], &[0x86, 0x6f, 0x1d, 4, 0x82, 1, 0xff]);
        bus.packet(0xc41, &[], 0xa10d2090);
        bus.packet(0x184f, &[0xff018244], 0xdd821b11);
        p.tick_at(t + ms(8));
        assert_eq!(&bus.tx.borrow()[7][5..],
            &[0x8a, 0x6f, 0x2f, 0x10, 0x82, 1, 0xff, 1, 0, 0, 0, 0xff, 0x14, 0xfe, 0xa1]);
        bus.packet(0xe41, &[], 0x4f0341bc);
        bus.packet(0x2a4f, &[0xff018250, 0x82], 0x97235ee2);
        p.tick_at(t + ms(12));
        assert_eq!(&bus.tx.borrow()[8][5..16],
            &[0x8a, 0x6f, 0x21, 0x11, 0x82, 1, 0xff, 6, 8, 0, 0]);
        assert!(!p.text().contains("dp_pin="));
        bus.packet(0x41, &[], 0xa8bb6cbb);
        bus.packet(0x1c4f, &[0xff018251], 0x4fc51a7c);
        p.tick_at(t + ms(16));
        assert!(p.display_active());
        let session = p.text().lines()
            .find_map(|s| s.strip_prefix("dp_session=").map(str::to_owned)).unwrap();
        assert_ne!(session.parse::<u64>().unwrap(), 0);
        assert_eq!(p.display_session(), session.parse::<u64>().ok());
        assert!(p.text().contains("dp_state=configured\ndp_pin=D\ndp_hpd=1\ndp_irq_count=0"));
        for dt in [20, 24] {
            bus.packet(0x2e4f, &[0xff018206, 0x182], 0x58449f98);
            p.tick_at(t + ms(dt));
            assert!(p.text().contains("dp_hpd=1\ndp_irq_count=1"));
        }
        bus.packet(0x204f, &[0xff018206, 2], 0x7c1d9806);
        p.tick_at(t + ms(28));
        assert!(p.text().contains("dp_hpd=0\ndp_irq_count=1"));
        assert_eq!(p.display_session(), None);
        assert!(p.text().contains(&format!("dp_session={session}\n")));
        assert_eq!(bus.tx.borrow().len(), 9);
        p.display_request(DisplayRequest::Exit).unwrap();
        assert!(!p.text().contains("dp_pin="));
        assert!(!p.text().contains("dp_session="));
        assert!(p.display_active());
        p.tick_at(t + ms(32));
        assert_eq!(&bus.tx.borrow()[9][5..16],
            &[0x8a, 0x6f, 0x23, 0x11, 0x82, 1, 0xff, 0, 0, 0, 0]);
        bus.packet(0x241, &[], 0x46b50d97);
        bus.packet(0x124f, &[0xff018251], 0xf0f5a41d);
        p.tick_at(t + ms(36));
        assert_eq!(&bus.tx.borrow()[10][5..12], &[0x86, 0x6f, 0x15, 5, 0x82, 1, 0xff]);
        bus.packet(0x441, &[], 0xafd6a8a2);
        bus.packet(0x144f, &[0xff018245], 0xa0ce9175);
        p.tick_at(t + ms(40));
        assert!(p.text().contains("dp_state=exited"));
        assert!(!p.display_active());
        assert!(p.text().contains("pd_contract_ma=1000"));
        assert!(p.display_request(DisplayRequest::Enter).is_ok());
    }
}

#[test]
fn ambiguous_partner_mode_disarms_the_one_shot_supply() {
    for reset in [false, true] {
        let (mut p, bus, t) = discovered_display(false);
        p.display_request(DisplayRequest::Enter).unwrap();
        p.tick_at(t + ms(4));
        bus.packet(0xc41, &[], 0xa10d2090);
        p.tick_at(t + ms(8));
        if reset {
            bus.packet(0x84d, &[], 0x0ad5ab85);
            p.tick_at(t + ms(12));
            assert!(p.text().contains("pd_state=dp_reset"));
        } else {
            p.tick_at(t + ms(107));
            assert_eq!(bus.tx.borrow().len(), 7);
            p.tick_at(t + ms(108));
            p.tick_at(t + ms(112));
            assert_eq!(&bus.tx.borrow()[7][8..12], &[5, 0x82, 1, 0xff]);
            bus.packet(0xe41, &[], 0x4f0341bc);
            bus.packet(0x184f, &[0xff018285], 0x13739272);
            p.tick_at(t + ms(116));
            assert!(p.text().contains("pd_state=dp_exit_failed"));
        }
        assert!(p.text().contains("vbus_out=0"));
        assert!(!p.text().contains("dp_pin="));
        assert_eq!(bus.bmc.get(), 0);
    }
}
