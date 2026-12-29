//! Standalone tests using the real sector updater and a byte-addressed NOR.
extern crate self as common;
use std::cell::RefCell;

#[path = "../src/nor.rs"]
mod nor;
use nor::{Nor, SECTOR};

#[derive(Default)]
struct Device {
    held: bool,
    legacy: bool,
    deny: bool,
    counter_error: bool,
    generation: u64,
    resets: usize,
    reset_error: bool,
    id: [u8; 3],
    bytes: Vec<u8>,
    commands: Vec<u8>,
    wel: bool,
    busy_polls: usize,
    fail_before: Option<u8>,
    fail_after: Option<u8>,
    bad_write: bool,
}

thread_local! {
    static HW: RefCell<Device> = RefCell::new(Device {
        bytes: vec![0xff; 1 << 16],
        id: [0xc8, 0x40, 0x10],
        ..Device::default()
    });
}

mod resume {
    use super::HW;
    use std::io::{ErrorKind, Result};

    pub struct SuspendLock;
    pub struct SuspendGuard(bool);
    pub struct ResumeWatch(u64);
    impl SuspendLock {
        pub fn open() -> Result<Self> {
            Ok(Self)
        }
        pub fn supported(&self) -> bool {
            HW.with_borrow(|h| !h.legacy)
        }
        pub fn hold(&self) -> Result<SuspendGuard> {
            HW.with_borrow_mut(|h| {
                if h.deny {
                    return Err(ErrorKind::ResourceBusy.into());
                }
                assert!(!h.held, "nested suspend hold");
                h.held = !h.legacy;
                Ok(SuspendGuard(h.held))
            })
        }
    }
    impl Drop for SuspendGuard {
        fn drop(&mut self) {
            HW.with_borrow_mut(|h| {
                assert_eq!(h.held, self.0);
                assert_eq!(h.busy_polls, 0, "dropped hold while WIP");
                h.held = false;
            });
        }
    }
    impl ResumeWatch {
        pub fn open() -> Result<Self> {
            HW.with_borrow(|h| {
                assert!(h.held || h.legacy);
                Ok(Self(h.generation))
            })
        }
        pub fn try_resumed(&mut self) -> Result<u64> {
            HW.with_borrow(|h| {
                assert!(h.held || h.legacy);
                if h.counter_error {
                    return Err(ErrorKind::InvalidData.into());
                }
                Ok(h.generation
                    .wrapping_sub(std::mem::replace(&mut self.0, h.generation)))
            })
        }
    }
}

mod spi {
    use super::{HW, SECTOR};

    pub struct Spi {
        pub hz: u32,
    }
    impl Spi {
        pub fn fifo_depth(&self) -> usize {
            32
        }

        pub fn restore(&mut self) -> Result<(), String> {
            HW.with_borrow_mut(|h| {
                assert!(h.held);
                h.resets += 1;
                if h.reset_error {
                    Err("reset failed".into())
                } else {
                    Ok(())
                }
            })
        }

        pub fn transfer(&mut self, cs: u8, tx: &[u8], rx: &mut [u8]) -> Result<(), String> {
            assert_eq!(cs, 0);
            HW.with_borrow_mut(|h| {
                assert!(h.held || h.legacy);
                let cmd = tx[0];
                h.commands.push(cmd);
                if h.busy_polls > 0 {
                    assert_eq!(cmd, 5, "only RDSR while busy");
                }
                if h.fail_before == Some(cmd) {
                    h.fail_before = None;
                    return Err("dropped transfer".into());
                }
                let addr =
                    || usize::from(tx[1]) << 16 | usize::from(tx[2]) << 8 | usize::from(tx[3]);
                match cmd {
                    0x9f => rx.copy_from_slice(&h.id),
                    0x03 => rx.copy_from_slice(&h.bytes[addr()..][..rx.len()]),
                    0x05 => {
                        rx[0] = u8::from(h.busy_polls != 0) | u8::from(h.wel) << 1;
                        h.busy_polls = h.busy_polls.saturating_sub(1);
                    }
                    0x06 => {
                        assert!(!h.wel);
                        h.wel = true;
                    }
                    0x04 => {
                        assert!(h.wel);
                        h.wel = false;
                    }
                    0x20 | 0x02 => {
                        assert!(h.wel && h.held);
                        h.wel = false;
                        h.busy_polls = 2;
                        let offset = addr();
                        if cmd == 0x20 {
                            assert_eq!(offset % SECTOR, 0);
                            h.bytes[offset..][..SECTOR].fill(0xff);
                        } else {
                            assert_eq!(offset % 256, 0);
                            assert_eq!(tx.len(), 4 + 256);
                            for (dst, value) in h.bytes[offset..].iter_mut().zip(&tx[4..]) {
                                *dst &= *value;
                            }
                            if h.bad_write {
                                h.bytes[offset] ^= 1;
                            }
                        }
                    }
                    _ => panic!("unexpected opcode {cmd:#x}"),
                }
                if h.fail_after == Some(cmd) {
                    h.fail_after = None;
                    return Err("lost response".into());
                }
                Ok(())
            })
        }
    }
}

fn probe() -> Result<Nor, String> {
    Nor::probe(0, || {
        HW.with_borrow(|h| assert!(h.held || h.legacy));
        Ok(spi::Spi { hz: 9_900_000 })
    })
}

#[test]
fn preserves_adjacent_data_and_skips_unchanged_pages() {
    let mut nor = probe().unwrap();
    assert!(nor.describe().contains("manufacturer=GigaDevice"));
    let mut expected = vec![0xff; nor.size];
    for (at, bytes) in [
        (2, &[0x88][..]),
        (SECTOR - 1, &[0, 0x70]),
        (SECTOR - 1, &[0, 0x70]),
    ] {
        nor.write(at, bytes).unwrap();
        expected[at..][..bytes.len()].copy_from_slice(bytes);
    }
    assert_eq!((nor.programmed, nor.erased), (3, 0));
    nor.write(SECTOR - 1, &[0xff, 0x30]).unwrap();
    expected[SECTOR - 1..=SECTOR].copy_from_slice(&[0xff, 0x30]);
    assert_eq!((nor.programmed, nor.erased), (5, 1));
    HW.with_borrow(|h| {
        assert_eq!(h.bytes, expected);
        assert!(!h.held && !h.wel);
    });
}

#[test]
fn no_partial_or_wrapped_writes() {
    let mut nor = probe().unwrap();
    HW.with_borrow_mut(|h| h.commands.clear());
    for addr in [nor.size - 1, nor.size, usize::MAX] {
        assert!(nor.write(addr, &[1, 2]).is_err());
        assert!(nor.read(addr, &mut [0; 2]).is_err());
    }
    nor.write(nor.size, &[]).unwrap();
    HW.with_borrow(|h| assert!(h.commands.is_empty()));
    nor.write(nor.size - 1, &[1]).unwrap();
}

#[test]
fn failed_holds_and_counter_reads_prevent_transfers() {
    HW.with_borrow_mut(|h| h.deny = true);
    assert!(probe().is_err());
    HW.with_borrow_mut(|h| h.deny = false);
    let mut nor = probe().unwrap();
    HW.with_borrow_mut(|h| {
        h.commands.clear();
        h.deny = true;
    });
    assert!(nor.write(0, &[0]).is_err());
    HW.with_borrow_mut(|h| {
        h.deny = false;
        h.counter_error = true;
    });
    assert!(nor.read(0, &mut [0]).is_err());
    HW.with_borrow(|h| assert!(h.commands.is_empty() && !h.held));
}

#[test]
fn reset_failure_and_id_mismatch_stay_pending_without_another_resume() {
    let mut nor = probe().unwrap();
    let id = HW.with_borrow_mut(|h| {
        h.generation += 1;
        h.reset_error = true;
        h.commands.clear();
        h.id
    });
    assert!(nor.write(0, &[0]).is_err());
    HW.with_borrow_mut(|h| {
        h.reset_error = false;
        h.id[0] ^= 1;
    });
    for _ in 0..2 {
        assert!(nor.write(0, &[0]).unwrap_err().contains("ID changed"));
    }
    HW.with_borrow_mut(|h| {
        assert!(h.commands.iter().all(|&cmd| matches!(cmd, 0x05 | 0x9f)));
        h.id = id;
    });
    nor.write(0, &[0]).unwrap();
    nor.read(0, &mut [0]).unwrap();
    HW.with_borrow(|h| assert_eq!(h.resets, 4));
}

#[test]
fn abandoned_program_disarms_the_write_latch() {
    let mut nor = probe().unwrap();
    for (before, after) in [(None, Some(6)), (Some(2), None)] {
        HW.with_borrow_mut(|h| {
            h.fail_before = before;
            h.fail_after = after;
        });
        assert!(nor.write(0, &[0]).is_err());
        HW.with_borrow(|h| {
            assert!(!h.held && !h.wel);
            assert_eq!(h.bytes[0], 0xff);
            assert!(h.commands.ends_with(&[4, 5]));
        });
    }
}

#[test]
fn lost_program_and_erase_replies_poll_until_idle_without_replay() {
    let mut nor = probe().unwrap();
    for (opcode, byte) in [(2, 0), (0x20, 0xff)] {
        HW.with_borrow_mut(|h| h.fail_after = Some(opcode));
        assert!(nor.write(0, &[byte]).unwrap_err().contains("lost response"));
        HW.with_borrow(|h| {
            assert_eq!(h.commands.iter().filter(|&&x| x == opcode).count(), 1);
            assert_eq!(h.bytes[0], byte);
            assert!(!h.held && !h.wel);
        });
    }
}

#[test]
fn verify_detects_corruption_and_next_request_rechecks_identity() {
    let mut nor = probe().unwrap();
    HW.with_borrow_mut(|h| h.bad_write = true);
    assert!(nor
        .write(0x123, &[0])
        .unwrap_err()
        .contains("verify failed at 0x100"));
    nor.read(0, &mut [0]).unwrap();
    HW.with_borrow(|h| assert_eq!(h.resets, 1));
}

#[test]
fn counter_only_kernels_can_still_read_but_cannot_begin_an_erase() {
    HW.with_borrow_mut(|h| h.legacy = true);
    let mut nor = probe().unwrap();
    nor.read(0, &mut [0]).unwrap();
    assert!(nor.write(0, &[0]).is_err());
    HW.with_borrow(|h| assert!(!h.commands.contains(&6)));
}
