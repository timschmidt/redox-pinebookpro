//! `semaphore.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/semaphore.h.html>.

use alloc::vec::Vec;
use core::{ffi::CStr, ptr};

use crate::{
    c_str::CString,
    error::ResultExt,
    header::{
        errno,
        fcntl::{O_CREAT, O_EXCL, O_RDWR},
        limits::NAME_MAX,
        sys_mman::{self, MAP_FAILED, MAP_SHARED, PROT_READ, PROT_WRITE},
        time::{self, timespec},
        unistd,
    },
    platform::{
        self,
        types::{c_char, c_int, c_long, c_uint, c_void, clockid_t, mode_t, off_t},
    },
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/semaphore.h.html>.
// TODO: Statically verify size and align
#[repr(C)]
#[derive(Clone, Copy)]
pub union sem_t {
    pub size: [c_char; 4],
    pub align: c_long,
}
pub type RlctSempahore = crate::sync::Semaphore;

/// Returned by `sem_open` on failure (`#define SEM_FAILED ((sem_t *) 0)`).
pub const SEM_FAILED: *mut sem_t = ptr::null_mut();

/// Largest value a semaphore can hold.
pub const SEM_VALUE_MAX: c_uint = 2147483647;

/// A named semaphore is one page of shared memory, `/scheme/shm/sem.NAME` (as
/// glibc keeps them in `/dev/shm/sem.NAME`). Futexes in shared memory are
/// keyed by physical address, so waiters in any process see posts.
const NAMED_SEM_SIZE: usize = 4096;

/// The shared memory object name for semaphore `name` ("/NAME": one leading
/// slash, no others).
fn named_sem_shm_name(name: *const c_char) -> Result<CString, c_int> {
    if name.is_null() {
        return Err(errno::EINVAL);
    }
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let base = bytes.strip_prefix(b"/").unwrap_or(bytes);
    if base.is_empty() || base.contains(&b'/') {
        return Err(errno::EINVAL);
    }
    if base.len() + 4 > NAME_MAX {
        return Err(errno::ENAMETOOLONG);
    }
    let mut shm_name = Vec::with_capacity(base.len() + 6);
    shm_name.extend_from_slice(b"/sem.");
    shm_name.extend_from_slice(base);
    CString::new(shm_name).map_err(|_| errno::EINVAL)
}

unsafe fn open_named(name: *const c_char, oflag: c_int, mode: mode_t, value: c_uint) -> Result<*mut sem_t, c_int> {
    let shm_name = named_sem_shm_name(name)?;
    if oflag & O_CREAT == O_CREAT && value > SEM_VALUE_MAX {
        return Err(errno::EINVAL);
    }

    // Create it exclusively first, to know whether to initialise it.
    let mut created = false;
    let mut fd = -1;
    if oflag & O_CREAT == O_CREAT {
        fd = unsafe { sys_mman::shm_open(shm_name.as_ptr(), O_RDWR | O_CREAT | O_EXCL, mode) };
        if fd >= 0 {
            created = true;
        } else if platform::ERRNO.get() != errno::EEXIST || oflag & O_EXCL == O_EXCL {
            return Err(platform::ERRNO.get());
        }
    }
    if fd < 0 {
        fd = unsafe { sys_mman::shm_open(shm_name.as_ptr(), O_RDWR, 0) };
        if fd < 0 {
            return Err(platform::ERRNO.get());
        }
    }

    // Size it here too when opening one that its creator has not sized yet:
    // growing to the same size keeps the contents.
    if unistd::ftruncate(fd, NAMED_SEM_SIZE as off_t) < 0 {
        let err = platform::ERRNO.get();
        unistd::close(fd);
        if created {
            unsafe { sys_mman::shm_unlink(shm_name.as_ptr()) };
        }
        return Err(err);
    }
    let addr = unsafe {
        sys_mman::mmap(
            ptr::null_mut(),
            NAMED_SEM_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        )
    };
    let err = platform::ERRNO.get();
    unistd::close(fd);
    if addr == MAP_FAILED {
        if created {
            unsafe { sys_mman::shm_unlink(shm_name.as_ptr()) };
        }
        return Err(err);
    }

    let sem = addr.cast::<sem_t>();
    if created {
        unsafe { sem.cast::<RlctSempahore>().write(RlctSempahore::new(value)) };
    }
    Ok(sem)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_close.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_close(sem: *mut sem_t) -> c_int {
    if sem.is_null() {
        platform::ERRNO.set(errno::EINVAL);
        return -1;
    }
    unsafe { sys_mman::munmap(sem.cast::<c_void>(), NAMED_SEM_SIZE) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_destroy.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_destroy(sem: *mut sem_t) -> c_int {
    unsafe { core::ptr::drop_in_place(sem.cast::<RlctSempahore>()) };
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_getvalue.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_getvalue(sem: *mut sem_t, sval: *mut c_int) -> c_int {
    unsafe { sval.write(get(sem).value() as c_int) };

    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_init.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_init(sem: *mut sem_t, _pshared: c_int, value: c_uint) -> c_int {
    unsafe { sem.cast::<RlctSempahore>().write(RlctSempahore::new(value)) };

    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_open.html>.
///
/// With `O_CREAT`, two more arguments follow: `mode_t mode, unsigned value`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_open(name: *const c_char, oflag: c_int, mut __valist: ...) -> *mut sem_t {
    let (mode, value) = if oflag & O_CREAT == O_CREAT {
        unsafe { (__valist.next_arg::<mode_t>(), __valist.next_arg::<c_uint>()) }
    } else {
        (0, 0)
    };
    match unsafe { open_named(name, oflag, mode, value) } {
        Ok(sem) => sem,
        Err(err) => {
            platform::ERRNO.set(err);
            SEM_FAILED
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_post.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_post(sem: *mut sem_t) -> c_int {
    unsafe { get(sem) }.post(1);

    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_trywait.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_trywait(sem: *mut sem_t) -> c_int {
    if unsafe { get(sem) }.try_wait() {
        0
    } else {
        platform::ERRNO.set(errno::EAGAIN);
        -1
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_unlink.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_unlink(name: *const c_char) -> c_int {
    match named_sem_shm_name(name) {
        Ok(shm_name) => unsafe { sys_mman::shm_unlink(shm_name.as_ptr()) },
        Err(err) => {
            platform::ERRNO.set(err);
            -1
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_trywait.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_wait(sem: *mut sem_t) -> c_int {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();
    unsafe { get(sem) }
        .wait(None, time::CLOCK_MONOTONIC)
        .map(|()| 0)
        .or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_clockwait.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_clockwait(
    sem: *mut sem_t,
    clock_id: clockid_t,
    abstime: *const timespec,
) -> c_int {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();
    unsafe { get(sem) }
        .wait(Some(&unsafe { (*abstime).clone() }), clock_id)
        .map(|()| 0)
        .or_minus_one_errno()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sem_timedwait.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_timedwait(sem: *mut sem_t, abstime: *const timespec) -> c_int {
    // A cancellation point.
    let _cancel = crate::pthread::CancelPoint::enter();
    unsafe { get(sem) }
        .wait(Some(&unsafe { (*abstime).clone() }), time::CLOCK_REALTIME)
        .map(|()| 0)
        .or_minus_one_errno()
}

unsafe fn get<'any>(sem: *mut sem_t) -> &'any RlctSempahore {
    unsafe { &*sem.cast() }
}
