use super::{
    super::{
        PalEpoll,
        types::{c_int, c_uint},
    },
    Sys,
};

use crate::{
    error::Errno,
    header::{bits_sigset_t::sigset_t, errno::*, fcntl::*, sys_epoll::*},
    sync::Mutex,
};
use alloc::collections::BTreeMap;
use core::{
    mem, ptr, slice,
    sync::atomic::{AtomicBool, Ordering},
};
use syscall::{data::Event, flag::EVENT_READ};

/// Registrations: (epoll fd, fd) -> registration.
///
/// The event queue reports a file's readiness when it is registered and
/// then only on changes (edge-triggered). epoll is level-triggered unless
/// EPOLLET or EPOLLONESHOT is given: a file that is still ready must be
/// reported by the next wait too. So a wait that reported such a file marks
/// it, and the next wait registers it again before blocking, which makes
/// the kernel queue an event if the file is still ready at that point.
static LEVEL: Mutex<BTreeMap<(usize, c_int), Level>> = Mutex::new(BTreeMap::new());

/// Set once LEVEL has had an entry, so that close() of other files does
/// not take the lock.
static LEVEL_USED: AtomicBool = AtomicBool::new(false);

/// A child forked while another thread held LEVEL (a wait re-arming its
/// files) would find it locked for good: its next close() hung, as
/// CPython's subprocess children close fds before exec. fork() takes the
/// lock first and both sides release it. (Not a pthread_atfork() handler
/// registered at the first epoll_ctl() any more: those ran only when the
/// registering thread forked, and before the application's own prepare
/// handlers, whose close() then waited for good.)
pub(crate) fn lock_level_for_fork() {
    unsafe { LEVEL.manual_lock() };
}

/// Releases [`lock_level_for_fork`], in the parent and in the child.
pub(crate) fn unlock_level_after_fork() {
    unsafe { LEVEL.manual_unlock() };
}

/// Forgets the level-triggered registrations of `fd`, as an epoll file or
/// as a watched file, when it is closed (or replaced by dup2). They stayed:
/// a new epoll file and files that got the same numbers inherited them, so
/// the next wait registered an old file's readiness and returned at once
/// with an fd its caller never added (CPython test_selectors: select(1.5)
/// returned after 0.1 ms following test_select).
pub(crate) fn forget_fd(fd: c_int) {
    if !LEVEL_USED.load(Ordering::Relaxed) {
        return;
    }
    let Ok(epfd) = usize::try_from(fd) else {
        return;
    };
    LEVEL
        .lock()
        .retain(|&(level_epfd, level_fd), _| level_epfd != epfd && level_fd != fd);
}

/// Registers `fd` again with every epoll file watching it, after the fd
/// was pointed at another file (bind or connect of a socket replaces it).
/// The event queue had registered the old file.
pub(crate) fn reregister_fd(fd: c_int) {
    if !LEVEL_USED.load(Ordering::Relaxed) {
        return;
    }
    for (&(epfd, level_fd), registration) in LEVEL.lock().iter_mut() {
        if level_fd != fd {
            continue;
        }
        registration.rearm = false;
        let _ = redox_rt::sys::posix_write(
            epfd,
            &Event {
                id: fd as usize,
                flags: epoll_to_event_flags(registration.events),
                data: registration.data,
            },
        );
    }
}

struct Level {
    /// Level-triggered (neither EPOLLET nor EPOLLONESHOT). The table holds
    /// every registration, so that ADD of a registered fd fails with
    /// EEXIST and MOD or DEL of an unregistered one with ENOENT.
    level: bool,
    events: c_uint,
    data: usize,
    /// Reported by the last wait: check its readiness again.
    rearm: bool,
}

fn epoll_to_event_flags(epoll: c_uint) -> syscall::EventFlags {
    let mut event_flags = syscall::EventFlags::empty();

    if epoll & EPOLLIN != 0 {
        event_flags |= syscall::EventFlags::EVENT_READ;
    }

    if epoll & EPOLLOUT != 0 {
        event_flags |= syscall::EventFlags::EVENT_WRITE;
    }

    if epoll & EPOLLERR != 0 {
        event_flags |= syscall::EventFlags::EVENT_ERR;
    }

    if epoll & EPOLLHUP != 0 {
        event_flags |= syscall::EventFlags::EVENT_HUP;
    }

    /*TODO: support more EPOLL flags  */
    let unsupported = !(EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP);
    if epoll & unsupported != 0 {
        log::trace!("epoll unsupported flags 0x{:X}", epoll & unsupported);
    }

    event_flags
}

fn event_flags_to_epoll(flags: syscall::EventFlags) -> c_uint {
    let mut epoll = 0;

    if flags.contains(syscall::EventFlags::EVENT_READ) {
        epoll |= EPOLLIN;
    }

    if flags.contains(syscall::EventFlags::EVENT_WRITE) {
        epoll |= EPOLLOUT;
    }

    if flags.contains(syscall::EventFlags::EVENT_HUP) {
        epoll |= EPOLLHUP;
    }

    if flags.contains(syscall::EventFlags::EVENT_ERR) {
        epoll |= EPOLLERR;
    }

    epoll
}

/// Nesting depth up to which [`rearm`] follows epoll instances registered in
/// other epoll instances (Linux allows 5 levels).
const MAX_NESTING: usize = 5;

/// Before a wait on `epfd`: registers again the files that the last wait
/// reported and that are level-triggered, so that the kernel queues an event
/// if they are still ready.
///
/// An epoll instance registered in `epfd` is ready while one of its own
/// files is ready, but the kernel only sees whether its queue has events.
/// A wait on that inner instance takes its events and leaves its
/// level-triggered files marked for re-registration at its next wait, so
/// its queue looks empty although a file is still ready. Re-register those
/// files first, and then the inner instance in `epfd`.
fn rearm(level: &mut BTreeMap<(usize, c_int), Level>, epfd: usize, depth: usize) {
    let fds: alloc::vec::Vec<c_int> = level
        .range((epfd, c_int::MIN)..=(epfd, c_int::MAX))
        .map(|(&(_, fd), _)| fd)
        .collect();
    for fd in fds {
        let inner_pending = depth < MAX_NESTING && rearm_inner(level, fd, depth + 1);
        let Some(registration) = level.get_mut(&(epfd, fd)) else {
            continue;
        };
        if !registration.rearm && !inner_pending {
            continue;
        }
        registration.rearm = false;
        // A failure (the file was closed meanwhile) only means there is
        // nothing to report for it.
        let _ = redox_rt::sys::posix_write(
            epfd,
            &Event {
                id: fd as usize,
                flags: epoll_to_event_flags(registration.events),
                data: registration.data,
            },
        );
    }
}

/// If `fd` is an epoll instance with files to register again, registers
/// them (see [`rearm`]) and returns true.
fn rearm_inner(level: &mut BTreeMap<(usize, c_int), Level>, fd: c_int, depth: usize) -> bool {
    let Ok(inner) = usize::try_from(fd) else {
        return false;
    };
    let pending = level
        .range((inner, c_int::MIN)..=(inner, c_int::MAX))
        .any(|(_, registration)| registration.rearm);
    if pending {
        rearm(level, inner, depth);
    }
    pending
}

impl Sys {
    pub(crate) fn redox_epoll_ctl(
        epfd: usize,
        op: c_int,
        fd: c_int,
        event: Option<&mut epoll_event>,
    ) -> Result<(), Errno> {
        match op {
            EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
                let Some(event) = event else {
                    return Err(Errno(EINVAL));
                };
                if usize::try_from(fd) == Ok(epfd) {
                    return Err(Errno(EINVAL));
                }
                let registered = LEVEL.lock().contains_key(&(epfd, fd));
                if op == EPOLL_CTL_ADD && registered {
                    return Err(Errno(EEXIST));
                }
                if op == EPOLL_CTL_MOD && !registered {
                    return Err(Errno(ENOENT));
                }
                // An epoll instance being added: let its still-ready files
                // queue events again, so that the kernel sees it as ready.
                rearm_inner(&mut LEVEL.lock(), fd, 1);
                redox_rt::sys::posix_write(
                    epfd,
                    &Event {
                        id: fd as usize,
                        flags: epoll_to_event_flags(event.events),
                        data: event.data.into(),
                    },
                )?;
                LEVEL_USED.store(true, Ordering::Relaxed);
                LEVEL.lock().insert(
                    (epfd, fd),
                    Level {
                        level: event.events & (EPOLLET | EPOLLONESHOT) == 0,
                        events: event.events,
                        data: event.data.into(),
                        rearm: false,
                    },
                );
            }
            EPOLL_CTL_DEL => {
                let registered = LEVEL.lock().remove(&(epfd, fd)).is_some();
                redox_rt::sys::posix_write(
                    epfd,
                    &Event {
                        id: fd as usize,
                        flags: syscall::EventFlags::empty(),
                        // data is not required
                        data: 0,
                    },
                )?;
                if !registered {
                    return Err(Errno(ENOENT));
                }
            }
            _ => return Err(Errno(EINVAL)),
        }
        Ok(())
    }

    pub(crate) fn redox_epoll_pwait(
        epfd: usize,
        events: &mut [epoll_event],
        timeout: c_int,
        sigmask: Option<&sigset_t>,
    ) -> Result<usize, Errno> {
        const { assert!(mem::size_of::<epoll_event>() == mem::size_of::<Event>()) }

        rearm(&mut LEVEL.lock(), epfd, 0);
        if timeout != -1 {
            register_timeout(epfd, timeout)?;
        }
        let mut callback = || {
            syscall::read(
                epfd,
                // SAFETY: the const assert guarantees the same size
                unsafe {
                    slice::from_raw_parts_mut(
                        events.as_mut_ptr().cast::<u8>(),
                        events.len() * mem::size_of::<syscall::Event>(),
                    )
                },
            )
        };

        let bytes_read = if let Some(sigmask) = sigmask {
            // Allowset is inverse of sigset mask
            let allowset = !sigmask;
            redox_rt::signal::callback_or_signal_async(allowset, callback)
        } else {
            callback()
        }?;

        let read = bytes_read as usize / mem::size_of::<syscall::Event>();
        assert!(read <= events.len());

        let events_ptr = events.as_mut_ptr();
        let mut count = 0;
        let mut reported = alloc::vec::Vec::new();

        for i in 0..read {
            // SAFETY:
            // We already checked the size and it's aligned
            unsafe {
                let event_ptr = events_ptr.add(i) as *const syscall::Event;
                let event = ptr::read(event_ptr);

                if event.id == syscall::EVENT_TIMEOUT_ID {
                    continue;
                }
                reported.push(event.id);
                let new_event =
                    epoll_event::new(event_flags_to_epoll(event.flags), event.data.into());
                events_ptr.add(count).write(new_event);
                count += 1;
            }
        }

        // Level-triggered files that were reported: check them again next time.
        let mut level = LEVEL.lock();
        for id in reported {
            let Ok(fd) = c_int::try_from(id) else {
                continue;
            };
            if let Some(registration) = level.get_mut(&(epfd, fd))
                && registration.level
            {
                registration.rearm = true;
            }
        }
        drop(level);

        Ok(count)
    }
}

impl PalEpoll for Sys {
    fn epoll_create1(flags: c_int) -> Result<c_int, Errno> {
        match redox_rt::sys::open("/scheme/event", (O_RDWR | flags) as usize) {
            Ok(fd) => Ok(fd as c_int),
            Err(e) => Err(Errno::from(e)),
        }
    }

    fn epoll_ctl(
        epfd: c_int,
        op: c_int,
        fd: c_int,
        event: Option<&mut epoll_event>,
    ) -> Result<(), Errno> {
        let epfd = usize::try_from(epfd).map_err(|_| Errno(EBADFD))?;
        Self::redox_epoll_ctl(epfd, op, fd, event)
    }

    fn epoll_pwait(
        epfd: c_int,
        events: &mut [epoll_event],
        timeout: c_int,
        sigmask: Option<&sigset_t>,
    ) -> Result<usize, Errno> {
        let epfd = usize::try_from(epfd).map_err(|_| Errno(EBADFD))?;
        Self::redox_epoll_pwait(epfd, events, timeout, sigmask)
    }
}

fn register_timeout(epfd: usize, timeout: i32) -> Result<usize, Errno> {
    if timeout < 0 {
        return Err(Errno(EINVAL));
    }
    Ok(redox_rt::sys::posix_write(
        epfd,
        &Event {
            id: syscall::EVENT_TIMEOUT_ID,
            flags: EVENT_READ,
            data: timeout as usize,
        },
    )?)
}
