//! Exercise the actual radio reset and UART reader with a simulated
//! generation change and a FIFO that records every register access.
#![allow(dead_code, unused_imports)]

extern crate self as common;
extern crate self as log;

#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[path = "../../src/radio.rs"]
mod radio;
#[path = "../../src/uart.rs"]
mod uart;

#[derive(Default)]
struct Board {
    generation: AtomicUsize,
    holds: AtomicUsize,
    events: Mutex<Vec<&'static str>>,
    reads: AtomicUsize,
    reader: Mutex<Reader>,
    wake: Condvar,
}
#[derive(Default)]
struct Reader {
    block: bool,
    entered: bool,
    done: bool,
}

thread_local! {
    static BOARD: Arc<Board> = Arc::default();
}

fn wait_for(f: impl Fn(&Reader) -> bool) {
    BOARD.with(|b| {
        let state = b.reader.lock().unwrap();
        let (state, _) = b
            .wake
            .wait_timeout_while(state, Duration::from_secs(3), |s| !f(s))
            .unwrap();
        assert!(f(&state));
    })
}

fn record(event: &'static str) {
    BOARD.with(|b| {
        assert_eq!(b.holds.load(SeqCst), 1, "unprotected {event}");
        b.events.lock().unwrap().push(event);
    })
}

pub mod resume {
    use super::*;
    pub struct DeviceAccess(Arc<Board>, u64);
    impl DeviceAccess {
        fn new(board: Arc<Board>) -> Self {
            board.holds.fetch_add(1, SeqCst);
            let generation = board.generation.load(SeqCst) as u64;
            Self(board, generation)
        }
        pub fn generation(&self) -> u64 {
            self.1
        }
    }
    impl Drop for DeviceAccess {
        fn drop(&mut self) {
            self.0.holds.fetch_sub(1, SeqCst);
        }
    }
    pub struct SuspendLock;
    impl SuspendLock {
        pub fn open() -> io::Result<Self> {
            Ok(Self)
        }
        pub fn hold(&self) -> io::Result<DeviceAccess> {
            Ok(DeviceAccess::new(BOARD.with(Arc::clone)))
        }
    }
    pub struct ResumeGate(pub u64);
    impl ResumeGate {
        pub fn acquire(
            &mut self,
            restore: impl FnOnce(u64) -> io::Result<()>,
        ) -> io::Result<DeviceAccess> {
            let access = SuspendLock.hold()?;
            if access.1 != self.0 {
                restore(access.1)?;
                self.0 = access.1;
            }
            Ok(access)
        }
    }

    pub struct DevicePower(Arc<Board>);
    impl DevicePower {
        pub fn open() -> io::Result<Self> {
            Ok(Self(BOARD.with(Arc::clone)))
        }
        pub fn acquire(&self) -> io::Result<DeviceAccess> {
            let mut state = self.0.reader.lock().unwrap();
            if state.block {
                state.entered = true;
                self.0.wake.notify_all();
                drop(self.0.wake.wait_while(state, |s| s.block).unwrap());
            }
            Ok(DeviceAccess::new(self.0.clone()))
        }
    }
    impl Drop for DevicePower {
        fn drop(&mut self) {
            self.0.reader.lock().unwrap().done = true;
            self.0.wake.notify_all();
        }
    }
}

struct Controller;
impl Drop for Controller {
    fn drop(&mut self) {
        record("disconnect");
    }
}

struct BtNode {
    failures: AtomicUsize,
}
fn bring_up(node: &BtNode, irq: bool) -> Result<Controller, String> {
    assert!(irq);
    record("start");
    if node
        .failures
        .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return Err("failed to start".into());
    }
    Ok(Controller)
}
mod board {
    pub fn power_off(_: &super::BtNode) -> Result<(), String> {
        super::record("off");
        Ok(())
    }
}
mod a2dp {
    pub fn set_active(active: bool) {
        assert!(!active);
        super::record("pcm");
    }
}
mod hfp {
    pub fn set_active(active: bool) {
        assert!(!active);
        super::record("voice");
    }
}

mod hw {
    use super::*;
    pub struct Mmio(Arc<Board>);
    impl Mmio {
        pub fn map(_: usize, _: usize, _: bool) -> Result<Self, String> {
            Ok(Self(BOARD.with(Arc::clone)))
        }
        pub fn r32(&self, _: usize) -> u32 {
            self.0.reads.fetch_add(1, SeqCst);
            0
        }
        pub fn w32(&self, _: usize, _: u32) {
            unreachable!()
        }
    }
}

fn wake() {
    BOARD.with(|b| {
        assert_eq!(b.holds.load(SeqCst), 0);
        b.generation.fetch_add(1, SeqCst);
    });
}
fn radio(active: bool) -> radio::Radio {
    let node = BtNode {
        failures: AtomicUsize::new(1),
    };
    radio::Radio::new(node, active.then(|| Controller), resume::ResumeGate(0))
}

#[test]
fn first_caller_retires_old_controller_and_the_next_retries() {
    let r = radio(true);
    wake();
    assert!(r.access().is_err());
    assert!(r.controller.lock().unwrap().is_none());
    drop(r.access().unwrap());
    assert!(r.controller.lock().unwrap().is_some());
    drop(r.access().unwrap());
    BOARD.with(|b| {
        assert_eq!(
            *b.events.lock().unwrap(),
            ["disconnect", "pcm", "voice", "start", "start"]
        )
    });
    r.set_power(false).unwrap();
}

#[test]
fn explicit_power_off_cancels_pending_recovery() {
    let r = radio(true);
    wake();
    assert!(r.access().is_err());
    r.set_power(false).unwrap();
    drop(r.access().unwrap());
    wake();
    drop(r.access().unwrap());
    assert!(r.controller.lock().unwrap().is_none());
    BOARD.with(|b| {
        assert_eq!(
            *b.events.lock().unwrap(),
            ["disconnect", "pcm", "voice", "start", "pcm", "voice", "off"]
        )
    });
    r.set_power(true).unwrap();
    assert!(r.controller.lock().unwrap().is_some());
    r.set_power(false).unwrap();
}

#[test]
fn sleeping_with_controller_off_never_starts_it() {
    let r = radio(false);
    wake();
    drop(r.access().unwrap());
    BOARD.with(|b| assert!(b.events.lock().unwrap().is_empty()));
}

fn block_reader() -> uart::Uart {
    let uart = uart::Uart::new(0, 256, 24_000_000).unwrap();
    BOARD.with(|b| b.reader.lock().unwrap().block = true);
    uart.set_fast(true);
    wait_for(|s| s.entered);
    uart
}

fn release_and_check_fifo() {
    BOARD.with(|b| {
        b.reader.lock().unwrap().block = false;
        b.wake.notify_all();
    });
    wait_for(|s| s.done);
    BOARD.with(|b| {
        assert_eq!(b.reads.load(SeqCst), 0);
        assert_eq!(b.holds.load(SeqCst), 0);
    })
}

#[test]
fn reader_never_drains_another_generation() {
    let _uart = block_reader();
    wake();
    release_and_check_fifo();
}

#[test]
fn reader_already_holding_a_reference_exits_on_power_off() {
    let uart = block_reader();
    drop(uart);
    release_and_check_fifo();
}
