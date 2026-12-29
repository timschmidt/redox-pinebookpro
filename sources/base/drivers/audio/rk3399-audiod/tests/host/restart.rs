//! Run the production I2S and PL330 recovery against simulated registers.
//! rustc --edition=2021 --test tests/host/restart.rs -o /tmp/audio-restart
#![allow(dead_code, unused_imports)]

extern crate self as log;
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
pub use info as warn;

use std::cell::RefCell;
use std::collections::HashMap;

#[path = "../../src/hw.rs"]
mod hw;
#[path = "../../src/pl330.rs"]
mod pl330;
#[path = "../../src/restart.rs"]
mod restart;

const DMAC: usize = 0xff6d_0000;
const REQUESTS: u32 = (1 << 8) | (1 << 24);

#[derive(Debug, PartialEq)]
enum Event {
    Kill(usize),
    Clear,
    Go(usize, u32),
    Capture,
    Start,
}
use Event::*;

#[derive(Default)]
struct Board {
    regs: HashMap<usize, u32>,
    codec: HashMap<u8, u8>,
    events: Vec<Event>,
    stuck: Option<usize>,
    fault: Option<usize>,
    rx_busy: bool,
    no_codec: bool,
    mic_error: bool,
}
thread_local! {
    static BOARD: RefCell<Board> = RefCell::default();
}
fn board<T>(f: impl FnOnce(&mut Board) -> T) -> T {
    BOARD.with(|b| f(&mut b.borrow_mut()))
}

mod mmio {
    use super::*;
    pub fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
        ((mask << 16) | (val & mask)) << shift
    }
    pub struct Mmio(usize);
    impl Mmio {
        pub fn map(base: usize, _: usize, _: bool) -> Result<Self, String> {
            Ok(Self(base))
        }
        pub fn r32(&self, off: usize) -> u32 {
            board(|b| *b.regs.get(&(self.0 + off)).unwrap_or(&0))
        }
        pub fn w32(&self, off: usize, v: u32) {
            board(|b| {
                b.regs.insert(self.0 + off, v);
                match (self.0, off) {
                    (DMAC, 0xd04) => {
                        assert_eq!(b.regs[&(hw::I2S1 + 0x10)] & REQUESTS, 0);
                        assert_eq!(b.regs[&(hw::I2S1 + 0x1c)], 0);
                        let insn = b.regs[&(DMAC + 0xd08)];
                        match (insn >> 16) & 255 {
                            1 => {
                                let ch = (insn as usize >> 8) & 7;
                                b.events.push(Kill(ch));
                                if b.stuck != Some(ch) {
                                    b.regs.insert(DMAC + 0x100 + ch * 8, 0);
                                }
                            }
                            0xa0 | 0xa2 => {
                                let ch = (insn >> 24) as usize;
                                b.events.push(Go(ch, b.regs[&(DMAC + 0xd0c)]));
                                let state = if b.fault == Some(ch) { 15 } else { 7 };
                                b.regs.insert(DMAC + 0x100 + ch * 8, state);
                            }
                            _ => panic!("unexpected instruction {insn:#x}"),
                        }
                    }
                    (hw::I2S1, 0x20) => {
                        assert_eq!(v, 3);
                        b.events.push(Clear);
                        b.regs
                            .insert(hw::I2S1 + 0x20, if b.rx_busy { 2 } else { 0 });
                    }
                    (hw::I2S1, 0x1c) if v != 0 => {
                        assert_eq!(v, 3);
                        assert_eq!(b.regs[&(hw::I2S1 + 0x10)] & REQUESTS, REQUESTS);
                        b.events.push(Start);
                    }
                    _ => {}
                }
            });
        }
    }
}

mod i2c {
    use super::*;
    pub struct Timings {
        pub bus_hz: u64,
        pub scl_rise_ns: u64,
        pub scl_fall_ns: u64,
    }
    pub struct I2c;
    impl I2c {
        pub fn new(_: &str, _: usize) -> Result<Self, String> {
            Ok(Self)
        }
        pub fn set_timings(&self, _: u64, _: &Timings) {}
        pub fn read_reg(&self, _: u8, r: u8) -> Result<u8, String> {
            Ok(board(|b| *b.codec.get(&r).unwrap_or(&0)))
        }
        pub fn write_reg(&self, _: u8, r: u8, v: u8) -> Result<(), String> {
            board(|b| {
                if b.no_codec {
                    return Err("missing codec".into());
                }
                if r == 0x27 {
                    b.events.push(Capture);
                    if b.mic_error {
                        return Err("microphone setup".into());
                    }
                }
                b.codec.insert(r, v);
                Ok(())
            })
        }
    }
}

fn prepare() {
    board(|b| {
        b.regs.insert(0xff76_0080, 50); // GPLL 1.2 GHz
        b.regs.insert(0xff76_008c, 1 << 8);
        b.regs.insert(hw::I2S1 + 0x10, REQUESTS);
        b.regs.insert(hw::I2S1 + 0x1c, 3);
        b.regs.insert(DMAC + 0x100, 7);
        b.regs.insert(DMAC + 0x108, 7);
    })
}

fn run(tx: &mut [u8], rx: &mut [u8], recording: bool) -> Result<(), String> {
    let hw = hw::Hw::new()?;
    let playback = pl330::Pl330::new(DMAC, 0)?;
    let capture = pl330::Pl330::new(DMAC, 1)?;
    restart::restart(
        &hw,
        restart::Channel {
            dma: &playback,
            program: 0x1000,
            ring: tx,
        },
        Some(restart::Channel {
            dma: &capture,
            program: 0x2000,
            ring: rx,
        }),
        recording,
    )
}

#[test]
fn active_capture_restores_only_after_both_channels_are_ready() {
    prepare();
    let (mut tx, mut rx) = ([1; 64], [2; 64]);
    run(&mut tx, &mut rx, true).unwrap();
    assert_eq!(tx, [0; 64]);
    assert_eq!(rx, [0; 64]);
    board(|b| {
        assert_eq!(
            b.events,
            [
                Kill(0),
                Kill(1),
                Clear,
                Go(0, 0x1000),
                Go(1, 0x2000),
                Capture,
                Start
            ]
        )
    });
}

#[test]
fn failed_kill_keeps_both_buffers_untouched_and_retry_succeeds() {
    prepare();
    board(|b| b.stuck = Some(1));
    let (mut tx, mut rx) = ([1; 64], [2; 64]);
    assert!(run(&mut tx, &mut rx, false)
        .unwrap_err()
        .contains("does not stop"));
    assert_eq!(tx, [1; 64]);
    assert_eq!(rx, [2; 64]);
    board(|b| {
        assert_eq!(b.events, [Kill(0), Kill(1)]);
        b.stuck = None;
        b.events.clear();
    });
    run(&mut tx, &mut rx, false).unwrap();
    board(|b| {
        assert_eq!(
            b.events,
            [Kill(1), Clear, Go(0, 0x1000), Go(1, 0x2000), Start]
        )
    });
}

#[test]
fn rx_clear_timeout_starts_neither_channel() {
    prepare();
    board(|b| b.rx_busy = true);
    assert!(run(&mut [0; 64], &mut [0; 64], false)
        .unwrap_err()
        .contains("FIFO clear"));
    board(|b| assert_eq!(b.events, [Kill(0), Kill(1), Clear]));
}

#[test]
fn capture_fault_quiesces_playback() {
    prepare();
    board(|b| b.fault = Some(1));
    assert!(run(&mut [0; 64], &mut [0; 64], true)
        .unwrap_err()
        .contains("fault on start"));
    board(|b| {
        assert_eq!(
            b.events,
            [
                Kill(0),
                Kill(1),
                Clear,
                Go(0, 0x1000),
                Go(1, 0x2000),
                Kill(1),
                Kill(0)
            ]
        )
    });
}

#[test]
fn failed_codec_init_does_not_restart_dma() {
    prepare();
    board(|b| b.no_codec = true);
    assert!(run(&mut [0; 64], &mut [0; 64], false)
        .unwrap_err()
        .contains("missing codec"));
    board(|b| assert_eq!(b.events, [Kill(0), Kill(1)]));
}

#[test]
fn microphone_error_disables_capture_and_stops_both_programs() {
    prepare();
    board(|b| b.mic_error = true);
    assert!(run(&mut [0; 64], &mut [0; 64], true)
        .unwrap_err()
        .contains("microphone setup"));
    board(|b| {
        assert_eq!(
            b.events,
            [
                Kill(0),
                Kill(1),
                Clear,
                Go(0, 0x1000),
                Go(1, 0x2000),
                Capture,
                Kill(0),
                Kill(1)
            ]
        );
        assert_eq!(b.codec[&0x0a] & 0x40, 0x40);
    });
}
