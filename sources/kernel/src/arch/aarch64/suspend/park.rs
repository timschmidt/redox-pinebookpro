//! One rendezvous per secondary. An IPI may arrive long after the BSP
//! timed out. No CPU may call CPU_OFF until every handler has arrived.

use core::sync::atomic::{AtomicU8, Ordering};

const IDLE: u8 = 0;
const REQUESTED: u8 = 1;
const READY: u8 = 2;
const COMMITTED: u8 = 3;
const CANCELLED: u8 = 4;

pub(super) struct Park(AtomicU8);

impl Park {
    pub(super) const fn new() -> Self {
        Self(AtomicU8::new(IDLE))
    }

    pub(super) fn idle(&self) -> bool {
        self.0.load(Ordering::Acquire) == IDLE
    }

    // The BSP is the only requester. It checks all CPUs are idle before
    // issuing any requests, including after an earlier failed restart.
    pub(super) fn request(&self) {
        self.0.store(REQUESTED, Ordering::Release);
    }

    pub(super) fn ready(&self) -> bool {
        self.0.load(Ordering::Acquire) == READY
    }

    // Called only once all CPUs are ready. READY is stable until the
    // BSP commits or cancels.
    pub(super) fn commit(&self) {
        self.0.store(COMMITTED, Ordering::Release);
    }

    pub(super) fn cancel(&self) {
        // Close admission atomically. A handler that already arrived
        // owns the transition back to IDLE, even on cancellation.
        if self
            .0
            .compare_exchange(REQUESTED, IDLE, Ordering::AcqRel, Ordering::Acquire)
            == Err(READY)
        {
            self.0.store(CANCELLED, Ordering::Release);
        }
    }

    pub(super) fn arrive(&self) -> Option<Arrival<'_>> {
        self.0
            .compare_exchange(REQUESTED, READY, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Arrival(&self.0))
    }
}

pub(super) struct Arrival<'a>(&'a AtomicU8);

impl Arrival<'_> {
    pub(super) fn committed(&self) -> bool {
        loop {
            match self.0.load(Ordering::Acquire) {
                READY => core::hint::spin_loop(),
                COMMITTED => return true,
                _ => return false,
            }
        }
    }
}

impl Drop for Arrival<'_> {
    fn drop(&mut self) {
        self.0.store(IDLE, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_closes_admission_before_or_after_an_ipi() {
        let early = Park::new();
        let late = Park::new();
        early.request();
        late.request();
        let arrival = early.arrive().unwrap();
        assert!(early.ready());
        assert!(!late.ready());
        early.cancel();
        late.cancel();
        assert!(!arrival.committed());
        assert!(!early.idle());
        assert!(late.arrive().is_none());
        assert!(late.idle());
        drop(arrival);
        assert!(early.idle());
    }

    #[test]
    fn each_round_requires_a_fresh_request_and_acknowledgement() {
        let cpu = Park::new();
        for _ in 0..3 {
            assert!(cpu.idle());
            assert!(cpu.arrive().is_none());
            cpu.request();
            let arrival = cpu.arrive().unwrap();
            assert!(cpu.arrive().is_none());
            assert!(cpu.ready());
            cpu.commit();
            assert!(arrival.committed());
            assert!(!cpu.idle());
            assert!(cpu.arrive().is_none());
            drop(arrival);
        }
    }
}
