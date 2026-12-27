//! `mqueue.h` implementation: POSIX message queues, kept by ipcd's mqueue
//! scheme. A queue descriptor is a file descriptor on that scheme.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/mqueue.h.html>.

use alloc::{boxed::Box, collections::BTreeMap, format, string::String, vec};
use core::{mem::MaybeUninit, ptr};
use spin::Mutex;

use crate::{
    c_str::CStr,
    header::{
        bits_pthread_t::pthread_t,
        bits_sigset_t::sigset_t,
        errno::{EACCES, ECANCELED, EINTR, EINVAL, ENOMEM},
        fcntl::{F_GETFL, F_SETFL, O_CLOEXEC, O_CREAT, O_NONBLOCK, fcntl, open},
        pthread::{pthread_create, pthread_detach},
        signal::{
            SIG_SETMASK, SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD, pthread_sigmask, sigevent,
            sigfillset, sigqueue,
        },
        time::timespec,
        unistd::{close, getpid, read, unlink, write},
    },
    platform::{
        ERRNO,
        types::{c_char, c_int, c_long, c_uint, c_void, mode_t, size_t, ssize_t},
    },
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/mqueue.h.html>.
pub type mqd_t = c_int;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/mqueue.h.html>.
#[repr(C)]
pub struct mq_attr {
    pub mq_flags: c_long,
    pub mq_maxmsg: c_long,
    pub mq_msgsize: c_long,
    pub mq_curmsgs: c_long,
    pub __reserved: [c_long; 4],
}

/// This process's notification registrations: queue descriptor -> the
/// registration's descriptor, and whether a thread reads it (else, for
/// SIGEV_NONE, it is only held).
static REGISTRATIONS: Mutex<BTreeMap<mqd_t, (c_int, bool)>> = Mutex::new(BTreeMap::new());

/// A new descriptor for queue `mqd`, for `what` (see ipcd's mqueue scheme).
fn dup_for(mqd: mqd_t, what: &str) -> c_int {
    #[cfg(target_os = "redox")]
    {
        match redox_rt::sys::dup(mqd as usize, what.as_bytes()) {
            Ok(fd) => fd as c_int,
            Err(e) => {
                ERRNO.set(e.errno);
                -1
            }
        }
    }
    #[cfg(not(target_os = "redox"))]
    {
        let _ = (mqd, what);
        ERRNO.set(crate::header::errno::ENOSYS);
        -1
    }
}

/// The scheme path of queue `name` ("/NAME"), with what follows it.
fn queue_path(name: *const c_char, rest: &str) -> Result<String, c_int> {
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(name) = name.strip_prefix(b"/") else {
        return Err(EINVAL);
    };
    if name.is_empty() {
        return Err(EINVAL);
    }
    if name.contains(&b'/') {
        return Err(EACCES);
    }
    let name = core::str::from_utf8(name).map_err(|_| EINVAL)?;
    Ok(format!("/scheme/mqueue/{name}{rest}\0"))
}

/// A wait cut short by a signal is EINTR.
fn interrupted() {
    if ERRNO.get() == ECANCELED {
        ERRNO.set(EINTR);
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_open.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_open(name: *const c_char, oflag: c_int, mut __valist: ...) -> mqd_t {
    let mut rest = String::new();
    let mut mode: mode_t = 0;
    if oflag & O_CREAT != 0 {
        mode = unsafe { __valist.next_arg::<c_uint>() } as mode_t;
        let attr = unsafe { __valist.next_arg::<*const mq_attr>() };
        if let Some(attr) = unsafe { attr.as_ref() } {
            if attr.mq_maxmsg <= 0 || attr.mq_msgsize <= 0 {
                ERRNO.set(EINVAL);
                return -1;
            }
            rest = format!("/{}/{}", attr.mq_maxmsg, attr.mq_msgsize);
        }
    }
    let path = match queue_path(name, &rest) {
        Ok(path) => path,
        Err(e) => {
            ERRNO.set(e);
            return -1;
        }
    };
    unsafe { open(path.as_ptr().cast(), oflag | O_CLOEXEC, mode) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_close.html>.
#[unsafe(no_mangle)]
pub extern "C" fn mq_close(mqdes: mqd_t) -> c_int {
    if REGISTRATIONS.lock().contains_key(&mqdes) {
        unsafe { mq_notify(mqdes, ptr::null()) };
    }
    close(mqdes)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_unlink.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_unlink(name: *const c_char) -> c_int {
    match queue_path(name, "") {
        Ok(path) => unsafe { unlink(path.as_ptr().cast()) },
        Err(e) => {
            ERRNO.set(e);
            -1
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_getattr.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_getattr(mqdes: mqd_t, mqstat: *mut mq_attr) -> c_int {
    let flags = unsafe { fcntl(mqdes, F_GETFL) };
    if flags < 0 {
        return -1;
    }
    let fd = dup_for(mqdes, "attr");
    if fd < 0 {
        return -1;
    }
    let mut words = [0_u64; 3];
    let n = unsafe { read(fd, words.as_mut_ptr().cast(), size_of_val(&words)) };
    close(fd);
    if n != size_of_val(&words) as ssize_t {
        if n >= 0 {
            ERRNO.set(ENOMEM);
        }
        return -1;
    }
    if let Some(attr) = unsafe { mqstat.as_mut() } {
        *attr = mq_attr {
            mq_flags: c_long::from(flags & O_NONBLOCK),
            mq_maxmsg: words[0] as c_long,
            mq_msgsize: words[1] as c_long,
            mq_curmsgs: words[2] as c_long,
            __reserved: [0; 4],
        };
    }
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_setattr.html>.
///
/// Only mq_flags (O_NONBLOCK) changes; the other attributes are fixed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_setattr(
    mqdes: mqd_t,
    mqstat: *const mq_attr,
    omqstat: *mut mq_attr,
) -> c_int {
    if !omqstat.is_null() && unsafe { mq_getattr(mqdes, omqstat) } < 0 {
        return -1;
    }
    let Some(new) = (unsafe { mqstat.as_ref() }) else {
        ERRNO.set(EINVAL);
        return -1;
    };
    let flags = unsafe { fcntl(mqdes, F_GETFL) };
    if flags < 0 {
        return -1;
    }
    let flags = flags & !O_NONBLOCK | (new.mq_flags as c_int & O_NONBLOCK);
    if unsafe { fcntl(mqdes, F_SETFL, flags) } < 0 {
        return -1;
    }
    0
}

/// The descriptor a timed operation uses: `mqdes` itself if it does not
/// block, else one ending the wait at `abstime`. -1 and errno on error.
fn timed(mqdes: mqd_t, abstime: *const timespec) -> c_int {
    let Some(t) = (unsafe { abstime.as_ref() }) else {
        ERRNO.set(EINVAL);
        return -1;
    };
    if !(0..1_000_000_000).contains(&t.tv_nsec) {
        ERRNO.set(EINVAL);
        return -1;
    }
    let flags = unsafe { fcntl(mqdes, F_GETFL) };
    if flags < 0 {
        return -1;
    }
    if flags & O_NONBLOCK != 0 {
        return mqdes;
    }
    dup_for(mqdes, &format!("deadline/{}/{}", t.tv_sec, t.tv_nsec))
}

fn send(fd: c_int, msg_ptr: *const c_char, msg_len: size_t, msg_prio: c_uint) -> c_int {
    let mut message = vec![0_u8; 4 + msg_len];
    message[..4].copy_from_slice(&msg_prio.to_ne_bytes());
    unsafe { ptr::copy_nonoverlapping(msg_ptr.cast::<u8>(), message[4..].as_mut_ptr(), msg_len) };
    let n = unsafe { write(fd, message.as_ptr().cast(), message.len()) };
    if n < 0 {
        interrupted();
        return -1;
    }
    0
}

fn receive(fd: c_int, msg_ptr: *mut c_char, msg_len: size_t, msg_prio: *mut c_uint) -> ssize_t {
    let mut message = vec![0_u8; 4 + msg_len];
    let n = unsafe { read(fd, message.as_mut_ptr().cast(), message.len()) };
    if n < 4 {
        if n < 0 {
            interrupted();
        } else {
            ERRNO.set(EINVAL);
        }
        return -1;
    }
    let len = n as usize - 4;
    unsafe {
        ptr::copy_nonoverlapping(message[4..].as_ptr(), msg_ptr.cast::<u8>(), len);
        if !msg_prio.is_null() {
            msg_prio.write(c_uint::from_ne_bytes(message[..4].try_into().unwrap()));
        }
    }
    len as ssize_t
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_send.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_send(
    mqdes: mqd_t,
    msg_ptr: *const c_char,
    msg_len: size_t,
    msg_prio: c_uint,
) -> c_int {
    send(mqdes, msg_ptr, msg_len, msg_prio)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_timedsend.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_timedsend(
    mqdes: mqd_t,
    msg_ptr: *const c_char,
    msg_len: size_t,
    msg_prio: c_uint,
    abstime: *const timespec,
) -> c_int {
    let fd = timed(mqdes, abstime);
    if fd < 0 {
        return -1;
    }
    let r = send(fd, msg_ptr, msg_len, msg_prio);
    if fd != mqdes {
        let errno = ERRNO.get();
        close(fd);
        ERRNO.set(errno);
    }
    r
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_receive.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_receive(
    mqdes: mqd_t,
    msg_ptr: *mut c_char,
    msg_len: size_t,
    msg_prio: *mut c_uint,
) -> ssize_t {
    receive(mqdes, msg_ptr, msg_len, msg_prio)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_timedreceive.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_timedreceive(
    mqdes: mqd_t,
    msg_ptr: *mut c_char,
    msg_len: size_t,
    msg_prio: *mut c_uint,
    abstime: *const timespec,
) -> ssize_t {
    let fd = timed(mqdes, abstime);
    if fd < 0 {
        return -1;
    }
    let r = receive(fd, msg_ptr, msg_len, msg_prio);
    if fd != mqdes {
        let errno = ERRNO.get();
        close(fd);
        ERRNO.set(errno);
    }
    r
}

struct Notification {
    mqdes: mqd_t,
    fd: c_int,
    event: sigevent,
}

extern "C" fn notifier(arg: *mut c_void) -> *mut c_void {
    let job = unsafe { Box::from_raw(arg.cast::<Notification>()) };
    let mut byte = 0_u8;
    // 1 byte: notify; 0: the registration was removed.
    let n = unsafe { read(job.fd, (&raw mut byte).cast(), 1) };
    {
        let mut registrations = REGISTRATIONS.lock();
        if registrations.get(&job.mqdes) == Some(&(job.fd, true)) {
            registrations.remove(&job.mqdes);
        }
    }
    close(job.fd);
    if n == 1 {
        match job.event.sigev_notify {
            SIGEV_SIGNAL => {
                let _ = sigqueue(getpid(), job.event.sigev_signo, job.event.sigev_value);
            }
            SIGEV_THREAD => {
                if let Some(f) = job.event.sigev_notify_function {
                    f(job.event.sigev_value);
                }
            }
            _ => {}
        }
    }
    ptr::null_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mq_notify.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_notify(mqdes: mqd_t, notification: *const sigevent) -> c_int {
    let Some(event) = (unsafe { notification.as_ref() }) else {
        // Unregister: a waiting notifier thread reads 0 bytes and ends.
        let fd = dup_for(mqdes, "unnotify");
        if fd < 0 {
            return -1;
        }
        close(fd);
        if let Some((fd, false)) = REGISTRATIONS.lock().remove(&mqdes) {
            // SIGEV_NONE: no thread to close it.
            close(fd);
        }
        return 0;
    };
    if !matches!(event.sigev_notify, SIGEV_NONE | SIGEV_SIGNAL | SIGEV_THREAD) {
        ERRNO.set(EINVAL);
        return -1;
    }
    let fd = dup_for(mqdes, "notify");
    if fd < 0 {
        return -1;
    }
    let thread = event.sigev_notify != SIGEV_NONE;
    REGISTRATIONS.lock().insert(mqdes, (fd, thread));
    if !thread {
        return 0;
    }
    let job = Box::into_raw(Box::new(Notification {
        mqdes,
        fd,
        event: event.clone(),
    }));
    // The thread starts with every signal blocked.
    let mut all = MaybeUninit::<sigset_t>::uninit();
    let mut old = MaybeUninit::<sigset_t>::uninit();
    unsafe {
        sigfillset(all.as_mut_ptr());
        pthread_sigmask(SIG_SETMASK, all.as_ptr(), old.as_mut_ptr());
    }
    let mut thread: pthread_t = ptr::null_mut();
    let r = unsafe { pthread_create(&mut thread, ptr::null(), notifier, job.cast()) };
    unsafe { pthread_sigmask(SIG_SETMASK, old.as_ptr(), ptr::null_mut()) };
    if r != 0 {
        drop(unsafe { Box::from_raw(job) });
        REGISTRATIONS.lock().remove(&mqdes);
        close(fd);
        ERRNO.set(r);
        return -1;
    }
    unsafe { pthread_detach(thread) };
    0
}
