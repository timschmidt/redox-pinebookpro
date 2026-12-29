//! Suspend and non-interruptible driver operations must exclude one
//! another. Neither side waits for the other while holding kernel locks.

use core::sync::atomic::{AtomicUsize, Ordering};

// The machine is either suspending, or has zero or more inhibitors.
// Using a single atomic avoids a check-then-park race on another CPU.
const SUSPENDING: usize = usize::MAX;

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

    pub(crate) fn try_suspend(&self) -> Option<Permit<'_>> {
        self.0
            .compare_exchange(0, SUSPENDING, Ordering::AcqRel, Ordering::Relaxed)
            .ok()?;
        Some(Permit { gate: self, count: SUSPENDING })
    }

    pub(crate) fn inhibit(&self) -> Option<Permit<'_>> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |count| {
                (count < SUSPENDING - 1).then(|| count + 1)
            })
            .ok()?;
        Some(Permit { gate: self, count: 1 })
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
    fn saturation_cannot_set_the_exclusive_bit_pattern() {
        let gate = Gate(AtomicUsize::new(SUSPENDING - 1));
        assert!(gate.inhibit().is_none());
        assert!(gate.try_suspend().is_none());
        assert_eq!(gate.0.load(Ordering::Relaxed), SUSPENDING - 1);
    }
}
