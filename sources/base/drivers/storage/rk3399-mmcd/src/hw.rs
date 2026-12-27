//! Small MMIO and timing helpers shared by both host controller drivers.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use std::{ptr, thread};

use event::{EventFlags, RawEventQueue};

const PAGE_SIZE: usize = 4096;

/// A physically mapped register window.
///
/// All accesses are volatile and bounds checked. The window is mapped as
/// device memory (nGnRE on aarch64), so accesses are neither merged nor
/// reordered with respect to each other.
pub struct Mmio {
    base: *mut u8,
    len: usize,
}

impl Mmio {
    /// Map `len` bytes of physical address space starting at `phys`.
    ///
    /// `phys` does not need to be page aligned; the mapping is extended to
    /// page boundaries internally.
    pub fn map(phys: usize, len: usize, writable: bool) -> Result<Self, String> {
        let page_base = phys & !(PAGE_SIZE - 1);
        let offset = phys - page_base;
        let map_len = (offset + len).next_multiple_of(PAGE_SIZE);
        let prot = if writable {
            common::Prot::RW
        } else {
            common::Prot::RO
        };
        let virt =
            unsafe { common::physmap(page_base, map_len, prot, common::MemoryType::DeviceMemory) }
                .map_err(|err| format!("failed to map {phys:#x}+{len:#x}: {err}"))?;
        Ok(Self {
            base: unsafe { (virt as *mut u8).add(offset) },
            len,
        })
    }

    #[inline]
    fn check(&self, off: usize, size: usize) {
        assert!(
            off.is_multiple_of(size) && off + size <= self.len,
            "MMIO access out of range: {off:#x} (size {size}) in window of {:#x}",
            self.len
        );
    }

    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        self.check(off, 4);
        unsafe { ptr::read_volatile(self.base.add(off) as *const u32) }
    }

    #[inline]
    pub fn w32(&self, off: usize, val: u32) {
        self.check(off, 4);
        unsafe { ptr::write_volatile(self.base.add(off) as *mut u32, val) }
    }

    #[inline]
    pub fn r16(&self, off: usize) -> u16 {
        self.check(off, 2);
        unsafe { ptr::read_volatile(self.base.add(off) as *const u16) }
    }

    #[inline]
    pub fn w16(&self, off: usize, val: u16) {
        self.check(off, 2);
        unsafe { ptr::write_volatile(self.base.add(off) as *mut u16, val) }
    }

    #[inline]
    pub fn r8(&self, off: usize) -> u8 {
        self.check(off, 1);
        unsafe { ptr::read_volatile(self.base.add(off)) }
    }

    #[inline]
    pub fn w8(&self, off: usize, val: u8) {
        self.check(off, 1);
        unsafe { ptr::write_volatile(self.base.add(off), val) }
    }
}

/// Sleep for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

/// Busy-wait for at least `us` microseconds (for short controller delays).
pub fn delay_us(us: u64) {
    let start = Instant::now();
    let dur = Duration::from_micros(us);
    while start.elapsed() < dur {
        std::hint::spin_loop();
    }
}

/// Poll `cond` until it returns true or `timeout` elapses.
///
/// The condition is always evaluated once more after the deadline, so a
/// descheduled thread does not cause a spurious timeout.
pub fn poll_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    let mut spins: u32 = 0;
    loop {
        if cond() {
            return true;
        }
        if start.elapsed() > timeout {
            return cond();
        }
        spins = spins.wrapping_add(1);
        if spins.is_multiple_of(1024) {
            thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
}

/// Like `poll_until` for conditions that can take milliseconds (card busy
/// while programming): spin for a short while, then sleep between polls so
/// the CPU is free.
pub fn poll_backoff(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    const SPIN: Duration = Duration::from_micros(50);
    const MAX_SLEEP: Duration = Duration::from_micros(100);
    let start = Instant::now();
    let mut sleep = Duration::from_micros(25);
    loop {
        if cond() {
            return true;
        }
        let elapsed = start.elapsed();
        if elapsed > timeout {
            return cond();
        }
        if elapsed < SPIN {
            std::hint::spin_loop();
        } else {
            thread::sleep(sleep);
            sleep = (sleep * 2).min(MAX_SLEEP);
        }
    }
}

/// Simple deadline helper for loops that do more than just poll a condition.
pub struct Deadline {
    start: Instant,
    timeout: Duration,
}

impl Deadline {
    pub fn new(timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            timeout,
        }
    }

    pub fn expired(&self) -> bool {
        self.start.elapsed() > self.timeout
    }
}

/// Write-mask helper for Rockchip GRF/CRU registers: the upper 16 bits select
/// which of the lower 16 bits are written.
pub const fn hiword_update(val: u32, mask: u32, shift: u32) -> u32 {
    ((val & mask) << shift) | ((mask << shift) << 16)
}

/// Waits for a level-triggered device interrupt from the kernel IRQ scheme,
/// with a timeout (a `/scheme/time` timer in the same event queue).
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
