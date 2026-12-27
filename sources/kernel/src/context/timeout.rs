use alloc::collections::VecDeque;

use crate::{
    event,
    scheme::SchemeId,
    sync::{CleanLockToken, LockToken, Mutex, MutexGuard, L0, L1},
    syscall::{
        data::TimeSpec,
        flag::{CLOCK_MONOTONIC, CLOCK_REALTIME, EVENT_READ},
    },
    time,
};

#[derive(Debug)]
struct Timeout {
    pub scheme_id: SchemeId,
    pub event_id: usize,
    pub clock: usize,
    pub time: u128,
}

type Registry = VecDeque<Timeout>;

static REGISTRY: Mutex<L1, Registry> = Mutex::new(Registry::new());

/// Get the global timeouts list
fn registry(token: LockToken<'_, L0>) -> MutexGuard<'_, L1, Registry> {
    REGISTRY.lock(token)
}

pub fn get_timeout_stat(token: &mut CleanLockToken) -> usize {
    REGISTRY.lock(token.token()).len()
}

pub fn register(
    scheme_id: SchemeId,
    event_id: usize,
    clock: usize,
    time: TimeSpec,
    token: &mut CleanLockToken,
) {
    let mut registry = registry(token.token());
    // A new deadline replaces the handle's pending one (as timerfd_settime
    // does). Keeping them all made event loops that re-arm their timer
    // pile up entries: every tick scanned them and stale ones fired
    // spurious events.
    registry.retain(|t| !(t.scheme_id == scheme_id && t.event_id == event_id));
    registry.push_back(Timeout {
        scheme_id,
        event_id,
        clock,
        time: time.to_nanos(),
    });
}

/// Drop the pending deadline of a handle that is being closed (its id can
/// be reused, and the event would wake whoever gets it next).
pub fn unregister(scheme_id: SchemeId, event_id: usize, token: &mut CleanLockToken) {
    registry(token.token()).retain(|t| !(t.scheme_id == scheme_id && t.event_id == event_id));
}

pub fn trigger(token: &mut CleanLockToken) {
    let mono = time::monotonic(token);
    let real = time::realtime(token);

    let mut i = 0;
    loop {
        let mut registry = registry(token.token());
        let timeout = if i < registry.len() {
            let trigger = match registry[i].clock {
                CLOCK_MONOTONIC => {
                    let time = registry[i].time;
                    mono >= time
                }
                CLOCK_REALTIME => {
                    let time = registry[i].time;
                    real >= time
                }
                clock => {
                    println!("timeout::trigger: unknown clock {}", clock);
                    true
                }
            };

            if trigger {
                registry.swap_remove_back(i).unwrap()
            } else {
                i += 1;
                continue;
            }
        } else {
            break;
        };
        drop(registry);
        event::trigger(timeout.scheme_id, timeout.event_id, EVENT_READ, token);
    }
}
