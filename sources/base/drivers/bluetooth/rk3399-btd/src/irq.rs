//! Waiting on a device tree interrupt with a timeout (copied from
//! rk3399-mmcd).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

use event::{EventFlags, RawEventQueue};

pub struct IrqWaiter {
    irq: File,
    timer: File,
    queue: RawEventQueue,
    /// Interrupt count read but not yet acknowledged.
    pending: Option<[u8; size_of::<usize>()]>,
}

impl IrqWaiter {
    const IRQ: usize = 1;
    const TIMER: usize = 2;

    pub fn open(path: &str) -> io::Result<Self> {
        let irq = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;
        let timer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC))?;
        let queue = RawEventQueue::new()?;
        queue.subscribe(irq.as_raw_fd() as usize, Self::IRQ, EventFlags::READ)?;
        queue.subscribe(timer.as_raw_fd() as usize, Self::TIMER, EventFlags::READ)?;
        Ok(Self {
            irq,
            timer,
            queue,
            pending: None,
        })
    }

    fn now(&mut self) -> Duration {
        let mut time = syscall::TimeSpec::default();
        let _ = self.timer.read(&mut time);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    /// Takes a pending interrupt, if any (reads never block).
    fn take(&mut self) -> bool {
        if self.pending.is_some() {
            return true;
        }
        let mut count = [0u8; size_of::<usize>()];
        if self.irq.read(&mut count).unwrap_or(0) == count.len() {
            self.pending = Some(count);
            true
        } else {
            false
        }
    }

    /// Waits until the interrupt fires or `timeout` passes; returns whether
    /// it fired. The kernel keeps the line masked until `ack`, which the
    /// caller must call after clearing the device's interrupt status.
    pub fn wait(&mut self, timeout: Duration) -> bool {
        if self.take() {
            return true;
        }
        let deadline = self.now() + timeout;
        let time = syscall::TimeSpec {
            tv_sec: deadline.as_secs() as i64,
            tv_nsec: deadline.subsec_nanos() as i32,
        };
        if self.timer.write(&time).is_err() {
            // No timer: fall back to a short sleep so the caller re-polls.
            thread::sleep(Duration::from_millis(1));
            return self.take();
        }
        loop {
            match self.queue.next() {
                Some(Ok(_)) => {}
                _ => {
                    thread::sleep(Duration::from_millis(1));
                    return self.take();
                }
            }
            if self.take() {
                return true;
            }
            if self.now() >= deadline {
                return false;
            }
        }
    }

    /// Unmasks the interrupt line again.
    pub fn ack(&mut self) {
        if let Some(count) = self.pending.take() {
            let _ = self.irq.write(&count);
        }
    }
}
