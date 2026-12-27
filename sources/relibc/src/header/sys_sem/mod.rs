//! `sys/sem.h` implementation: System V semaphores, kept by ipcd's sysvsem
//! scheme (sets, keys and identifiers are system-wide).
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_sem.h.html>.

use alloc::{format, string::String, vec::Vec};
use spin::Mutex;

use crate::{
    header::{
        errno::{ECANCELED, EINTR, EINVAL, ENOMEM},
        fcntl::{O_CLOEXEC, O_CLOFORK, O_RDONLY, O_WRONLY, open},
        sys_ipc::{IPC_RMID, IPC_SET, IPC_STAT, ipc_perm},
        unistd::{close, getpid, read, unlink, write},
    },
    platform::{
        ERRNO,
        types::{c_char, c_int, c_short, c_ulonglong, c_ushort, key_t, pid_t, size_t, time_t},
    },
};

/// semop: undo the operation when the process exits.
pub const SEM_UNDO: c_short = 0x1000;

/// semctl: the number of processes waiting for an increase.
pub const GETNCNT: c_int = 14;
/// semctl: the process of the last operation.
pub const GETPID: c_int = 11;
/// semctl: the value.
pub const GETVAL: c_int = 12;
/// semctl: all the values.
pub const GETALL: c_int = 13;
/// semctl: the number of processes waiting for zero.
pub const GETZCNT: c_int = 15;
/// semctl: set the value.
pub const SETVAL: c_int = 16;
/// semctl: set all the values.
pub const SETALL: c_int = 17;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_sem.h.html>.
#[repr(C)]
pub struct semid_ds {
    pub sem_perm: ipc_perm,
    pub sem_nsems: c_ushort,
    pub sem_otime: time_t,
    pub sem_ctime: time_t,
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_sem.h.html>.
#[repr(C)]
pub struct sembuf {
    pub sem_num: c_ushort,
    pub sem_op: c_short,
    pub sem_flg: c_short,
}

/// This process's handle on the scheme's `undo`, while it has SEM_UNDO
/// adjustments: (process, descriptor). A forked child opens its own.
static UNDO_TOKEN: Mutex<Option<(pid_t, c_int)>> = Mutex::new(None);

fn scheme_path(rest: String) -> String {
    format!("/scheme/sysvsem/{rest}\0")
}

unsafe fn open_path(path: &str, flags: c_int) -> c_int {
    unsafe { open(path.as_ptr().cast::<c_char>(), flags | O_CLOEXEC, 0) }
}

/// Reads all of `path` into `out`; Err(()) with errno set.
fn read_path(path: &str, out: &mut [u8]) -> Result<usize, ()> {
    let fd = unsafe { open_path(path, O_RDONLY) };
    if fd < 0 {
        return Err(());
    }
    let n = unsafe { read(fd, out.as_mut_ptr().cast(), out.len()) };
    close(fd);
    if n < 0 { Err(()) } else { Ok(n as usize) }
}

fn write_path(path: &str, data: &[u8]) -> c_int {
    let fd = unsafe { open_path(path, O_WRONLY) };
    if fd < 0 {
        return -1;
    }
    let n = unsafe { write(fd, data.as_ptr().cast(), data.len()) };
    close(fd);
    if n < 0 {
        if ERRNO.get() == ECANCELED {
            ERRNO.set(EINTR);
        }
        return -1;
    }
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/semget.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn semget(key: key_t, nsems: c_int, semflg: c_int) -> c_int {
    if nsems < 0 {
        ERRNO.set(EINVAL);
        return -1;
    }
    let mut id = [0_u8; 4];
    match read_path(
        &scheme_path(format!("get/{key}/{nsems}/{}", semflg as u32)),
        &mut id,
    ) {
        Ok(4) => c_int::from_ne_bytes(id),
        Ok(_) => {
            ERRNO.set(EINVAL);
            -1
        }
        Err(()) => -1,
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/semop.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn semop(semid: c_int, sops: *mut sembuf, nsops: size_t) -> c_int {
    if semid < 0 || nsops == 0 || sops.is_null() {
        ERRNO.set(EINVAL);
        return -1;
    }
    let sops = unsafe { core::slice::from_raw_parts(sops, nsops) };
    if sops.iter().any(|op| op.sem_flg & SEM_UNDO != 0) {
        let mut token = UNDO_TOKEN.lock();
        let pid = getpid();
        if !matches!(*token, Some((p, _)) if p == pid) {
            let fd = unsafe { open_path(&scheme_path("undo".into()), O_RDONLY | O_CLOFORK) };
            if fd < 0 {
                return -1;
            }
            *token = Some((pid, fd));
        }
    }
    let mut data = Vec::with_capacity(nsops * 6);
    for op in sops {
        data.extend(op.sem_num.to_ne_bytes());
        data.extend(op.sem_op.to_ne_bytes());
        data.extend(op.sem_flg.to_ne_bytes());
    }
    write_path(&scheme_path(format!("{semid}/op")), &data)
}

/// The state of each semaphore: value, pid, ncnt, zcnt.
fn semaphores(semid: c_int) -> Result<Vec<[i32; 4]>, ()> {
    let mut words = [0_u64; 9];
    let n = read_path(&scheme_path(format!("ctl/{semid}")), unsafe {
        core::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), size_of_val(&words))
    })?;
    if n != size_of_val(&words) {
        ERRNO.set(ENOMEM);
        return Err(());
    }
    let nsems = words[6] as usize;
    let mut bytes = alloc::vec![0_u8; nsems * 16];
    let n = read_path(&scheme_path(format!("{semid}")), &mut bytes)?;
    Ok(bytes[..n]
        .chunks_exact(16)
        .map(|c| {
            let v = |i: usize| i32::from_ne_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
            [v(0), v(1), v(2), v(3)]
        })
        .collect())
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/semctl.html>.
///
/// The fourth argument, when `cmd` uses one, is a `union semun` of an int
/// (SETVAL), a `struct semid_ds *` (IPC_STAT, IPC_SET) or an `unsigned
/// short *` (GETALL, SETALL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn semctl(semid: c_int, semnum: c_int, cmd: c_int, mut __valist: ...) -> c_int {
    if semid < 0 {
        ERRNO.set(EINVAL);
        return -1;
    }
    let arg = match cmd {
        IPC_STAT | IPC_SET | SETVAL | GETALL | SETALL => unsafe {
            __valist.next_arg::<c_ulonglong>()
        },
        _ => 0,
    };
    match cmd {
        IPC_RMID => unsafe { unlink(scheme_path(format!("{semid}")).as_ptr().cast()) },
        IPC_STAT => {
            let buf = arg as usize as *mut semid_ds;
            let mut words = [0_u64; 9];
            let n = read_path(&scheme_path(format!("ctl/{semid}")), unsafe {
                core::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), size_of_val(&words))
            });
            match n {
                Err(()) => return -1,
                Ok(n) if n != size_of_val(&words) => {
                    ERRNO.set(ENOMEM);
                    return -1;
                }
                Ok(_) => {}
            }
            if buf.is_null() {
                ERRNO.set(EINVAL);
                return -1;
            }
            let [key, uid, gid, cuid, cgid, mode, nsems, otime, ctime] = words;
            unsafe {
                buf.write(semid_ds {
                    sem_perm: ipc_perm {
                        __key: key as u32 as key_t,
                        uid: uid as _,
                        gid: gid as _,
                        cuid: cuid as _,
                        cgid: cgid as _,
                        mode: mode as _,
                        __seq: 0,
                    },
                    sem_nsems: nsems as c_ushort,
                    sem_otime: otime as time_t,
                    sem_ctime: ctime as time_t,
                });
            }
            0
        }
        IPC_SET => {
            let buf = arg as usize as *const semid_ds;
            if buf.is_null() {
                ERRNO.set(EINVAL);
                return -1;
            }
            let perm = unsafe { &(*buf).sem_perm };
            let words = [u64::from(perm.uid), u64::from(perm.gid), (perm.mode & 0o777) as u64];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
            write_path(&scheme_path(format!("ctl/{semid}")), &bytes)
        }
        GETVAL | GETPID | GETNCNT | GETZCNT => {
            let Ok(sems) = semaphores(semid) else {
                return -1;
            };
            let Some(sem) = usize::try_from(semnum).ok().and_then(|n| sems.get(n)) else {
                ERRNO.set(EINVAL);
                return -1;
            };
            match cmd {
                GETVAL => sem[0],
                GETPID => sem[1],
                GETNCNT => sem[2],
                _ => sem[3],
            }
        }
        GETALL => {
            let Ok(sems) = semaphores(semid) else {
                return -1;
            };
            let array = arg as usize as *mut c_ushort;
            for (i, sem) in sems.iter().enumerate() {
                unsafe { array.add(i).write(sem[0] as c_ushort) };
            }
            0
        }
        SETVAL => {
            let Ok(num) = u32::try_from(semnum) else {
                ERRNO.set(EINVAL);
                return -1;
            };
            let mut data = Vec::with_capacity(8);
            data.extend(num.to_ne_bytes());
            data.extend((arg as u32 as i32).to_ne_bytes());
            write_path(&scheme_path(format!("{semid}")), &data)
        }
        SETALL => {
            let Ok(sems) = semaphores(semid) else {
                return -1;
            };
            let array = arg as usize as *const c_ushort;
            let mut data = Vec::with_capacity(sems.len() * 8);
            for i in 0..sems.len() {
                data.extend((i as u32).to_ne_bytes());
                data.extend(i32::from(unsafe { array.add(i).read() }).to_ne_bytes());
            }
            write_path(&scheme_path(format!("{semid}")), &data)
        }
        _ => {
            ERRNO.set(EINVAL);
            -1
        }
    }
}
