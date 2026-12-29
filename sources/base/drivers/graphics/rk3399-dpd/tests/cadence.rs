//! rustc --edition=2021 --test tests/cadence.rs -o /tmp/dpd && /tmp/dpd
#[path = "../src/controller.rs"]
mod controller;

use controller::{Bus, Controller, Link, FIRMWARE_SIZE};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

#[derive(Default)]
struct Device {
    tx: RefCell<Vec<u8>>,
    rx: RefCell<VecDeque<u8>>,
    writes: RefCell<Vec<(usize, u32)>>,
    time: Cell<u64>,
    busy: Cell<bool>,
    alive: Cell<bool>,
}

impl Bus for &Device {
    fn read(&self, reg: usize) -> u32 {
        match reg {
            8 => self.busy.get() as u32,
            12 => self.rx.borrow().is_empty() as u32,
            20 => self.rx.borrow_mut().pop_front().unwrap().into(),
            24 => self.alive.get() as u32,
            28 => 1,
            32 => 3,
            36 => 0x22,
            40 => 0x33,
            _ => panic!("unexpected read {reg:x}"),
        }
    }
    fn write(&self, reg: usize, value: u32) {
        if reg == 16 {
            self.tx.borrow_mut().push(value.try_into().unwrap());
        } else {
            self.writes.borrow_mut().push((reg, value));
        }
    }
    fn micros(&self) -> u64 {
        self.time.get()
    }
    fn delay(&self, us: u64) {
        self.time.set(self.time.get() + us);
    }
}

fn image() -> Vec<u8> {
    let mut data = vec![0; FIRMWARE_SIZE];
    for (i, n) in [98320u32, 16, 65536, 32768].into_iter().enumerate() {
        data[4 * i..4 * (i + 1)].copy_from_slice(&n.to_le_bytes());
    }
    data[16..20].copy_from_slice(&[1, 2, 3, 4]);
    data[65552] = 9;
    data[FIRMWARE_SIZE - 1] = 8;
    data
}

impl Device {
    fn reply(&self, op: u8, module: u8, data: &[u8]) {
        let mut queue = self.rx.borrow_mut();
        queue.extend([op, module]);
        queue.extend((data.len() as u16).to_be_bytes());
        queue.extend(data);
    }
    fn start(&self) -> Controller<&Self> {
        self.alive.set(true);
        self.reply(1, 10, &[1]);
        let (tx, version) = Controller::boot(self, &image()).unwrap();
        assert_eq!(version, 0x33220301);
        assert_eq!(self.tx.take(), [1, 10, 0, 1, 1, 5, 1, 0, 5, 3, 0, 0, 0, 0]);
        tx
    }
}

#[test]
fn validate_all_lengths_before_any_mmio() {
    let bus = Device::default();
    for index in [0, 4, 8, 12] {
        let mut corrupt = image();
        corrupt[index] ^= 0x80;
        assert!(Controller::boot(&bus, &corrupt).is_err());
    }
    for len in [0, 15, 16, FIRMWARE_SIZE - 1] {
        assert!(Controller::boot(&bus, &image()[..len]).is_err());
    }
    assert!(bus.writes.borrow().is_empty());
}

#[test]
fn firmware_loading_and_standby_use_the_correct_memory_windows() {
    let bus = Device::default();
    let mut tx = bus.start();
    let writes = bus.writes.take();
    let reset = writes.iter().position(|w| *w == (0, 7)).unwrap();
    assert_eq!(writes[reset + 1], (0x10000, 0x04030201));
    assert_eq!(writes[reset + 16385], (0x20000, 9));
    assert_eq!(writes[reset + 24576], (0x27ffc, 8 << 24));
    assert_eq!(writes[reset + 24577], (0, 0));
    bus.reply(1, 10, &[0]);
    tx.standby().unwrap();
    assert_eq!(bus.tx.take(), [1, 10, 0, 1, 0]);
    drop(tx);
    assert_eq!(bus.writes.take(), [(0, 1)]);
}

#[test]
fn watchdog_fifo_and_partial_replies_are_bounded() {
    let bus = Device::default();
    assert!(Controller::boot(&bus, &image()).is_err());
    assert_eq!(bus.time.get(), 1_000_000);
    assert_eq!(bus.writes.take().last(), Some(&(0, 1)));
    for full in [false, true] {
        let bus = Device::default();
        let mut tx = bus.start();
        bus.busy.set(full);
        bus.rx.borrow_mut().extend([17, 1, 0, 1]);
        assert!(tx.host(false).is_err());
        assert_eq!(bus.time.get(), 500_000);
        let sent = bus.tx.take();
        assert_eq!(sent.is_empty(), full);
        assert!(tx.standby().is_err());
        assert!(bus.tx.take().is_empty());
    }
}

#[test]
fn configure_only_two_lanes_and_swap_the_correct_pair() {
    for reverse in [false, true] {
        let bus = Device::default();
        let mut tx = bus.start();
        bus.reply(17, 1, &[1]);
        tx.host(reverse).unwrap();
        let mapping = if reverse { 0xe4 } else { 0x1b };
        assert_eq!(
            bus.tx.take(),
            [
                17, 1, 0, 0, 1, 1, 0, 8, 20, 18, 2, 3, 15, 0, mapping, 1, 6, 1, 0, 6, 0x28, 0x0c,
                0, 0, 0, 3,
            ]
        );
    }
    let bus = Device::default();
    let mut tx = bus.start();
    bus.reply(17, 1, &[0]);
    assert!(tx.host(false).is_err());
    assert_eq!(bus.tx.take(), [17, 1, 0, 0]);
}

#[test]
fn discard_malformed_headers_without_trusting_the_response_size() {
    for header in [[3, 10, 0, 6], [17, 1, 0, 6], [3, 1, 255, 255]] {
        let bus = Device::default();
        let mut tx = bus.start();
        bus.rx.borrow_mut().extend(header);
        assert!(tx.dpcd::<1>(0).is_err());
        assert_eq!(bus.time.get(), 0);
        assert!(tx.standby().is_err());
    }
}

#[test]
fn aux_reply_must_match_address_length_edid_segment_and_checksum() {
    let bus = Device::default();
    let mut tx = bus.start();
    assert!(tx.dpcd::<17>(0).is_err());
    assert!(tx.dpcd::<2>(0xfffff).is_err());
    assert!(bus.tx.take().is_empty());
    bus.reply(3, 1, &[0, 1, 0, 2, 0, 1]);
    assert_eq!(tx.dpcd::<1>(0x200).unwrap(), [1]);
    assert_eq!(bus.tx.take(), [3, 1, 0, 5, 0, 1, 0, 2, 0]);
    bus.reply(3, 1, &[0, 1, 0, 2, 1, 9]);
    assert!(tx.dpcd::<1>(0x200).is_err());
    let mut reply = [0u8; 130];
    reply[0] = 128;
    reply[3..9].fill(255);
    reply[129] = 6;
    bus.reply(2, 1, &reply);
    assert!(tx.edid(0).is_ok());
    bus.reply(2, 1, &reply);
    assert!(tx.edid(2).is_err());
    reply[129] = 0;
    bus.reply(2, 1, &reply);
    assert!(tx.edid(0).is_err());
    assert!(bus.rx.borrow().is_empty());
}

#[test]
fn training_requires_sink_alignment_and_an_intact_lease() {
    for lanes in [1, 2, 4] {
        let bus = Device::default();
        let mut tx = bus.start();
        bus.reply(10, 1, &[0, 4]);
        bus.reply(10, 1, &[0, 8]);
        bus.reply(11, 1, &[20, lanes, 0, 0, 0, 0, 0, 0, 0, 0]);
        bus.reply(3, 1, &[0, 3, 0, 2, 2, 0x77, 0, 1]);
        let result = tx.train(|| Ok(()));
        if lanes == 4 {
            assert!(result.is_err());
        } else {
            let link = Link {
                symbol_khz: 540_000,
                lanes,
            };
            assert_eq!(result.unwrap(), link);
            bus.reply(3, 1, &[0, 3, 0, 2, 2, 7, 0, 0]);
            assert!(tx.check_link(link).is_err());
        }
        assert_eq!(bus.time.get(), 40_000);
    }
    let bus = Device::default();
    let mut tx = bus.start();
    assert!(tx.train(|| Err("revoked".into())).is_err());
    assert!(bus.tx.take().is_empty());
    bus.reply(10, 1, &[0, 0x28]);
    assert!(tx.train(|| Ok(())).is_err());
    for _ in 0..25 {
        bus.reply(10, 1, &[0, 0]);
    }
    assert!(tx.train(|| Ok(())).is_err());
    assert_eq!(bus.time.get(), 520_000);
}
