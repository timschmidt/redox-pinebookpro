use crate::{
    error::{Errno, Result},
    header::{bits_sigset_t::sigset_t, errno, poll},
    platform::{Sys, types::c_int},
};
use alloc::vec::Vec;
use core::{cell::Cell, mem::size_of};
use redox_protocols::protocol::O_CLOEXEC;
use syscall::{Event, EventFlags, O_NONBLOCK};

// TODO: close on thread exit?
// The cached event queue and the pid that opened it. A forked child
// inherits both the value and the fd, which still names the PARENT's
// queue: parent and child would then read (and drop) each other's events
// (sshd's session process never saw its client's data). A child opens
// its own queue instead.
#[thread_local]
static CACHED_EVENT_FD: Cell<Option<(usize, u32)>> = Cell::new(None);

// Event data of a poll registration: the registration's slot in the low
// half, the call's generation in the high half.
const SLOT_BITS: u32 = usize::BITS / 2;
const SLOT_MASK: usize = (1 << SLOT_BITS) - 1;
const GENERATION_MASK: usize = SLOT_MASK;
#[thread_local]
static POLL_GENERATION: Cell<usize> = Cell::new(0);

impl Sys {
    /// Wrapper to use epoll for poll
    pub(crate) fn redox_poll(
        fds: &mut [poll::pollfd],
        timeout: c_int,
        sigmask: Option<&sigset_t>,
    ) -> Result<c_int> {
        let event_map = [
            (poll::POLLIN, EventFlags::EVENT_READ),
            (poll::POLLOUT, EventFlags::EVENT_WRITE),
            (poll::POLLERR, EventFlags::EVENT_ERR),
            (poll::POLLHUP, EventFlags::EVENT_HUP),
            // TODO: EventFlags::EVENT_NVAL
            (poll::POLLNVAL, EventFlags::from_bits_retain(16)),
            // TODO: 5 remaining poll flags...
        ];

        let pid = redox_rt::sys::posix_getpid();
        let ep_fd = match CACHED_EVENT_FD.get() {
            Some((fd, owner)) if owner == pid => fd,
            inherited => {
                if let Some((fd, _)) = inherited {
                    // The parent's queue: drop this process's reference.
                    let _ = redox_rt::sys::close(fd);
                }
                let ep =
                    redox_rt::sys::open_into_upper("/scheme/event", syscall::O_RDWR | O_CLOEXEC)?;
                CACHED_EVENT_FD.set(Some((ep, pid)));
                ep
            }
        };

        // One registration per distinct fd, with the union of the events
        // asked for: the kernel keeps one registration per (queue, fd), so
        // a second pollfd for the same fd would replace the first one's
        // events (sshd polls its socket twice, POLLIN and POLLOUT, and never
        // saw it writable). `slot_of[i]` is the registration of fds[i].
        let mut slot_stack = [usize::MAX; 64];
        let mut slot_heap = Vec::new();
        let slot_of: &mut [usize] = if fds.len() <= 64 {
            &mut slot_stack[..fds.len()]
        } else {
            slot_heap.resize(fds.len(), usize::MAX);
            &mut slot_heap[..]
        };

        let mut valid_count = 0;
        for pfd in fds.iter_mut() {
            pfd.revents = 0;
            if pfd.fd >= 0 {
                valid_count += 1;
            }
        }

        let total_capacity = (valid_count + 1) * 2;

        let mut stack_buf = [Event::default(); 64];
        let mut heap_buf = Vec::new();

        let buf_slice = if total_capacity <= 64 {
            &mut stack_buf[..total_capacity]
        } else {
            heap_buf.resize(total_capacity, Event::default());
            &mut heap_buf[..]
        };

        // Large sets find an fd's registration through a sorted index.
        let mut by_fd: Vec<(usize, usize)> = Vec::new();
        let indexed = valid_count > 16;

        let mut slots = 0;
        for (original_idx, pfd) in fds.iter().enumerate() {
            if pfd.fd < 0 {
                continue;
            }

            let mut flags = EventFlags::empty();
            for (p, ep) in &event_map[..2] {
                if pfd.events & p > 0 {
                    flags |= *ep;
                }
            }

            let fd = pfd.fd as usize;
            let existing = if indexed {
                match by_fd.binary_search_by_key(&fd, |&(f, _)| f) {
                    Ok(at) => Some(by_fd[at].1),
                    Err(at) => {
                        by_fd.insert(at, (fd, slots));
                        None
                    }
                }
            } else {
                buf_slice[..slots].iter().position(|ev| ev.id == fd)
            };
            let slot = match existing {
                Some(slot) => {
                    buf_slice[slot].flags |= flags;
                    slot
                }
                None => {
                    buf_slice[slots] = Event {
                        id: fd,
                        flags,
                        data: 0,
                    };
                    slots += 1;
                    slots - 1
                }
            };
            slot_of[original_idx] = slot;
        }

        // Each round waits only for what is left of the timeout. A round
        // woken by leftovers of an earlier call (whose fds stay registered
        // in the cached queue) used to wait the whole timeout again, so a
        // busy old fd kept a timed poll from ever timing out (test_socket's
        // 1 s accept timeout waited forever after an interrupted accept).
        let deadline_ms = (timeout > 0).then(|| monotonic_ms() + timeout as u64);

        loop {
            let timeout = match deadline_ms {
                Some(deadline) => deadline.saturating_sub(monotonic_ms()) as c_int,
                None => timeout,
            };
            // A per-call tag in each registration's data: an event left in
            // the cached queue by an earlier call is recognised and dropped.
            let generation = POLL_GENERATION.get().wrapping_add(1) & GENERATION_MASK;
            POLL_GENERATION.set(generation);
            for (slot, ev) in buf_slice[..slots].iter_mut().enumerate() {
                ev.data = slot | (generation << SLOT_BITS);
            }

            let mut input_idx = slots;
            if timeout >= 0 {
                buf_slice[input_idx] = Event {
                    id: syscall::EVENT_TIMEOUT_ID,
                    flags: EventFlags::EVENT_READ,
                    data: timeout as usize,
                };
                input_idx += 1;
            }

            let read_flags = if timeout == 0 { O_NONBLOCK as u64 } else { 0 };
            let write_len = input_idx * size_of::<Event>();

            let metadata = [0, write_len as u64, read_flags];
            let payload_ptr = buf_slice.as_mut_ptr().cast::<u8>();
            let payload_len = core::mem::size_of_val(buf_slice);

            let callback = || {
                redox_rt::sys::sys_call_rw(
                    ep_fd,
                    unsafe { core::slice::from_raw_parts_mut(payload_ptr, payload_len) },
                    syscall::CallFlags::empty(),
                    &metadata,
                )
            };

            let bytes_read = match if let Some(sigmask) = sigmask {
                let allowset = !*sigmask;
                redox_rt::signal::callback_or_signal_async(allowset, callback)
            } else {
                callback()
            } {
                Ok(b) => b,
                Err(err) => {
                    if err.errno == errno::EBADF {
                        CACHED_EVENT_FD.set(None);
                    }
                    return Err(Errno::from(err));
                }
            };

            // The events read follow the registrations in the buffer: the
            // flags each registration got, gathered in place of its request
            // (the request is not needed any more in this round).
            let event_read = bytes_read / size_of::<Event>();
            let mut ready = [EventFlags::empty(); 64];
            let mut ready_heap = Vec::new();
            let ready: &mut [EventFlags] = if slots <= 64 {
                &mut ready[..slots]
            } else {
                ready_heap.resize(slots, EventFlags::empty());
                &mut ready_heap[..]
            };
            let mut timed_out = event_read == 0;
            for event in &buf_slice[input_idx..input_idx + event_read] {
                if event.id == syscall::EVENT_TIMEOUT_ID {
                    timed_out = true;
                    continue;
                }
                let slot = event.data & SLOT_MASK;
                if event.data >> SLOT_BITS != generation
                    || slot >= slots
                    || buf_slice[slot].id != event.id
                {
                    continue;
                }
                ready[slot] |= event.flags;
            }

            let mut count = 0;
            for (original_idx, pfd) in fds.iter_mut().enumerate() {
                if pfd.fd < 0 {
                    continue;
                }
                let flags = ready[slot_of[original_idx]];
                let wanted = pfd.events | poll::POLLERR | poll::POLLHUP | poll::POLLNVAL;
                for (p, ep) in &event_map {
                    if flags.contains(*ep) {
                        pfd.revents |= *p & wanted;
                    }
                }
                if pfd.revents != 0 {
                    count += 1;
                }
            }

            // Woken only by leftovers of an earlier call: wait again, for the
            // rest of the timeout. A round with none left (timeout 0) was the
            // last one.
            if count == 0 && !timed_out && timeout != 0 {
                continue;
            }
            // poll returns the number of pollfds with events, not of events.
            return Ok(count as c_int);
        }
    }
}

fn monotonic_ms() -> u64 {
    let mut ts = syscall::TimeSpec::default();
    let _ = syscall::clock_gettime(syscall::CLOCK_MONOTONIC, &mut ts);
    ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
}
