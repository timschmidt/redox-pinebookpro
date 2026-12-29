//! An INTx peer waiting for disk I/O may be unable to acknowledge the
//! shared line. Check for an already completed command on a one-shot
//! timer. This is neither a command timeout nor permission to free DMA.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

use event::{EventFlags, RawEventQueue};
use syscall::TimeSpec;

pub(super) const EVENT: usize = 1;
const DELAY_NS: i32 = 10_000_000;

pub(super) struct Recheck {
    timer: File,
    armed: Cell<bool>,
    reported: Cell<bool>,
}

impl Recheck {
    pub fn new(queue: &RawEventQueue) -> Self {
        let timer = File::options()
            .read(true)
            .write(true)
            .open(format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC))
            .expect("failed to open INTx recheck timer");
        queue
            .subscribe(timer.as_raw_fd() as usize, EVENT, EventFlags::READ)
            .expect("failed to subscribe to INTx recheck timer");
        Self {
            timer,
            armed: Cell::new(false),
            reported: Cell::new(false),
        }
    }

    pub fn arm(&self, pending: bool) {
        schedule(&self.armed, pending, &self.timer).expect("failed to arm INTx recheck timer");
    }

    pub fn fired(&self, completions: bool) {
        self.armed.set(false);
        if completions && !self.reported.replace(true) {
            log::info!("INTx timer found a pending completion");
        }
    }
}

/// Each write creates another event. Keep at most one outstanding
/// deadline, even when unrelated events repeatedly wake the executor.
fn schedule(armed: &Cell<bool>, pending: bool, mut timer: impl Read + Write) -> io::Result<()> {
    if !pending || armed.get() {
        return Ok(());
    }
    let mut time = TimeSpec::default();
    timer.read_exact(&mut time)?;
    time.tv_nsec += DELAY_NS;
    if time.tv_nsec >= 1_000_000_000 {
        time.tv_sec += 1;
        time.tv_nsec -= 1_000_000_000;
    }
    if timer.write(&time)? != time.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    armed.set(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn no_idle_poll_or_duplicate_deadline() {
        let armed = Cell::new(false);
        let now = TimeSpec {
            tv_sec: 10,
            tv_nsec: 990_000_000,
        };
        let mut timer = Cursor::new(now.to_vec());
        schedule(&armed, false, &mut timer).unwrap();
        assert_eq!(timer.position(), 0);
        schedule(&armed, true, &mut timer).unwrap();
        assert!(armed.get());
        schedule(&armed, true, &mut timer).unwrap();
        assert_eq!(timer.position(), 2 * now.len() as u64);
        timer.set_position(now.len() as u64);
        let mut limit = TimeSpec::default();
        timer.read_exact(&mut limit).unwrap();
        assert_eq!((limit.tv_sec, limit.tv_nsec), (11, 0));
    }

    #[test]
    fn failed_timer_access_does_not_claim_a_wakeup() {
        let armed = Cell::new(false);
        assert!(schedule(&armed, true, Cursor::new(Vec::new())).is_err());
        let mut data = TimeSpec::default();
        assert!(schedule(&armed, true, Cursor::new(&mut data[..])).is_err());
        assert!(!armed.get());
    }
}
