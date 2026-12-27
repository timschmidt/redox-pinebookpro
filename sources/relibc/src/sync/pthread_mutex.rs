use alloc::vec::Vec;
use core::{
    cell::{Cell, RefCell},
    sync::atomic::{AtomicU8, AtomicU32 as AtomicUint, Ordering},
};

use crate::{
    error::Errno,
    header::{errno::*, pthread::*, time::timespec},
};

use crate::platform::{Pal, Sys, types::c_int};

use super::FutexWaitResult;

pub struct RlctMutex {
    // Actual locking word.
    inner: AtomicUint,
    recursive_count: AtomicUint,

    ty: Ty,
    robust: bool,
    /// For a robust mutex: ROBUST_*.
    robust_state: AtomicU8,
}

// A robust mutex whose owner exited holding it is given to the next locker
// with EOWNERDEAD; unless that one makes it consistent before unlocking, it
// can no longer be locked (ENOTRECOVERABLE). Only threads of this process
// are tracked (no robust process-shared mutexes).
const ROBUST_CONSISTENT: u8 = 0;
const ROBUST_OWNER_DIED: u8 = 1;
const ROBUST_NOTRECOVERABLE: u8 = 2;

/// The robust mutexes this thread holds.
#[thread_local]
static ROBUST_HELD: RefCell<Vec<usize>> = RefCell::new(Vec::new());

/// At thread exit: the robust mutexes it holds are its owner's death.
pub(crate) fn release_robust_held() {
    let held = core::mem::take(&mut *ROBUST_HELD.borrow_mut());
    for addr in held {
        let mutex = unsafe { &*(addr as *const RlctMutex) };
        mutex.robust_state.store(ROBUST_OWNER_DIED, Ordering::Relaxed);
        mutex.recursive_count.store(0, Ordering::Relaxed);
        mutex.inner.store(STATE_UNLOCKED, Ordering::Release);
        crate::sync::futex_wake(&mutex.inner, i32::MAX);
    }
}

const STATE_UNLOCKED: u32 = 0;
const WAITING_BIT: u32 = 1 << 31;
const INDEX_MASK: u32 = !WAITING_BIT;

// TODO: Lower limit is probably better.
const RECURSIVE_COUNT_MAX_INCLUSIVE: u32 = u32::MAX;
// TODO: How many spins should we do before it becomes more time-economical to enter kernel mode
// via futexes?
const SPIN_COUNT: usize = 0;

impl RlctMutex {
    pub(crate) const fn new(attr: &RlctMutexAttr) -> Result<Self, Errno> {
        let RlctMutexAttr {
            prioceiling: _,
            protocol: _,
            pshared: _,
            robust,
            ty,
        } = *attr;

        Ok(Self {
            inner: AtomicUint::new(STATE_UNLOCKED),
            recursive_count: AtomicUint::new(0),
            robust_state: AtomicU8::new(ROBUST_CONSISTENT),
            robust: match robust {
                PTHREAD_MUTEX_STALLED => false,
                PTHREAD_MUTEX_ROBUST => true,

                _ => return Err(Errno(EINVAL)),
            },
            ty: match ty {
                PTHREAD_MUTEX_DEFAULT => Ty::Def,
                PTHREAD_MUTEX_ERRORCHECK => Ty::Errck,
                PTHREAD_MUTEX_RECURSIVE => Ty::Recursive,
                PTHREAD_MUTEX_NORMAL => Ty::Normal,

                _ => return Err(Errno(EINVAL)),
            },
        })
    }
    // Threads all run at priority 0 (SCHED_OTHER): so is every ceiling.
    pub fn prioceiling(&self) -> Result<c_int, Errno> {
        Ok(0)
    }
    pub fn replace_prioceiling(&self, _: c_int) -> Result<c_int, Errno> {
        Ok(0)
    }
    pub fn make_consistent(&self) -> Result<(), Errno> {
        if !self.robust
            || self.inner.load(Ordering::Relaxed) & INDEX_MASK != os_tid_invalid_after_fork()
            || self.robust_state.load(Ordering::Relaxed) != ROBUST_OWNER_DIED
        {
            return Err(Errno(EINVAL));
        }
        self.robust_state.store(ROBUST_CONSISTENT, Ordering::Relaxed);
        Ok(())
    }
    /// Just taken (not again by a recursive owner): what a robust mutex
    /// says about its state.
    fn acquired(&self) -> Result<(), Errno> {
        if !self.robust {
            return Ok(());
        }
        match self.robust_state.load(Ordering::Acquire) {
            ROBUST_NOTRECOVERABLE => {
                self.recursive_count.store(0, Ordering::Relaxed);
                self.inner.store(STATE_UNLOCKED, Ordering::Release);
                crate::sync::futex_wake(&self.inner, i32::MAX);
                Err(Errno(ENOTRECOVERABLE))
            }
            state => {
                ROBUST_HELD.borrow_mut().push(self as *const Self as usize);
                if state == ROBUST_OWNER_DIED {
                    Err(Errno(EOWNERDEAD))
                } else {
                    Ok(())
                }
            }
        }
    }
    fn lock_inner(&self, deadline: Option<&timespec>) -> Result<(), Errno> {
        let this_thread = os_tid_invalid_after_fork();

        //let mut spins_left = SPIN_COUNT;

        loop {
            let result = self.inner.compare_exchange_weak(
                STATE_UNLOCKED,
                this_thread,
                Ordering::Acquire,
                Ordering::Relaxed,
            );

            match result {
                // CAS succeeded
                Ok(_) => {
                    if self.ty == Ty::Recursive {
                        self.increment_recursive_count()?;
                    }
                    return self.acquired();
                }
                // CAS failed, but the mutex was recursive and we already own the lock.
                Err(thread) if thread & INDEX_MASK == this_thread && self.ty == Ty::Recursive => {
                    self.increment_recursive_count()?;
                    return Ok(());
                }
                // CAS failed, but the mutex was error-checking and we already own the lock.
                Err(thread) if thread & INDEX_MASK == this_thread && self.ty == Ty::Errck => {
                    return Err(Errno(EAGAIN));
                }
                // CAS spuriously failed, simply retry the CAS. TODO: Use core::hint::spin_loop()?
                Err(thread) if thread & INDEX_MASK == 0 => {
                    continue;
                }
                // CAS failed because some other thread owned the lock. We must now wait.
                Err(thread) => {
                    /*if spins_left > 0 {
                        // TODO: Faster to spin trying to load the flag, compared to CAS?
                        spins_left -= 1;
                        core::hint::spin_loop();
                        continue;
                    }

                    spins_left = SPIN_COUNT;

                    let inner = self.inner.fetch_or(WAITING_BIT, Ordering::Relaxed);

                    if inner == STATE_UNLOCKED {
                        continue;
                    }*/

                    // If the mutex is not robust, simply futex_wait until unblocked.
                    //crate::sync::futex_wait(&self.inner, inner | WAITING_BIT, None);
                    if crate::sync::futex_wait(&self.inner, thread, deadline)
                        == FutexWaitResult::TimedOut
                    {
                        return Err(Errno(ETIMEDOUT));
                    }
                }
            }
        }
    }
    pub fn lock(&self) -> Result<(), Errno> {
        self.lock_inner(None)
    }
    pub fn lock_with_timeout(&self, deadline: &timespec) -> Result<(), Errno> {
        self.lock_inner(Some(deadline))
    }
    fn increment_recursive_count(&self) -> Result<(), Errno> {
        // We don't have to worry about asynchronous signals here, since pthread_mutex_trylock
        // is not async-signal-safe.
        //
        // TODO: Maybe just use Cell? Send/Sync doesn't matter much anyway, and will be
        // protected by the lock itself anyway.

        let prev_recursive_count = self.recursive_count.load(Ordering::Relaxed);

        if prev_recursive_count == RECURSIVE_COUNT_MAX_INCLUSIVE {
            return Err(Errno(EAGAIN));
        }

        self.recursive_count
            .store(prev_recursive_count + 1, Ordering::Relaxed);

        Ok(())
    }
    pub fn try_lock(&self) -> Result<(), Errno> {
        let this_thread = os_tid_invalid_after_fork();

        // TODO: If recursive, omitting CAS may be faster if it is already owned by this thread.
        let result = self.inner.compare_exchange(
            STATE_UNLOCKED,
            this_thread,
            Ordering::Acquire,
            Ordering::Relaxed,
        );

        if self.ty == Ty::Recursive {
            match result {
                Err(index) if index & INDEX_MASK != this_thread => return Err(Errno(EBUSY)),
                _ => (),
            }

            self.increment_recursive_count()?;

            return if result.is_ok() { self.acquired() } else { Ok(()) };
        }

        match result {
            Ok(_) => self.acquired(),
            Err(index) if index & INDEX_MASK == this_thread && self.ty == Ty::Errck => {
                Err(Errno(EDEADLK))
            }
            Err(_) => Err(Errno(EBUSY)),
        }
    }
    // Safe because we are not protecting any data.
    /// In a forked child: unlocked if another thread held it at the copy
    /// (the child does not have that thread). Kept as it is if the forking
    /// thread holds it, which then still unlocks it.
    pub(crate) fn reset_in_fork_child(&self) {
        let owner = self.inner.load(Ordering::Relaxed) & INDEX_MASK;
        if owner != 0 && owner != os_tid_invalid_after_fork() {
            self.recursive_count.store(0, Ordering::Relaxed);
            self.inner.store(STATE_UNLOCKED, Ordering::Release);
        }
    }

    pub fn unlock(&self) -> Result<(), Errno> {
        if self.robust || matches!(self.ty, Ty::Recursive | Ty::Errck) {
            if self.inner.load(Ordering::Relaxed) & INDEX_MASK != os_tid_invalid_after_fork() {
                return Err(Errno(EPERM));
            }

            // TODO: Is this fence correct?
            core::sync::atomic::fence(Ordering::Acquire);
        }

        if self.ty == Ty::Recursive {
            let next = self.recursive_count.load(Ordering::Relaxed) - 1;
            self.recursive_count.store(next, Ordering::Relaxed);

            if next > 0 {
                return Ok(());
            }
        }

        if self.robust {
            // Not made consistent: no one can have it now.
            let _ = self.robust_state.compare_exchange(
                ROBUST_OWNER_DIED,
                ROBUST_NOTRECOVERABLE,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let addr = self as *const Self as usize;
            let mut held = ROBUST_HELD.borrow_mut();
            if let Some(i) = held.iter().rposition(|&a| a == addr) {
                held.swap_remove(i);
            }
        }

        self.inner.store(STATE_UNLOCKED, Ordering::Release);
        crate::sync::futex_wake(&self.inner, i32::MAX);
        /*let was_waiting = self.inner.swap(STATE_UNLOCKED, Ordering::Release) & WAITING_BIT != 0;

        if was_waiting {
            let _ = crate::sync::futex_wake(&self.inner, 1);
        }*/

        Ok(())
    }
}

#[repr(u8)]
#[derive(PartialEq)]
enum Ty {
    // The only difference between PTHREAD_MUTEX_NORMAL and PTHREAD_MUTEX_DEFAULT appears to be
    // that "normal" mutexes deadlock if locked multiple times on the same thread, whereas
    // "default" mutexes are UB in that case. So we can treat them as being the same type.
    Normal,
    Def,

    Errck,
    Recursive,
}

// Children after fork can only call async-signal-safe functions until they exec.
#[thread_local]
static CACHED_OS_TID_INVALID_AFTER_FORK: Cell<u32> = Cell::new(0);

// Assumes TIDs are unique between processes, which I only know is true for Redox.
fn os_tid_invalid_after_fork() -> u32 {
    // TODO: Coordinate better if using shared == PTHREAD_PROCESS_SHARED, with up to 2^32 separate
    // threads within possibly distinct processes, using the mutex. OS thread IDs on Redox are
    // pointer-sized, but relibc and POSIX uses int everywhere.

    let value = CACHED_OS_TID_INVALID_AFTER_FORK.get();

    if value == 0 {
        let tid = Sys::gettid();

        assert_ne!(tid, -1, "failed to obtain current thread ID");

        CACHED_OS_TID_INVALID_AFTER_FORK.set(tid.cast_unsigned());

        tid.cast_unsigned()
    } else {
        value
    }
}
