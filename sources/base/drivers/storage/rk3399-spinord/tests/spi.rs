//! Host tests run the driver's byte shifter against a small loopback FIFO.
use std::cell::RefCell;
use std::collections::VecDeque;

#[path = "../src/spi.rs"]
mod spi;

fn setup_spi1() -> Result<u32, String> {
    Ok(48_000_000)
}

#[test]
fn restore_recalculates_the_divider_for_the_current_input() {
    let mut spi = controller();
    spi.restore().unwrap();
    assert_eq!(spi.hz, 8_000_000);
    deselected();
}

#[derive(Default)]
struct Controller {
    enabled: bool,
    selected: u32,
    threshold: u32,
    baud: u32,
    rx: VecDeque<u8>,
    tx: Vec<u8>,
    bad_divider: bool,
    stale: bool,
    busy: bool,
    drop_rx: bool,
}

thread_local! {
    static HW: RefCell<Controller> = RefCell::default();
}

mod hw {
    use super::HW;

    pub struct Mmio;

    impl Mmio {
        pub fn map(_: usize, len: usize, write: bool) -> Result<Self, String> {
            assert_eq!(len, 0x1000);
            assert!(write);
            Ok(Self)
        }

        pub fn r32(&self, reg: usize) -> u32 {
            HW.with_borrow_mut(|hw| match reg {
                0x10 => {
                    if hw.bad_divider {
                        0
                    } else {
                        hw.baud
                    }
                }
                0x14 => hw.threshold,
                0x20 => {
                    if hw.stale {
                        u32::MAX
                    } else {
                        hw.rx.len() as u32
                    }
                }
                0x24 => hw.busy.into(),
                0x800 => hw.rx.pop_front().expect("RX empty").into(),
                _ => panic!("unexpected read {reg:#x}"),
            })
        }

        pub fn w32(&self, reg: usize, value: u32) {
            HW.with_borrow_mut(|hw| match reg {
                0x00 | 0x2c | 0x3c => assert!(!hw.enabled),
                0x08 => {
                    hw.enabled = value != 0;
                    if !hw.enabled {
                        hw.rx.clear();
                    }
                }
                0x0c => {
                    assert!(!hw.enabled);
                    hw.selected = value;
                }
                0x10 => hw.baud = value & 0xfffe,
                0x14 => hw.threshold = value & 31,
                0x400 => {
                    assert!(hw.enabled && matches!(hw.selected, 1 | 2));
                    assert!(hw.rx.len() < 32);
                    hw.tx.push(value as u8);
                    if !hw.drop_rx {
                        hw.rx.push_back((value as u8) ^ 0xa5);
                    }
                }
                _ => panic!("unexpected write {reg:#x}"),
            });
        }
    }
}

fn controller() -> spi::Spi {
    spi::Spi::new(0xff1d_0000, 99_000_000, 10_000_000).unwrap()
}

fn deselected() {
    HW.with_borrow(|hw| {
        assert!(!hw.enabled);
        assert_eq!(hw.selected, 0);
        assert!(hw.rx.is_empty());
    });
}

#[test]
fn clock_never_exceeds_limit() {
    assert_eq!(controller().hz, 9_900_000);
    assert_eq!(spi::Spi::new(0, 100, 12).unwrap().hz, 10);
    assert_eq!(spi::Spi::new(0, 100, 100).unwrap().hz, 50);
    assert_eq!(spi::Spi::new(0, 65534, 1).unwrap().hz, 1);
    for (input, limit) in [(0, 1), (1, 0), (65535, 1), (u32::MAX, 1)] {
        assert!(spi::Spi::new(0, input, limit).is_err());
    }
    HW.with_borrow_mut(|hw| hw.bad_divider = true);
    assert!(spi::Spi::new(0, 100, 10).is_err());
    deselected();
}

#[test]
fn clocks_only_requested_bytes_with_cs_asserted() {
    let mut spi = controller();
    assert_eq!(spi.fifo_depth(), 32);
    let tx: Vec<u8> = (0..97).collect();
    let mut rx = [0; 65];
    spi.transfer(1, &tx, &mut rx).unwrap();
    assert_eq!(rx, [0x5a; 65]);
    HW.with_borrow(|hw| assert_eq!(hw.tx, [tx, vec![0xff; 65]].concat()));
    deselected();
}

#[test]
fn stale_fifo_and_invalid_cs_clock_no_command() {
    let mut spi = controller();
    for cs in [2, 32, 255] {
        assert!(spi.transfer(cs, &[6], &mut []).is_err());
    }
    HW.with_borrow_mut(|hw| hw.stale = true);
    assert!(spi.transfer(0, &[6], &mut []).is_err());
    HW.with_borrow(|hw| assert!(hw.tx.is_empty()));
    deselected();
}

#[test]
fn rx_timeout_resets_the_controller_for_retry() {
    let mut spi = controller();
    HW.with_borrow_mut(|hw| hw.drop_rx = true);
    assert!(spi
        .transfer(0, &[5], &mut [0])
        .unwrap_err()
        .contains("receive"));
    deselected();
    HW.with_borrow_mut(|hw| hw.drop_rx = false);
    spi.transfer(0, &[5], &mut [0]).unwrap();
    deselected();
}

#[test]
fn busy_after_final_byte_is_a_transfer_error() {
    let mut spi = controller();
    HW.with_borrow_mut(|hw| hw.busy = true);
    assert!(spi.transfer(0, &[6], &mut []).unwrap_err().contains("busy"));
    deselected();
}
