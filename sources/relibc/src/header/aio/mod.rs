//! `aio.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/aio.h.html>.
//!
//! Each request runs on a thread of its own (started with every signal
//! blocked, so that a notification signal is never taken by it). The
//! request's state is in its aiocb: EINPROGRESS until it completes, then
//! its errno (0 for success) and its return value. Completions bump a
//! counter that aio_suspend and lio_listio wait on with a futex.

use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::{
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering},
};

use crate::{
    error::Errno,
    header::{
        errno::{EAGAIN, EBADF, EINPROGRESS, EINTR, EINVAL, EIO, ESPIPE, ETIMEDOUT},
        fcntl::{F_GETFL, O_APPEND, O_DSYNC, O_SYNC, fcntl},
        pthread::{pthread_create, pthread_detach},
        signal::{
            SIG_SETMASK, SIGEV_SIGNAL, SIGEV_THREAD, pthread_sigmask, sigevent, sigfillset,
            sigqueue,
        },
        bits_pthread_t::pthread_t,
        bits_sigset_t::sigset_t,
        time::{CLOCK_MONOTONIC, clock_gettime, timespec},
        unistd::{fdatasync, fsync, getpid, pread, pwrite, read, write},
    },
    platform::{
        self, Pal, Sys,
        types::{c_int, c_void, off_t, size_t, ssize_t},
    },
};

/// aio_cancel: the requests were cancelled.
pub const AIO_CANCELED: c_int = 0;
/// aio_cancel: a request could not be cancelled (it is in progress).
pub const AIO_NOTCANCELED: c_int = 1;
/// aio_cancel: the requests had completed already.
pub const AIO_ALLDONE: c_int = 2;

/// lio_listio: a read.
pub const LIO_READ: c_int = 0;
/// lio_listio: a write.
pub const LIO_WRITE: c_int = 1;
/// lio_listio: nothing.
pub const LIO_NOP: c_int = 2;

/// lio_listio returns when the requests have completed.
pub const LIO_WAIT: c_int = 0;
/// lio_listio returns once the requests are queued.
pub const LIO_NOWAIT: c_int = 1;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/aio.h.html>.
#[repr(C)]
pub struct aiocb {
    pub aio_fildes: c_int,
    pub aio_lio_opcode: c_int,
    pub aio_reqprio: c_int,
    pub aio_buf: *mut c_void,
    pub aio_nbytes: size_t,
    pub aio_sigevent: sigevent,
    pub aio_offset: off_t,
    /// The request's errno: EINPROGRESS until it completes.
    pub __error: c_int,
    /// What the operation returned.
    pub __return: ssize_t,
    pub __reserved: [*mut c_void; 4],
}

/// Bumped (and woken) at every completion.
static COMPLETIONS: AtomicU32 = AtomicU32::new(0);

/// The requests in progress: (aiocb, descriptor).
static IN_PROGRESS: spin::Mutex<Vec<(usize, c_int)>> = spin::Mutex::new(Vec::new());

#[derive(Clone, Copy)]
enum Op {
    Read,
    Write { append: bool },
    Sync,
    DataSync,
}

/// The requests of one lio_listio call, notified when the last completes.
struct Group {
    remaining: AtomicUsize,
    event: sigevent,
}

struct Job {
    cb: *mut aiocb,
    op: Op,
    group: Option<Arc<Group>>,
}

fn error_of(cb: *const aiocb) -> &'static AtomicI32 {
    unsafe { AtomicI32::from_ptr(ptr::addr_of!((*cb).__error).cast_mut()) }
}

fn notify(event: &sigevent) {
    match event.sigev_notify {
        SIGEV_SIGNAL => {
            let _ = sigqueue(getpid(), event.sigev_signo, event.sigev_value);
        }
        SIGEV_THREAD => {
            if let Some(f) = event.sigev_notify_function {
                f(event.sigev_value);
            }
        }
        _ => {}
    }
}

extern "C" fn worker(arg: *mut c_void) -> *mut c_void {
    let job = unsafe { Box::from_raw(arg.cast::<Job>()) };
    let cb = job.cb;
    let (fd, buf, n, off) = unsafe {
        (
            (*cb).aio_fildes,
            (*cb).aio_buf,
            (*cb).aio_nbytes,
            (*cb).aio_offset,
        )
    };
    platform::ERRNO.set(0);
    let mut ret: ssize_t = match job.op {
        Op::Read => unsafe { pread(fd, buf, n, off) },
        Op::Write { append: true } => unsafe { write(fd, buf, n) },
        Op::Write { append: false } => unsafe { pwrite(fd, buf, n, off) },
        Op::Sync => fsync(fd) as ssize_t,
        Op::DataSync => fdatasync(fd) as ssize_t,
    };
    // Pipes, sockets and terminals have no offset: plain read and write,
    // as glibc.
    if ret < 0 && platform::ERRNO.get() == ESPIPE {
        platform::ERRNO.set(0);
        ret = match job.op {
            Op::Read => unsafe { read(fd, buf, n) },
            Op::Write { .. } => unsafe { write(fd, buf, n) },
            _ => ret,
        };
    }
    let errno = if ret < 0 { platform::ERRNO.get() } else { 0 };
    // The aiocb may be reused once its state says it is done, so the event
    // is copied first.
    let event = unsafe { ptr::read(ptr::addr_of!((*cb).aio_sigevent)) };
    unsafe { (*cb).__return = ret };
    IN_PROGRESS.lock().retain(|&(p, _)| p != cb as usize);
    error_of(cb).store(errno, Ordering::Release);
    COMPLETIONS.fetch_add(1, Ordering::Release);
    crate::sync::futex_wake(&COMPLETIONS, i32::MAX);

    notify(&event);
    if let Some(group) = job.group {
        if group.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            notify(&group.event);
        }
    }
    ptr::null_mut()
}

/// Starts a request; -1 and errno when it cannot be.
fn submit(cb: *mut aiocb, op: Op, group: Option<Arc<Group>>) -> c_int {
    let Some(cb_ref) = (unsafe { cb.as_mut() }) else {
        platform::ERRNO.set(EINVAL);
        return -1;
    };
    let fd = cb_ref.aio_fildes;
    let flags = unsafe { fcntl(fd, F_GETFL, 0) };
    if flags < 0 {
        platform::ERRNO.set(EBADF);
        return -1;
    }
    let op = match op {
        Op::Write { .. } => Op::Write {
            append: flags & O_APPEND != 0,
        },
        other => other,
    };
    if matches!(op, Op::Read | Op::Write { append: false })
        && (cb_ref.aio_offset < 0 || ssize_t::try_from(cb_ref.aio_nbytes).is_err())
    {
        platform::ERRNO.set(EINVAL);
        return -1;
    }
    cb_ref.__return = -1;
    error_of(cb).store(EINPROGRESS, Ordering::Release);
    IN_PROGRESS.lock().push((cb as usize, fd));

    let job = Box::into_raw(Box::new(Job { cb, op, group }));
    // The thread starts with every signal blocked.
    let mut all = MaybeUninit::<sigset_t>::uninit();
    let mut old = MaybeUninit::<sigset_t>::uninit();
    unsafe {
        sigfillset(all.as_mut_ptr());
        pthread_sigmask(SIG_SETMASK, all.as_ptr(), old.as_mut_ptr());
    }
    let mut thread: pthread_t = ptr::null_mut();
    let r = unsafe { pthread_create(&mut thread, ptr::null(), worker, job.cast()) };
    unsafe { pthread_sigmask(SIG_SETMASK, old.as_ptr(), ptr::null_mut()) };
    if r != 0 {
        drop(unsafe { Box::from_raw(job) });
        IN_PROGRESS.lock().retain(|&(p, _)| p != cb as usize);
        error_of(cb).store(EAGAIN, Ordering::Release);
        platform::ERRNO.set(EAGAIN);
        return -1;
    }
    unsafe { pthread_detach(thread) };
    0
}

/// Waits for a completion after `seen`, until `deadline` (monotonic).
fn wait_completion(seen: u32, deadline: Option<&timespec>) -> Result<(), c_int> {
    match unsafe { Sys::futex_wait(COMPLETIONS.as_ptr(), seen, deadline) } {
        Ok(()) | Err(Errno(EAGAIN)) => Ok(()),
        Err(Errno(ETIMEDOUT)) => Err(EAGAIN),
        Err(Errno(EINTR)) => Err(EINTR),
        Err(Errno(e)) => Err(e),
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_read.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_read(aiocbp: *mut aiocb) -> c_int {
    submit(aiocbp, Op::Read, None)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_write.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_write(aiocbp: *mut aiocb) -> c_int {
    submit(aiocbp, Op::Write { append: false }, None)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_fsync.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_fsync(operation: c_int, aiocbp: *mut aiocb) -> c_int {
    let op = match operation {
        O_SYNC => Op::Sync,
        O_DSYNC => Op::DataSync,
        _ => {
            platform::ERRNO.set(EINVAL);
            return -1;
        }
    };
    submit(aiocbp, op, None)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_error.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_error(aiocbp: *const aiocb) -> c_int {
    if aiocbp.is_null() {
        platform::ERRNO.set(EINVAL);
        return -1;
    }
    error_of(aiocbp).load(Ordering::Acquire)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_return.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_return(aiocbp: *mut aiocb) -> ssize_t {
    if aiocbp.is_null() || error_of(aiocbp).load(Ordering::Acquire) == EINPROGRESS {
        platform::ERRNO.set(EINVAL);
        return -1;
    }
    unsafe { (*aiocbp).__return }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_cancel.html>.
///
/// A request runs as soon as it is made, so one still in progress cannot
/// be cancelled (AIO_NOTCANCELED); otherwise all are done (AIO_ALLDONE).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_cancel(fildes: c_int, aiocbp: *mut aiocb) -> c_int {
    if unsafe { fcntl(fildes, F_GETFL, 0) } < 0 {
        platform::ERRNO.set(EBADF);
        return -1;
    }
    if let Some(cb) = unsafe { aiocbp.as_ref() } {
        if cb.aio_fildes != fildes {
            platform::ERRNO.set(EINVAL);
            return -1;
        }
    }
    let in_progress = IN_PROGRESS
        .lock()
        .iter()
        .any(|&(p, fd)| fd == fildes && (aiocbp.is_null() || p == aiocbp as usize));
    if in_progress {
        AIO_NOTCANCELED
    } else {
        AIO_ALLDONE
    }
}

fn deadline_after(timeout: *const timespec) -> Result<Option<timespec>, c_int> {
    let Some(t) = (unsafe { timeout.as_ref() }) else {
        return Ok(None);
    };
    if t.tv_nsec < 0 || t.tv_nsec >= 1_000_000_000 || t.tv_sec < 0 {
        return Err(EINVAL);
    }
    let mut now = timespec::default();
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut now) };
    let mut deadline = timespec {
        tv_sec: now.tv_sec + t.tv_sec,
        tv_nsec: now.tv_nsec + t.tv_nsec,
    };
    if deadline.tv_nsec >= 1_000_000_000 {
        deadline.tv_sec += 1;
        deadline.tv_nsec -= 1_000_000_000;
    }
    Ok(Some(deadline))
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_suspend.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_suspend(
    list: *const *const aiocb,
    nent: c_int,
    timeout: *const timespec,
) -> c_int {
    let list = if list.is_null() || nent <= 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(list, nent as usize) }
    };
    let deadline = match deadline_after(timeout) {
        Ok(d) => d,
        Err(e) => {
            platform::ERRNO.set(e);
            return -1;
        }
    };
    loop {
        let seen = COMPLETIONS.load(Ordering::Acquire);
        if list
            .iter()
            .any(|&cb| !cb.is_null() && error_of(cb).load(Ordering::Acquire) != EINPROGRESS)
        {
            return 0;
        }
        if let Err(e) = wait_completion(seen, deadline.as_ref()) {
            platform::ERRNO.set(e);
            return -1;
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/lio_listio.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lio_listio(
    mode: c_int,
    list: *const *mut aiocb,
    nent: c_int,
    sig: *mut sigevent,
) -> c_int {
    if mode != LIO_WAIT && mode != LIO_NOWAIT || nent < 0 {
        platform::ERRNO.set(EINVAL);
        return -1;
    }
    let list = if list.is_null() || nent == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(list, nent as usize) }
    };
    let requests: Vec<(*mut aiocb, Op)> = list
        .iter()
        .filter(|cb| !cb.is_null())
        .filter_map(|&cb| match unsafe { (*cb).aio_lio_opcode } {
            LIO_READ => Some((cb, Op::Read)),
            LIO_WRITE => Some((cb, Op::Write { append: false })),
            _ => None,
        })
        .collect();

    let group = match unsafe { sig.as_ref() } {
        Some(event) if mode == LIO_NOWAIT && event.sigev_notify != crate::header::signal::SIGEV_NONE => {
            Some(Arc::new(Group {
                remaining: AtomicUsize::new(requests.len()),
                event: event.clone(),
            }))
        }
        _ => None,
    };
    let mut failed = false;
    for &(cb, op) in &requests {
        if submit(cb, op, group.clone()) < 0 {
            failed = true;
            if let Some(g) = &group {
                if g.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    notify(&g.event);
                }
            }
        }
    }
    if requests.is_empty() {
        if let Some(g) = &group {
            notify(&g.event);
        }
    }

    if mode == LIO_WAIT {
        loop {
            let seen = COMPLETIONS.load(Ordering::Acquire);
            if requests
                .iter()
                .all(|&(cb, _)| error_of(cb).load(Ordering::Acquire) != EINPROGRESS)
            {
                break;
            }
            if let Err(e) = wait_completion(seen, None) {
                platform::ERRNO.set(e);
                return -1;
            }
        }
        if failed
            || requests
                .iter()
                .any(|&(cb, _)| error_of(cb).load(Ordering::Acquire) != 0)
        {
            platform::ERRNO.set(EIO);
            return -1;
        }
        return 0;
    }
    if failed {
        platform::ERRNO.set(EAGAIN);
        return -1;
    }
    0
}
