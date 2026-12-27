//! `sys/msg.h` implementation: System V message queues, kept by ipcd's
//! sysvmsg scheme (queues, keys and identifiers are system-wide).
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_msg.h.html>.

use alloc::{format, string::String, vec};

use crate::{
    header::{
        errno::{ECANCELED, EINTR, EINVAL, ENOMEM},
        fcntl::{O_CLOEXEC, O_RDONLY, O_WRONLY, open},
        sys_ipc::{IPC_RMID, IPC_SET, IPC_STAT, ipc_perm},
        unistd::{close, read, unlink, write},
    },
    platform::{
        ERRNO,
        types::{c_char, c_int, c_long, c_ulong, c_void, key_t, pid_t, size_t, ssize_t, time_t},
    },
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_msg.h.html>.
pub type msgqnum_t = c_ulong;
/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_msg.h.html>.
pub type msglen_t = c_ulong;

/// msgrcv: a longer message is truncated rather than an error.
pub const MSG_NOERROR: c_int = 0o10000;
/// msgrcv (as Linux): the first message whose type is not msgtyp.
pub const MSG_EXCEPT: c_int = 0o20000;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_msg.h.html>.
#[repr(C)]
pub struct msqid_ds {
    pub msg_perm: ipc_perm,
    pub msg_stime: time_t,
    pub msg_rtime: time_t,
    pub msg_ctime: time_t,
    pub __msg_cbytes: c_ulong,
    pub msg_qnum: msgqnum_t,
    pub msg_qbytes: msglen_t,
    pub msg_lspid: pid_t,
    pub msg_lrpid: pid_t,
}

fn scheme_path(rest: String) -> String {
    format!("/scheme/sysvmsg/{rest}\0")
}

unsafe fn open_path(path: &str, flags: c_int) -> c_int {
    unsafe { open(path.as_ptr().cast::<c_char>(), flags | O_CLOEXEC, 0) }
}

/// A wait cut short by a signal is EINTR.
fn interrupted() {
    if ERRNO.get() == ECANCELED {
        ERRNO.set(EINTR);
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/msgget.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msgget(key: key_t, msgflg: c_int) -> c_int {
    let fd = unsafe { open_path(&scheme_path(format!("get/{key}/{}", msgflg as u32)), O_RDONLY) };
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

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/msgsnd.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msgsnd(
    msqid: c_int,
    msgp: *const c_void,
    msgsz: size_t,
    msgflg: c_int,
) -> c_int {
    if msqid < 0 || msgsz > isize::MAX as usize {
        ERRNO.set(EINVAL);
        return -1;
    }
    // The type (a long) and the text, as the scheme takes them.
    let mut message = vec![0_u8; 8 + msgsz];
    let mtype = unsafe { msgp.cast::<c_long>().read_unaligned() } as i64;
    message[..8].copy_from_slice(&mtype.to_ne_bytes());
    unsafe {
        core::ptr::copy_nonoverlapping(
            msgp.cast::<u8>().add(size_of::<c_long>()),
            message[8..].as_mut_ptr(),
            msgsz,
        );
    }
    let path = scheme_path(format!("{msqid}/snd/{}", msgflg as u32));
    let fd = unsafe { open_path(&path, O_WRONLY) };
    if fd < 0 {
        return -1;
    }
    let n = unsafe { write(fd, message.as_ptr().cast(), message.len()) };
    close(fd);
    if n < 0 {
        interrupted();
        return -1;
    }
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/msgrcv.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msgrcv(
    msqid: c_int,
    msgp: *mut c_void,
    msgsz: size_t,
    msgtyp: c_long,
    msgflg: c_int,
) -> ssize_t {
    if msqid < 0 || msgsz > isize::MAX as usize - 8 {
        ERRNO.set(EINVAL);
        return -1;
    }
    let path = scheme_path(format!("{msqid}/rcv/{msgtyp}/{}", msgflg as u32));
    let fd = unsafe { open_path(&path, O_RDONLY) };
    if fd < 0 {
        return -1;
    }
    let mut message = vec![0_u8; 8 + msgsz];
    let n = unsafe { read(fd, message.as_mut_ptr().cast(), message.len()) };
    close(fd);
    if n < 8 {
        if n >= 0 {
            ERRNO.set(EINVAL);
        } else {
            interrupted();
        }
        return -1;
    }
    let text = n as usize - 8;
    let mtype = i64::from_ne_bytes(message[..8].try_into().unwrap());
    unsafe {
        msgp.cast::<c_long>().write_unaligned(mtype as c_long);
        core::ptr::copy_nonoverlapping(
            message[8..].as_ptr(),
            msgp.cast::<u8>().add(size_of::<c_long>()),
            text,
        );
    }
    text as ssize_t
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/msgctl.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msgctl(msqid: c_int, cmd: c_int, buf: *mut msqid_ds) -> c_int {
    if msqid < 0 {
        ERRNO.set(EINVAL);
        return -1;
    }
    match cmd {
        IPC_RMID => unsafe { unlink(scheme_path(format!("{msqid}")).as_ptr().cast()) },
        IPC_STAT | IPC_SET if buf.is_null() => {
            ERRNO.set(EINVAL);
            -1
        }
        IPC_STAT => {
            let fd = unsafe { open_path(&scheme_path(format!("ctl/{msqid}")), O_RDONLY) };
            if fd < 0 {
                return -1;
            }
            let mut words = [0_u64; 14];
            let n = unsafe { read(fd, words.as_mut_ptr().cast(), size_of_val(&words)) };
            close(fd);
            if n != size_of_val(&words) as isize {
                if n >= 0 {
                    ERRNO.set(ENOMEM);
                }
                return -1;
            }
            let [
                key,
                uid,
                gid,
                cuid,
                cgid,
                mode,
                qbytes,
                qnum,
                lspid,
                lrpid,
                stime,
                rtime,
                ctime,
                cbytes,
            ] = words;
            unsafe {
                buf.write(msqid_ds {
                    msg_perm: ipc_perm {
                        __key: key as u32 as key_t,
                        uid: uid as _,
                        gid: gid as _,
                        cuid: cuid as _,
                        cgid: cgid as _,
                        mode: mode as _,
                        __seq: 0,
                    },
                    msg_stime: stime as time_t,
                    msg_rtime: rtime as time_t,
                    msg_ctime: ctime as time_t,
                    __msg_cbytes: cbytes as c_ulong,
                    msg_qnum: qnum as msgqnum_t,
                    msg_qbytes: qbytes as msglen_t,
                    msg_lspid: lspid as pid_t,
                    msg_lrpid: lrpid as pid_t,
                });
            }
            0
        }
        IPC_SET => {
            let ds = unsafe { &*buf };
            let words = [
                u64::from(ds.msg_perm.uid),
                u64::from(ds.msg_perm.gid),
                (ds.msg_perm.mode & 0o777) as u64,
                ds.msg_qbytes as u64,
            ];
            let fd = unsafe { open_path(&scheme_path(format!("ctl/{msqid}")), O_WRONLY) };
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
