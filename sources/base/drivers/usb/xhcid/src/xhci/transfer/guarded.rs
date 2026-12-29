//! Cooperate with suspend at a transfer's asynchronous boundaries.
//!
//! A HID interrupt read may wait indefinitely. Each actual poll needs
//! powered registers, including code that queues another transfer after a
//! completion. Between polls the controller can still have a DMA address.
//! A failed generation check alone never permits freeing that memory.

use std::future::{poll_fn, Future};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

pub enum Access<G> {
    Powered(G),
    Unavailable,
    Halted,
}

pub async fn guarded<F: Future, G>(
    future: F,
    mut access: impl FnMut() -> Access<G>,
) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut pending = false;
    poll_fn(|cx| loop {
        match access() {
            Access::Powered(_guard) => {
                let result = future.as_mut().poll(cx);
                pending = result.is_pending();
                return result.map(Some);
            }
            Access::Unavailable if pending => {
                // The reply may already have woken us. Retry without
                // polling stale registers, even on a spurious wake.
                std::thread::sleep(Duration::from_millis(2));
            }
            Access::Unavailable | Access::Halted => return Poll::Ready(None),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::task::{Context, Waker};

    use super::*;

    struct Guard<'a>(&'a Cell<bool>);

    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            assert!(self.0.replace(false));
        }
    }

    fn acquire(active: &Cell<bool>) -> Access<Guard<'_>> {
        assert!(!active.replace(true));
        Access::Powered(Guard(active))
    }

    #[test]
    fn idle_endpoint_does_not_inhibit_sleep() {
        let active = Cell::new(false);
        let mut polls = 0;
        let transfer = poll_fn(|_| {
            assert!(active.get());
            polls += 1;
            if polls < 3 {
                Poll::Pending
            } else {
                Poll::Ready(42)
            }
        });
        let mut work = pin!(guarded(transfer, || acquire(&active)));
        let cx = &mut Context::from_waker(Waker::noop());
        for _ in 0..2 {
            assert_eq!(work.as_mut().poll(cx), Poll::Pending);
            assert!(!active.get());
        }
        assert_eq!(work.as_mut().poll(cx), Poll::Ready(Some(42)));
        assert!(!active.get());
    }

    #[test]
    fn do_not_submit_without_power() {
        let mut work = pin!(guarded(async { panic!("doorbell") }, || {
            Access::<()>::Unavailable
        }));
        let cx = &mut Context::from_waker(Waker::noop());
        assert_eq!(work.as_mut().poll(cx), Poll::Ready(None));
    }

    #[test]
    fn stale_request_cannot_poll_or_free_dma_before_halt() {
        let active = Cell::new(false);
        let halted = Cell::new(false);
        struct Dma<'a>(&'a Cell<bool>);
        impl Drop for Dma<'_> {
            fn drop(&mut self) {
                assert!(self.0.get());
            }
        }
        let transfer = async {
            let _dma = Dma(&halted);
            let mut first = true;
            poll_fn(move |_| {
                assert!(std::mem::take(&mut first));
                Poll::<()>::Pending
            })
            .await
        };
        let mut tries = 0;
        let mut work = pin!(guarded(transfer, || {
            tries += 1;
            match tries {
                1 => acquire(&active),
                2 => Access::Unavailable,
                _ => {
                    halted.set(true);
                    Access::Halted
                }
            }
        }));
        let cx = &mut Context::from_waker(Waker::noop());
        assert_eq!(work.as_mut().poll(cx), Poll::Pending);
        assert!(!active.get());
        assert_eq!(work.as_mut().poll(cx), Poll::Ready(None));
        assert!(halted.get());
    }
}
