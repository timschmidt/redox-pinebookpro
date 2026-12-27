//! System V shared memory, kept by ipcd's sysvshm scheme (segments, keys
//! and identifiers are system-wide and outlive their processes).

use alloc::{collections::BTreeMap, format, string::String};
use spin::Mutex;

use crate::{
    header::{
        errno::{EINVAL, ENOMEM},
        fcntl::{O_CLOEXEC, O_RDONLY, O_RDWR, O_WRONLY, open},
        sys_ipc::{IPC_RMID, IPC_SET, IPC_STAT, ipc_perm},
        sys_mman::{MAP_FAILED, MAP_FIXED, MAP_SHARED, PROT_READ, PROT_WRITE, mmap, munmap},
        sys_stat::{fstat, stat},
        unistd::{close, read, unlink, write},
    },
    platform::{
        ERRNO,
        types::{c_char, c_int, c_void, key_t, pid_t, size_t, time_t},
    },
};

pub type shmatt_t = core::ffi::c_ushort;

/// Attach read-only (else read-write).
pub const SHM_RDONLY: c_int = 0o10000;
/// Round attach address to SHMLBA.
pub const SHM_RND: c_int = 0o20000;
/// Segment low boundary address multiple.
pub const SHMLBA: size_t = 4096;

/// Return value of `shmat()` indicating shared memory has not been attached.
pub const SHM_FAILED: *mut c_void = -1isize as *mut c_void;

#[repr(C)]
pub struct shmid_ds {
    pub shm_perm: ipc_perm,
    pub shm_segsz: size_t,
    pub shm_lpid: pid_t,
    pub shm_cpid: pid_t,
    pub shm_nattch: shmatt_t,
    pub shm_atime: time_t,
    pub shm_dtime: time_t,
    pub shm_ctime: time_t,
}

/// The attachments of this process: address -> (handle, size). The handle
/// stays open while attached, so ipcd counts the attachments.
static ATTACHED: Mutex<BTreeMap<usize, (c_int, usize)>> = Mutex::new(BTreeMap::new());

fn scheme_path(rest: String) -> String {
    format!("/scheme/sysvshm/{rest}\0")
}

unsafe fn open_path(path: &str, flags: c_int) -> c_int {
    unsafe { open(path.as_ptr().cast::<c_char>(), flags | O_CLOEXEC, 0) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/shmget.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shmget(key: key_t, size: size_t, shmflg: c_int) -> c_int {
    let path = scheme_path(format!("get/{key}/{size}/{}", shmflg as u32));
    let fd = unsafe { open_path(&path, O_RDONLY) };
    if fd < 0 {
        return -1;
    }
    let mut id = [0_u8; 4];
    let n = unsafe { read(fd, id.as_mut_ptr().cast(), id.len()) };
    close(fd);
    if n != 4 {
        if n >= 0 {
            ERRNO.set(EINVAL);
        }
        return -1;
    }
    c_int::from_ne_bytes(id)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/shmat.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shmat(shmid: c_int, shmaddr: *const c_void, shmflg: c_int) -> *mut c_void {
    let mut addr = shmaddr as usize;
    if addr != 0 {
        if shmflg & SHM_RND != 0 {
            addr -= addr % SHMLBA;
        } else if addr % SHMLBA != 0 {
            ERRNO.set(EINVAL);
            return SHM_FAILED;
        }
    }
    let (access, prot) = if shmflg & SHM_RDONLY != 0 {
        (O_RDONLY, PROT_READ)
    } else {
        (O_RDWR, PROT_READ | PROT_WRITE)
    };
    if shmid < 0 {
        ERRNO.set(EINVAL);
        return SHM_FAILED;
    }
    let fd = unsafe { open_path(&scheme_path(format!("{shmid}")), access) };
    if fd < 0 {
        return SHM_FAILED;
    }
    let mut st = stat::default();
    if unsafe { fstat(fd, &raw mut st) } < 0 {
        close(fd);
        return SHM_FAILED;
    }
    let size = st.st_size as usize;
    let flags = if addr != 0 { MAP_SHARED | MAP_FIXED } else { MAP_SHARED };
    let ptr = unsafe { mmap(addr as *mut c_void, size, prot, flags, fd, 0) };
    if ptr == MAP_FAILED {
        close(fd);
        return SHM_FAILED;
    }
    ATTACHED.lock().insert(ptr as usize, (fd, size));
    ptr
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/shmdt.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shmdt(shmaddr: *const c_void) -> c_int {
    let Some((fd, size)) = ATTACHED.lock().remove(&(shmaddr as usize)) else {
        ERRNO.set(EINVAL);
        return -1;
    };
    unsafe { munmap(shmaddr.cast_mut(), size) };
    close(fd);
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/shmctl.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shmctl(shmid: c_int, cmd: c_int, buf: *mut shmid_ds) -> c_int {
    if shmid < 0 {
        ERRNO.set(EINVAL);
        return -1;
    }
    match cmd {
        IPC_RMID => unsafe { unlink(scheme_path(format!("{shmid}")).as_ptr().cast()) },
        IPC_STAT | IPC_SET if buf.is_null() => {
            ERRNO.set(EINVAL);
            -1
        }
        IPC_STAT => {
            let fd = unsafe { open_path(&scheme_path(format!("ctl/{shmid}")), O_RDONLY) };
            if fd < 0 {
                return -1;
            }
            let mut words = [0_u64; 13];
            let n = unsafe { read(fd, words.as_mut_ptr().cast(), size_of_val(&words)) };
            close(fd);
            if n != size_of_val(&words) as isize {
                if n >= 0 {
                    ERRNO.set(ENOMEM);
                }
                return -1;
            }
            let [key, uid, gid, cuid, cgid, mode, segsz, cpid, lpid, nattch, atime, dtime, ctime] =
                words;
            unsafe {
                buf.write(shmid_ds {
                    shm_perm: ipc_perm {
                        __key: key as u32 as key_t,
                        uid: uid as _,
                        gid: gid as _,
                        cuid: cuid as _,
                        cgid: cgid as _,
                        mode: mode as _,
                        __seq: 0,
                    },
                    shm_segsz: segsz as size_t,
                    shm_lpid: lpid as pid_t,
                    shm_cpid: cpid as pid_t,
                    shm_nattch: nattch as shmatt_t,
                    shm_atime: atime as time_t,
                    shm_dtime: dtime as time_t,
                    shm_ctime: ctime as time_t,
                });
            }
            0
        }
        IPC_SET => {
            let perm = unsafe { &(*buf).shm_perm };
            let words = [u64::from(perm.uid), u64::from(perm.gid), (perm.mode & 0o777) as u64];
            let fd = unsafe { open_path(&scheme_path(format!("ctl/{shmid}")), O_WRONLY) };
            if fd < 0 {
                return -1;
            }
            let n = unsafe { write(fd, words.as_ptr().cast(), size_of_val(&words)) };
            close(fd);
            if n < 0 { -1 } else { 0 }
        }
        _ => {
            ERRNO.set(EINVAL);
            -1
        }
    }
}
