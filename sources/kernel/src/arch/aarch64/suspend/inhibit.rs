//! Suspend and non-interruptible driver operations must exclude one
//! another. Neither side waits for the other while holding kernel locks.

use core::sync::atomic::{AtomicUsize, Ordering};

// One caller can request suspend. The lower bits count active holds.
// Keep admitting dependencies of an existing transfer (for example
// filesystem I/O) until the count first reaches zero. That last release
// makes the request exclusive without racing another CPU's next hold.
const REQUESTED: usize = 1 << (usize::BITS - 1);
const COUNT_MASK: usize = REQUESTED - 1;

pub(crate) struct Gate(AtomicUsize);

#[must_use]
pub(crate) struct Permit<'a> {
    gate: &'a Gate,
    count: usize,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    /// Reserve the next idle interval. The caller yields without locks
    /// while a driver is busy. A competing suspend never queues behind
    /// the first one, and a timeout only clears this caller's request.
    pub(crate) fn suspend_when_idle(
        &self,
        mut yield_cpu: impl FnMut() -> bool,
    ) -> Option<Permit<'_>> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |state| {
                (state & REQUESTED == 0).then_some(state | REQUESTED)
            })
            .ok()?;
        let request = Permit {
            gate: self,
            count: REQUESTED,
        };
        while self.0.load(Ordering::Acquire) != REQUESTED {
            if !yield_cpu() {
                return None;
            }
        }
        Some(request)
    }

    #[cfg(test)]
    pub(crate) fn try_suspend(&self) -> Option<Permit<'_>> {
        self.suspend_when_idle(|| false)
    }

    pub(crate) fn inhibit(&self) -> Option<Permit<'_>> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |state| {
                (state != REQUESTED && state & COUNT_MASK != COUNT_MASK).then(|| state + 1)
            })
            .ok()?;
        Some(Permit {
            gate: self,
            count: 1,
        })
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.gate.0.fetch_sub(self.count, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspend_and_inhibitors_are_mutually_exclusive() {
        let gate = Gate::new();
        let a = gate.inhibit().unwrap();
        let b = gate.inhibit().unwrap();
        assert!(gate.try_suspend().is_none());
        drop(a);
        assert!(gate.try_suspend().is_none());
        drop(b);
        let suspend = gate.try_suspend().unwrap();
        assert!(gate.inhibit().is_none());
        assert!(gate.try_suspend().is_none());
        drop(suspend);
        drop(gate.inhibit().unwrap());
        drop(gate.try_suspend().unwrap());
    }

    #[test]
    fn waiting_allows_dependencies_then_claims_the_idle_interval() {
        let gate = Gate::new();
        let mut driver = gate.inhibit();
        let request = gate
            .suspend_when_idle(|| {
                assert!(gate
                    .suspend_when_idle(|| panic!("second request queued"))
                    .is_none());
                let nested = gate.inhibit().unwrap();
                drop(driver.take().unwrap());
                drop(nested);
                assert!(gate.inhibit().is_none(), "lost the first idle interval");
                true
            })
            .unwrap();
        assert!(gate.inhibit().is_none());
        drop(request);
        drop(gate.inhibit().unwrap());
    }

    #[test]
    fn timeout_preserves_every_outstanding_hold() {
        let gate = Gate::new();
        let a = gate.inhibit().unwrap();
        let b = gate.inhibit().unwrap();
        let mut attempts = 0;
        assert!(gate
            .suspend_when_idle(|| {
                attempts += 1;
                attempts < 4
            })
            .is_none());
        assert_eq!(attempts, 4);
        drop(a);
        assert!(gate.try_suspend().is_none());
        drop(b);
        drop(
            gate.suspend_when_idle(|| panic!("unnecessary yield"))
                .unwrap(),
        );
    }

    #[test]
    fn timeout_during_last_release_leaves_the_gate_open() {
        let gate = Gate::new();
        let mut driver = gate.inhibit();
        assert!(gate
            .suspend_when_idle(|| {
                drop(driver.take());
                false
            })
            .is_none());
        drop(gate.inhibit().unwrap());
        drop(gate.try_suspend().unwrap());
    }

    #[test]
    fn saturation_cannot_set_the_exclusive_bit_pattern() {
        let gate = Gate(AtomicUsize::new(COUNT_MASK));
        assert!(gate.inhibit().is_none());
        assert!(gate.try_suspend().is_none());
        assert_eq!(gate.0.load(Ordering::Relaxed), COUNT_MASK);
    }
}
