use core::{
    cell::Cell,
    convert::TryFrom,
    mem::{self, size_of},
    num::NonZeroU64,
    ptr, slice,
};
use object::bytes_of_slice_mut;
use redox_path::{RedoxReference, RedoxStr};
use redox_protocols::protocol::{Rlimit, WaitFlags, wifstopped};
use redox_rt::{
    RtTcb,
    signal::{TmpDisableSignalsGuard, tmp_disable_signals},
    sys::{Resugid, WaitpidTarget},
};
use syscall::{
    self, ENODEV, ESRCH, EXDEV, Error, MODE_PERM, StdFsCallKind, StdFsCallMeta,
    data::{Map, TimeSpec as redox_timespec},
    dirent::DirentHeader,
};

use self::{
    exec::Executable,
    path::{openat2, openat2_path},
};
use super::{Pal, PalSignal, Read, types::*};
use crate::{
    c_str::CStr,
    error::{Errno, Result},
    fs::File,
    header::{
        bits_sigset_t::sigset_t,
        errno::{
            EACCES, EAGAIN, EBADF, EBADFD, EFAULT, EFBIG, EINTR, EINVAL, EIO, EISDIR, EMFILE, ENAMETOOLONG,
            ENOENT, ENOEXEC, ENOMEM, ENOSYS, ENXIO, EOPNOTSUPP, EOVERFLOW, EPERM, EPIPE, EWOULDBLOCK,
        },
        fcntl::{
            self, AT_EACCESS, AT_EMPTY_PATH, AT_FDCWD, AT_REMOVEDIR, AT_SYMLINK_FOLLOW, F_GETLK,
            F_OFD_GETLK, F_OFD_SETLK, F_OFD_SETLKW, F_RDLCK, F_SETLK, F_SETLKW, F_UNLCK, F_WRLCK,
            flock,
        },
        limits::{self},
        poll::pollfd,
        signal::{
            SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD, SIGPIPE, SIGRTMAX, SIGRTMIN, SIGSYS, sigevent,
        },
        stdio::RENAME_NOREPLACE,
        sys_file,
        sys_mman::{MAP_ANONYMOUS, PROT_READ, PROT_WRITE},
        sys_random,
        sys_resource::{
            PRIO_PROCESS, RLIMIT_NLIMITS, RUSAGE_CHILDREN, RUSAGE_SELF, RUSAGE_THREAD, rlimit,
            rusage, setpriority,
        },
        sys_select::timeval,
        sys_stat::{self, S_ISGID, S_ISUID, S_ISVTX, stat},
        sys_statvfs::statvfs,
        sys_time::timezone,
        sys_uio::{gather, iovec, scatter},
        sys_utsname::{UTSLENGTH, utsname},
        time::{
            CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME, CLOCK_THREAD_CPUTIME_ID,
            TIMER_ABSTIME, itimerspec, timespec,
        },
        unistd::{F_OK, R_OK, SEEK_CUR, SEEK_END, SEEK_SET, W_OK, X_OK},
    },
    io::{self, BufReader, prelude::*},
    iter::NulTerminated,
    ld_so::tcb::OsSpecific,
    out::Out,
    platform::{
        ERRNO,
        sys::{
            path::{CwdPath, to_cwd_path},
            timer::{RlctTimer, TIMERS, timer_routine},
        },
    },
    pthread,
    sync::rwlock::RwLock,
};

pub use redox_rt::proc::FdGuard;

mod epoll;
mod event;
pub(crate) mod exec;
mod extra;
mod libcscheme;
mod libredox;
pub(crate) mod path;
mod poll;
mod ptrace;
pub mod ring;
pub(crate) mod signal;
mod socket;
pub(crate) mod timer;

static mut BRK_CUR: *mut c_void = ptr::null_mut();
static mut BRK_END: *mut c_void = ptr::null_mut();

const PAGE_SIZE: usize = 4096;
fn round_up_to_page_size(val: usize) -> Option<usize> {
    val.checked_add(PAGE_SIZE)
        .map(|val| (val - 1) / PAGE_SIZE * PAGE_SIZE)
}

/// CPU-time clock ids of threads, as Linux makes them: negative, the low
/// three bits 6 (or 7 for a descriptor in the lower table), the rest the
/// complement of the thread descriptor's index.
pub(crate) fn thread_cpu_clock_id(thread_fd: usize) -> Option<clockid_t> {
    let upper = thread_fd & syscall::UPPER_FDTBL_TAG != 0;
    let index = c_int::try_from(thread_fd & !syscall::UPPER_FDTBL_TAG).ok()?;
    if index > (c_int::MAX >> 3) {
        return None;
    }
    Some(!(index << 3) & !7 | if upper { 6 } else { 7 })
}

fn thread_cpu_clock_fd(clk_id: clockid_t) -> Option<usize> {
    if clk_id >= 0 || clk_id & 6 != 6 {
        return None;
    }
    let index = usize::try_from(!(clk_id >> 3)).ok()?;
    Some(if clk_id & 7 == 6 { index | syscall::UPPER_FDTBL_TAG } else { index })
}

fn cvt_uid(id: uid_t) -> Result<Option<u32>> {
    // (uid_t)-1 leaves the id unchanged.
    if id == uid_t::MAX {
        return Ok(None);
    }
    Ok(Some(id))
}

static CLONE_LOCK: RwLock<()> = RwLock::new(());

/// The C library's own locks that fork() takes after the pthread_atfork()
/// prepare handlers (which may call close() or chdir()) and holds while the
/// address space is copied, so that the child does not get them held by a
/// thread it does not have. Their order: code holding the time zone locks
/// opens files (working directory lock); code holding the working
/// directory lock never touches the epoll table or the thread table; all
/// come before the fd table and heap locks taken around the copy, which
/// their holders take. Signals are held off meanwhile, as everywhere these
/// locks are held (a handler's close() or chdir() would wait for this
/// thread).
pub(crate) struct ForkLocks {
    _siglock: TmpDisableSignalsGuard,
}

impl ForkLocks {
    pub(crate) fn lock() -> Self {
        let siglock = tmp_disable_signals();
        crate::header::time::lock_timezone_for_fork();
        path::lock_cwd_for_fork();
        epoll::lock_level_for_fork();
        crate::pthread::lock_threads_for_fork();
        Self { _siglock: siglock }
    }

    /// `child`: in the forked child (or `false` in the parent, also when
    /// fork() failed).
    pub(crate) fn unlock(self, child: bool) {
        crate::pthread::unlock_threads_after_fork();
        epoll::unlock_level_after_fork();
        path::unlock_cwd_after_fork(child);
        crate::header::time::unlock_timezone_after_fork();
    }
}

// TODO: close on thread exit?
#[thread_local]
static CACHED_RANDOM_FD: Cell<Option<[usize; 2]>> = Cell::new(None);

/// Redox syscall implementation of [`Pal`].
pub struct Sys;

/// write(2) without the SIGPIPE that `Sys::write` raises on `EPIPE`, for
/// callers that decide on the signal themselves (`MSG_NOSIGNAL`).
pub(crate) fn write_no_sigpipe(fd: c_int, buf: &[u8]) -> Result<usize> {
    let fd = usize::try_from(fd).map_err(|_| Errno(EBADFD))?;
    Ok(redox_rt::sys::posix_write(fd, buf)?)
}

impl Pal for Sys {
    fn faccessat(fd: c_int, path: CStr, mode: c_int, flags: c_int) -> Result<()> {
        let fd = FdGuard::new(Sys::openat(fd, path, fcntl::O_PATH | fcntl::O_CLOEXEC, 0)? as usize);

        if (flags & !(AT_EACCESS)) != 0 {
            return Err(Errno(EINVAL));
        }

        if mode == F_OK {
            return Ok(());
        }

        let mut stat = syscall::Stat::default();

        fd.fstat(&mut stat)?;

        let Resugid {
            ruid,
            rgid,
            euid,
            egid,
            ..
        } = redox_rt::sys::posix_getresugid();
        let (uid, gid) = if (flags & AT_EACCESS) == AT_EACCESS {
            (euid, egid)
        } else {
            (ruid, rgid)
        };

        let perms = if uid == 0 {
            // Root may read and write anything, and execute what has any
            // execute bit (or is a directory), as on other systems.
            let any_x = stat.st_mode & 0o111 != 0 || stat.st_mode & 0o170000 == 0o040000;
            0o6 | if any_x { 0o1 } else { 0 }
        } else {
            (if stat.st_uid == uid {
                stat.st_mode >> (3 * 2)
            } else if stat.st_gid == gid {
                stat.st_mode >> 3
            } else {
                stat.st_mode
            }) & 0o7
        };
        if (mode & R_OK == R_OK && perms & 0o4 != 0o4)
            || (mode & W_OK == W_OK && perms & 0o2 != 0o2)
            || (mode & X_OK == X_OK && perms & 0o1 != 0o1)
        {
            return Err(Errno(EACCES));
        }

        Ok(())
    }

    unsafe fn brk(addr: *mut c_void) -> Result<*mut c_void> {
        // On first invocation, allocate a buffer for brk
        if unsafe { BRK_CUR }.is_null() {
            // 4 megabytes of RAM ought to be enough for anybody
            const BRK_MAX_SIZE: usize = 4 * 1024 * 1024;

            let allocated = unsafe {
                Self::mmap(
                    ptr::null_mut(),
                    BRK_MAX_SIZE,
                    PROT_READ | PROT_WRITE,
                    MAP_ANONYMOUS,
                    0,
                    0,
                )
            }?;

            unsafe {
                BRK_CUR = allocated;
                BRK_END = allocated.cast::<u8>().add(BRK_MAX_SIZE).cast::<c_void>()
            };
        }

        if addr.is_null() {
            // Lookup what previous brk() invocations have set the address to
            Ok(unsafe { BRK_CUR })
        } else if unsafe { BRK_CUR } <= addr && addr < unsafe { BRK_END } {
            // It's inside buffer, return
            unsafe { BRK_CUR = addr };
            Ok(addr)
        } else {
            // It was outside of valid range
            Err(Errno(ENOMEM))
        }
    }

    fn chdir(path: CStr) -> Result<()> {
        path::with_c_path(path.to_cstr(), |path| Ok(path::chdir(path)?))
    }

    fn chmod(path: CStr, mode: mode_t) -> Result<()> {
        let file = File::open(path, fcntl::O_PATH | fcntl::O_CLOEXEC)?;
        Self::fchmod(*file, mode)
    }

    fn chown(path: CStr, owner: uid_t, group: gid_t) -> Result<()> {
        let file = File::open(path, fcntl::O_PATH | fcntl::O_CLOEXEC)?;
        Self::fchown(*file, owner, group)
    }

    fn clock_getres(clk_id: clockid_t, res: Option<Out<timespec>>) -> Result<()> {
        let path = match clk_id {
            CLOCK_REALTIME => "/scheme/time/1/getres",
            // The kernel counts CPU time with the monotonic clock. EINVAL
            // made CPython's time.get_clock_info('process_time') and
            // ('thread_time') fail.
            CLOCK_MONOTONIC | CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => {
                "/scheme/time/4/getres"
            }
            id if thread_cpu_clock_fd(id).is_some() => "/scheme/time/4/getres",
            _ => return Err(Errno(EINVAL)),
        };
        let timerfd = FdGuard::open_into_upper(path, syscall::O_RDONLY)?;
        let mut redox_res = syscall::TimeSpec::default();
        let buffer_len = mem::size_of::<syscall::TimeSpec>();
        let buffer =
            unsafe { slice::from_raw_parts_mut((&raw mut redox_res).cast::<u8>(), buffer_len) };

        let bytes_read = redox_rt::sys::posix_read(timerfd.as_raw_fd(), buffer)?;

        if bytes_read < buffer_len {
            return Err(Errno(EIO));
        }

        if let Some(mut res) = res {
            res.write((&redox_res).into());
        }

        Ok(())
    }

    fn clock_gettime(clk_id: clockid_t, mut tp: Out<timespec>) -> Result<()> {
        if let Some(thread_fd) = thread_cpu_clock_fd(clk_id) {
            // Another thread's CPU-time clock (pthread_getcpuclockid): the
            // kernel's CLOCK_THREAD_CPUTIME_ID is the caller's only.
            let cputime = FdGuard::new(
                redox_rt::sys::dup(thread_fd, b"cputime").map_err(|_| Errno(EINVAL))?,
            );
            let mut redox_ts = syscall::TimeSpec::default();
            let len = mem::size_of::<syscall::TimeSpec>();
            let buffer =
                unsafe { slice::from_raw_parts_mut((&raw mut redox_ts).cast::<u8>(), len) };
            if redox_rt::sys::posix_read(cputime.as_raw_fd(), buffer)? < len {
                return Err(Errno(EIO));
            }
            tp.write((&redox_ts).into());
            return Ok(());
        }
        libredox::clock_gettime(clk_id as usize, tp)?;
        Ok(())
    }

    unsafe fn clock_settime(clk_id: clockid_t, tp: *const timespec) -> Result<()> {
        // Only the realtime clock can be set. The kernel computes it as
        // START + monotonic time, and root sets START (nanoseconds since the
        // epoch at monotonic time zero) through /scheme/sys/update_time_offset.
        if clk_id != CLOCK_REALTIME {
            return Err(Errno(EINVAL));
        }
        let tp = unsafe { tp.as_ref() }.ok_or(Errno(EFAULT))?;
        let (Ok(sec), Ok(nsec)) = (u128::try_from(tp.tv_sec), u128::try_from(tp.tv_nsec)) else {
            return Err(Errno(EINVAL));
        };
        if nsec >= 1_000_000_000 {
            return Err(Errno(EINVAL));
        }
        let mut mono = timespec::default();
        Self::clock_gettime(CLOCK_MONOTONIC, Out::from_mut(&mut mono))?;
        let mono_ns = mono.tv_sec as u128 * 1_000_000_000 + mono.tv_nsec as u128;
        let start = (sec * 1_000_000_000 + nsec)
            .checked_sub(mono_ns)
            .ok_or(Errno(EINVAL))?;

        // Opening it for writing fails with EPERM unless we are root.
        let file = File::open(
            c"/scheme/sys/update_time_offset".into(),
            fcntl::O_WRONLY | fcntl::O_CLOEXEC,
        )?;
        let bytes = start.to_ne_bytes();
        if Self::write(*file, &bytes)? != bytes.len() {
            return Err(Errno(EIO));
        }
        Ok(())
    }

    fn close(fd: c_int) -> Result<()> {
        epoll::forget_fd(fd);
        let r = redox_rt::sys::close(fd as usize).map(|_| ());
        trace_log!("close({fd}) = {:?}", r);
        r.map_err(Errno::from)
    }

    fn dup2(fd1: c_int, fd2: c_int) -> Result<c_int> {
        // A negative fd would become a huge table index in redox-rt.
        if fd1 < 0 || fd2 < 0 {
            return Err(Errno(EBADF));
        }
        if fd1 != fd2 {
            epoll::forget_fd(fd2);
        }
        let r = redox_rt::sys::dup2(fd1 as usize, fd2 as usize);
        trace_log!("dup2({fd1}, {fd2}) = {:?}", r);
        Ok(r? as c_int)
    }

    fn exit(status: c_int) -> ! {
        redox_rt::sys::posix_exit(status)
    }

    unsafe fn execve(path: CStr, argv: *const *mut c_char, envp: *const *mut c_char) -> Result<()> {
        self::exec::execve(
            Executable::AtPath(path),
            self::exec::ArgEnv::C { argv, envp },
            None,
        )?;
        unreachable!()
    }
    unsafe fn fexecve(
        fildes: c_int,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> Result<()> {
        // The program's own path, not argv[0] (whatever the caller chose):
        // a dynamically linked program is opened again by it, in ld.so.
        let mut buf = [0_u8; limits::PATH_MAX];
        let arg0 = match Self::fpath(fildes, &mut buf) {
            Ok(len) => &buf[..len],
            Err(_) => unsafe { CStr::from_ptr(argv.read()) }.to_bytes(),
        };
        let _siglock = tmp_disable_signals();
        // The caller's descriptor: not closed if exec fails. (Not by struct
        // update syntax, whose temporary File would be dropped, closing it.)
        let mut file = File::new(fildes);
        file.reference = true;
        self::exec::execve(
            Executable::InFd { file, arg0 },
            self::exec::ArgEnv::C { argv, envp },
            None,
        )?;
        unreachable!()
    }

    fn fchdir(fd: c_int) -> Result<()> {
        path::fchdir(fd)?;
        Ok(())
    }

    fn fchmodat(dirfd: c_int, path: Option<CStr>, mode: mode_t, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        const MASK: c_int = !(fcntl::AT_SYMLINK_NOFOLLOW | fcntl::AT_EMPTY_PATH);
        if MASK & flags != 0 {
            return Err(Errno(EINVAL));
        }
        let mut path = path.ok_or(Errno(ENOENT))?;

        if path.is_empty() {
            if flags & AT_EMPTY_PATH == AT_EMPTY_PATH {
                if dirfd == AT_FDCWD {
                    path = c".".into();
                } else {
                    return Ok(libredox::fchmod(dirfd as usize, mode as u16)?);
                }
            } else {
                // If the path is empty but `AT_EMPTY_PATH` is **not** set, bail out.
                return Err(Errno(ENOENT));
            }
        }

        let file = openat2(dirfd, path, flags, 0)?;
        libredox::fchmod(*file as usize, mode as u16)?;
        Ok(())
    }

    fn fchownat(fildes: c_int, path: CStr, owner: uid_t, group: gid_t, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        const MASK: c_int = !(fcntl::AT_SYMLINK_NOFOLLOW | fcntl::AT_EMPTY_PATH);
        if MASK & flags != 0 {
            return Err(Errno(EINVAL));
        }
        let mut path = path;
        if path.is_empty() {
            if flags & AT_EMPTY_PATH == AT_EMPTY_PATH {
                if fildes == AT_FDCWD {
                    path = c".".into();
                } else {
                    return Ok(libredox::fchown(fildes as usize, owner as _, group as _)?);
                }
            } else {
                // If the path is empty but `AT_EMPTY_PATH` is **not** set, bail out.
                return Err(Errno(ENOENT));
            }
        }
        let file = openat2(fildes, path, flags, 0)?;
        libredox::fchown(*file as usize, owner as _, group as _)?;
        Ok(())
    }

    fn fcntl(fd: c_int, cmd: c_int, args: c_ulonglong) -> Result<c_int> {
        match cmd {
            F_SETLK | F_OFD_SETLK => {
                let is_ofd = cmd == F_OFD_SETLK;
                let flock = unsafe { &mut *(args as *mut flock) };

                let (start, len) = Self::relative_to_absolute_foffset(
                    fd as usize,
                    flock.l_whence,
                    flock.l_start,
                    flock.l_len,
                )?;

                let start = start as u64 | if is_ofd { 1 << 63 } else { 0 };
                let len = len as u64;

                match i32::from(flock.l_type) {
                    F_UNLCK => {
                        let meta = StdFsCallMeta::new(StdFsCallKind::Unlock, start, len);
                        let r = syscall::std_fs_call(fd as usize, &mut [], &meta);
                        trace_log!(
                            "fcntl({fd}, {} | F_UNLCK, [{start:x}:{:x}]#{}) = {r:?}",
                            if is_ofd { "F_OFD_SETLK" } else { "F_SETLK" },
                            len + start,
                            flock.l_pid
                        );
                        return r.map(|_| 0).map_err(Errno::from);
                    }

                    F_RDLCK | F_WRLCK => {
                        let is_wrclk = i32::from(flock.l_type) == F_WRLCK;
                        let meta = StdFsCallMeta::new(
                            StdFsCallKind::Lock,
                            start,
                            len | if is_wrclk { 1 << 63 } else { 0 },
                        );
                        let r = syscall::std_fs_call(fd as usize, &mut [], &meta);
                        trace_log!(
                            "fcntl({fd}, {} | {}, [{start:x}:{:x}]#{}) = {r:?}",
                            if is_ofd { "F_OFD_SETLK" } else { "F_SETLK" },
                            if is_wrclk { "F_WRLCK" } else { "F_RDLCK" },
                            len + start,
                            flock.l_pid
                        );
                        // A conflicting lock is EAGAIN for fcntl (the
                        // scheme says EWOULDBLOCK, which From makes EAGAIN).
                        return r.map(|_| 0).map_err(Errno::from);
                    }

                    _ => return Err(Errno(EINVAL)),
                };
            }

            F_GETLK | F_OFD_GETLK => {
                let is_ofd = cmd == F_OFD_GETLK;
                let flock = unsafe { &mut *(args as *mut flock) };

                if is_ofd && flock.l_pid != 0 {
                    log::warn!("POSIX requires `l_pid` to be 0 on input for `F_OFD_GETLK`");
                    return Err(Errno(EINVAL));
                }

                let (start, len) = Self::relative_to_absolute_foffset(
                    fd as usize,
                    flock.l_whence,
                    flock.l_start,
                    flock.l_len,
                )?;

                let mut start = start as u64;
                if is_ofd {
                    start |= 1 << 63;
                }

                let mut len = len as u64;
                if i32::from(flock.l_type) == F_WRLCK {
                    len |= 1 << 63;
                }

                // The scheme reads the request from the metadata, as for Lock, and writes the
                // blocking lock's start and length into the payload.
                let meta = StdFsCallMeta::new(StdFsCallKind::GetLock, start, len);
                let payload = &mut [0u64; 2];
                // `pid` if traditional POSIX otherwise 0
                let val =
                    match syscall::std_fs_call(fd as usize, bytes_of_slice_mut(payload), &meta) {
                        // According to POSIX Issue 8:
                        // > If no lock is found that would prevent this lock from being created, then
                        // > the structure shall be left unchanged except for the lock type in `l_type`
                        // > which shall be set to F_UNLCK.
                        Err(err) if err.errno == ESRCH => {
                            flock.l_type = F_UNLCK as i16;
                            return Ok(0);
                        }

                        Ok(val) => val,
                        Err(err) => return Err(Errno::from(err)),
                    };

                debug_assert_ne!(payload[0] & (1 << 63), 1 << 63);

                if is_ofd {
                    flock.l_pid = -1;
                } else {
                    flock.l_pid = val as i32;
                }

                let len = payload[1] & !(1 << 63);
                if payload[1] & (1 << 63) == (1 << 63) {
                    flock.l_type = F_WRLCK as i16;
                } else {
                    flock.l_type = F_RDLCK as i16;
                }

                flock.l_whence = SEEK_SET as _;
                flock.l_start = payload[0] as i64;
                flock.l_len = len as i64;
                return Ok(0);
            }

            F_SETLKW | F_OFD_SETLKW => {
                // The lock table (in the filesystem scheme) has no queue of
                // waiters, so wait by retrying: soon at first, then every
                // 50 ms. A signal ends the wait with EINTR, as POSIX wants.
                let try_cmd = if cmd == F_SETLKW {
                    F_SETLK
                } else {
                    F_OFD_SETLK
                };
                let mut wait_ms = 1;
                loop {
                    match Self::fcntl(fd, try_cmd, args) {
                        Err(Errno(EAGAIN)) => {}
                        other => return other,
                    }
                    let ts = timespec {
                        tv_sec: 0,
                        tv_nsec: wait_ms * 1_000_000,
                    };
                    Self::nanosleep(&ts, None)?;
                    wait_ms = (wait_ms * 2).min(50);
                }
            }

            fcntl::F_DUPFD_CLOFORK => {
                let new = Self::fcntl(fd, fcntl::F_DUPFD, args)?;
                if let Err(err) = set_clofork(new) {
                    let _ = Self::close(new);
                    return Err(err);
                }
                return Ok(new);
            }

            _ => {}
        }

        Ok(redox_rt::sys::fcntl(fd as usize, cmd as usize, args as usize)? as c_int)
    }

    fn fdatasync(fd: c_int) -> Result<()> {
        // TODO: "Needs" syscall update
        syscall::fsync(fd as usize)?;
        Ok(())
    }

    fn flock(fd: c_int, operation: c_int) -> Result<()> {
        // A whole-file lock owned by the open file description, as flock()
        // locks are: shared by dup() and fork(), released when the last
        // descriptor of it is closed.
        let l_type = match operation & !sys_file::LOCK_NB {
            sys_file::LOCK_SH => F_RDLCK,
            sys_file::LOCK_EX => F_WRLCK,
            sys_file::LOCK_UN => F_UNLCK,
            _ => return Err(Errno(EINVAL)),
        };
        let cmd = if operation & sys_file::LOCK_NB != 0 || l_type == F_UNLCK {
            F_OFD_SETLK
        } else {
            F_OFD_SETLKW
        };
        let mut lock = flock {
            l_type: l_type as c_short,
            l_whence: SEEK_SET as c_short,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        match Self::fcntl(fd, cmd, &mut lock as *mut flock as c_ulonglong) {
            // Files of schemes without a lock table (pipes, devices) can't
            // be locked by anyone else either: the lock is trivially held.
            Err(Errno(ENOSYS | EOPNOTSUPP)) => Ok(()),
            Err(Errno(EAGAIN)) => Err(Errno(EWOULDBLOCK)),
            other => other.map(|_| ()),
        }
    }

    unsafe fn fork() -> Result<pid_t> {
        // TODO: Find way to avoid lock.
        let _guard = CLONE_LOCK.write();

        // The heap lock is held while the address space is copied (after
        // the fd table locks, which are held while allocating).
        static HEAP_LOCK: redox_rt::sys::ForkCopyLock = redox_rt::sys::ForkCopyLock {
            lock: crate::platform::allocator::lock_for_fork,
            unlock: crate::platform::allocator::unlock_for_fork,
        };
        redox_rt::sys::set_fork_copy_lock(&HEAP_LOCK);

        let r = redox_rt::proc::fork_impl(&redox_rt::proc::ForkArgs::Managed);

        #[cfg(not(feature = "no_trace"))]
        if !matches!(r, Ok(0)) {
            trace_log!("fork() = {r:?}");
        }

        Ok(r? as pid_t)
    }

    fn fstatat(dirfd: c_int, path: Option<CStr>, buf: Out<stat>, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        // `path` should be non-null.
        let mut path = path.ok_or(Errno(EFAULT))?;

        if path.is_empty() {
            if flags & AT_EMPTY_PATH == AT_EMPTY_PATH {
                if dirfd == AT_FDCWD {
                    path = c".".into();
                } else {
                    return Ok(libredox::fstat(dirfd as usize, Some(buf))?);
                }
            } else {
                // If the path is empty but `AT_EMPTY_PATH` is **not** set, bail out.
                return Err(Errno(ENOENT));
            }
        }

        // "name/" must be a directory (ENOTDIR otherwise), and a symlink
        // there is followed even with AT_SYMLINK_NOFOLLOW (as on Linux).
        let (flags, oflags) = if ends_with_slash(path) {
            (
                flags & !fcntl::AT_SYMLINK_NOFOLLOW,
                fcntl::O_PATH | fcntl::O_DIRECTORY,
            )
        } else {
            (flags, fcntl::O_PATH)
        };
        let file = openat2(dirfd, path, flags, oflags)?;
        libredox::fstat(*file as usize, Some(buf))?;
        Ok(())
    }

    fn fstatvfs(fildes: c_int, buf: Out<statvfs>) -> Result<()> {
        libredox::fstatvfs(fildes as usize, Some(buf))?;
        Ok(())
    }

    fn fsync(fd: c_int) -> Result<()> {
        libredox::fsync(fd as usize)?;
        Ok(())
    }

    fn ftruncate(fd: c_int, len: off_t) -> Result<()> {
        libredox::ftruncate(fd as usize, len as usize)?;
        Ok(())
    }

    #[inline]
    unsafe fn futex_wait(addr: *mut u32, val: u32, deadline: Option<&timespec>) -> Result<()> {
        let deadline = deadline.map(syscall::TimeSpec::from);
        (unsafe { redox_rt::sys::sys_futex_wait(addr, val, deadline.as_ref()) })?;
        Ok(())
    }
    #[inline]
    unsafe fn futex_wake(addr: *mut u32, num: u32) -> Result<u32> {
        Ok(unsafe { redox_rt::sys::sys_futex_wake(addr, num) }?)
    }

    fn utimensat(
        dirfd: c_int,
        path: CStr,
        times: Option<&[timespec; 2]>,
        flag: c_int,
    ) -> Result<()> {
        let _siglock = tmp_disable_signals();
        let mut path = path;
        if path.is_empty() {
            if flag & AT_EMPTY_PATH == AT_EMPTY_PATH {
                if dirfd == AT_FDCWD {
                    path = c".".into();
                } else {
                    return Ok(libredox::futimens(dirfd as usize, times)?);
                }
            } else {
                // If the path is empty but `AT_EMPTY_PATH` is **not** set, bail out.
                return Err(Errno(ENOENT));
            }
        }

        let file = openat2(dirfd, path, flag, fcntl::O_PATH | fcntl::O_CLOEXEC)?;
        Ok(libredox::futimens(*file as usize, times)?)
    }

    fn getcwd(buf: Out<[u8]>) -> Result<()> {
        path::getcwd(buf)?;
        Ok(())
    }

    fn getdents(fd: c_int, buf: &mut [u8], opaque: u64) -> Result<usize> {
        Ok(libredox::getdents(fd as usize, buf, opaque)?)
    }

    fn dir_seek(_fd: c_int, _off: u64) -> Result<()> {
        // Redox getdents takes an explicit (opaque) offset, so this is a no-op.
        Ok(())
    }
    // NOTE: fn is unsafe, but this just means we can assume more things. impl is safe
    // FIXME use offset or remove it
    unsafe fn dent_reclen_offset(this_dent: &[u8], _offset: usize) -> Option<(u16, u64)> {
        let mut header = DirentHeader::default();
        header.copy_from_slice(this_dent.get(..size_of::<DirentHeader>())?);

        // If scheme does not send a NUL byte, this shouldn't be able to cause UB for the caller.
        if this_dent.get(usize::from(header.record_len) - 1) != Some(&b'\0') {
            return None;
        }

        Some((header.record_len, header.next_opaque_id))
    }

    fn getegid() -> gid_t {
        redox_rt::sys::posix_getresugid().egid as gid_t
    }

    fn geteuid() -> uid_t {
        redox_rt::sys::posix_getresugid().euid as uid_t
    }

    fn getgid() -> gid_t {
        redox_rt::sys::posix_getresugid().rgid as gid_t
    }

    fn getgroups(mut list: Out<[gid_t]>) -> Result<c_int> {
        // FIXME: this operation doesn't scale when group/passwd file grows

        let uid = Self::geteuid();
        let pwd = crate::header::pwd::getpwuid(uid);

        if pwd.is_null() {
            return Err(Errno(ENOENT));
        }

        let username = unsafe { CStr::from_ptr((*pwd).pw_name) };
        let username = username.to_bytes_with_nul();
        let mut count = 0;

        unsafe {
            use crate::header::grp;
            grp::setgrent();

            while let Some(grp) = grp::getgrent().as_ref() {
                let mut i = 0;
                let mut found = false;

                while !(*grp.gr_mem.offset(i)).is_null() {
                    let member = CStr::from_ptr(*grp.gr_mem.offset(i));
                    if member.to_bytes_with_nul() == username {
                        found = true;
                        break;
                    }
                    i += 1;
                }

                if found {
                    if !list.is_empty() && count < list.len() {
                        list.index(count).write(grp.gr_gid);
                    }
                    count += 1;
                }
            }
            grp::endgrent();
        }

        if !list.is_empty() && count > list.len() {
            return Err(Errno(EINVAL));
        }

        Ok(count as i32)
    }

    fn getpagesize() -> usize {
        PAGE_SIZE
    }

    fn getpgid(pid: pid_t) -> Result<pid_t> {
        Ok(redox_rt::sys::posix_getpgid(pid as usize)? as pid_t)
    }

    fn getpid() -> pid_t {
        redox_rt::sys::posix_getpid() as pid_t
    }

    fn getppid() -> pid_t {
        redox_rt::sys::posix_getppid() as pid_t
    }

    fn getpriority(which: c_int, who: id_t) -> Result<c_int> {
        match redox_rt::sys::posix_getpriority(which, who) {
            Ok(kernel_prio) => {
                let posix_prio = -(kernel_prio as i32) + 40_i32;
                Ok(posix_prio)
            }
            Err(e) => Err(Errno::from(e)),
        }
    }

    fn getrandom(buf: &mut [u8], flags: c_uint) -> Result<usize> {
        let rnd_fd = match CACHED_RANDOM_FD.get() {
            Some(fd) => fd,
            None => {
                let path = if flags & sys_random::GRND_RANDOM != 0 {
                    //TODO: /dev/random equivalent
                    "/scheme/rand"
                } else {
                    "/scheme/rand"
                };
                let open_flags1 = syscall::O_RDONLY | redox_protocols::protocol::O_CLOEXEC;
                let open_flags2 = open_flags1 | syscall::O_NONBLOCK;
                let ep = [
                    redox_rt::sys::open_into_upper(path, open_flags1)?,
                    redox_rt::sys::open_into_upper(path, open_flags2)?,
                ];
                //TODO: different fd to save if /dev/random equivalent is used
                CACHED_RANDOM_FD.set(Some(ep));
                ep
            }
        };

        let rnd_fd = if flags & sys_random::GRND_NONBLOCK != 0 {
            rnd_fd[1]
        } else {
            rnd_fd[0]
        };

        match syscall::read(rnd_fd, buf) {
            Ok(b) => Ok(b),
            Err(err) => {
                if err.errno == EBADF {
                    CACHED_RANDOM_FD.set(None);
                }
                Err(Errno::from(err))
            }
        }
    }

    fn getresgid(
        rgid_out: Option<Out<gid_t>>,
        egid_out: Option<Out<gid_t>>,
        sgid_out: Option<Out<gid_t>>,
    ) -> Result<()> {
        let Resugid {
            rgid, egid, sgid, ..
        } = redox_rt::sys::posix_getresugid();
        if let Some(mut rgid_out) = rgid_out {
            rgid_out.write(rgid as _);
        }
        if let Some(mut egid_out) = egid_out {
            egid_out.write(egid as _);
        }
        if let Some(mut sgid_out) = sgid_out {
            sgid_out.write(sgid as _);
        }
        Ok(())
    }
    fn getresuid(
        ruid_out: Option<Out<uid_t>>,
        euid_out: Option<Out<uid_t>>,
        suid_out: Option<Out<uid_t>>,
    ) -> Result<()> {
        let Resugid {
            ruid, euid, suid, ..
        } = redox_rt::sys::posix_getresugid();
        if let Some(mut ruid_out) = ruid_out {
            ruid_out.write(ruid as _);
        }
        if let Some(mut euid_out) = euid_out {
            euid_out.write(euid as _);
        }
        if let Some(mut suid_out) = suid_out {
            suid_out.write(suid as _);
        }
        Ok(())
    }

    fn getrlimit(resource: c_int, mut rlim: Out<rlimit>) -> Result<()> {
        if !(0..RLIMIT_NLIMITS).contains(&resource) {
            return Err(Errno(EINVAL));
        }
        let mut redox_rlimit = Rlimit::const_default();
        let out = match redox_rt::sys::posix_getrlimit(resource as usize, &mut redox_rlimit) {
            Ok(_) => Ok(()),
            Err(e) => Err(e.into()),
        };
        rlim.write(rlimit {
            rlim_cur: redox_rlimit.rlim_cur,
            rlim_max: redox_rlimit.rlim_max,
        });
        out
    }

    unsafe fn setrlimit(resource: c_int, rlim: *const rlimit) -> Result<()> {
        if !(0..RLIMIT_NLIMITS).contains(&resource) {
            return Err(Errno(EINVAL));
        }

        let Some(rlim) = (unsafe { rlim.as_ref() }) else {
            return Err(Errno(EINVAL));
        };
        let rlim = &Rlimit {
            rlim_cur: rlim.rlim_cur,
            rlim_max: rlim.rlim_max,
        };

        match redox_rt::sys::posix_setrlimit(resource as usize, rlim) {
            Ok(_) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn getrusage(who: c_int, mut r_usage: Out<rusage>) -> Result<()> {
        // The kernel accounts CPU time per context, without splitting user
        // and system time, and does not keep the time of reaped children.
        let clock = match who {
            RUSAGE_SELF => Some(CLOCK_PROCESS_CPUTIME_ID),
            RUSAGE_THREAD => Some(CLOCK_THREAD_CPUTIME_ID),
            RUSAGE_CHILDREN => None,
            _ => return Err(Errno(EINVAL)),
        };
        // SAFETY: rusage is plain data; all zeroes is a valid value.
        let mut usage: rusage = unsafe { mem::zeroed() };
        if let Some(clock) = clock {
            let mut ts = timespec::default();
            Self::clock_gettime(clock, Out::from_mut(&mut ts))?;
            usage.ru_utime = timeval {
                tv_sec: ts.tv_sec,
                tv_usec: (ts.tv_nsec / 1000) as _,
            };
        }
        r_usage.write(usage);
        Ok(())
    }

    fn getsid(pid: pid_t) -> Result<pid_t> {
        Ok(redox_rt::sys::posix_getsid(pid as usize)? as _)
    }

    fn gettid() -> pid_t {
        // This is used by pthread mutexes for reentrant checks and must be nonzero
        // and unique for each thread in the same process (but not cross-process)
        let thread_fd = Self::current_os_tid().thread_fd;
        (thread_fd & !syscall::UPPER_FDTBL_TAG)
            .checked_add(1)
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn gettimeofday(mut tp: Out<timeval>, tzp: Option<Out<timezone>>) -> Result<()> {
        let mut redox_tp = redox_timespec::default();
        syscall::clock_gettime(syscall::CLOCK_REALTIME, &mut redox_tp)?;
        tp.write(timeval {
            tv_sec: redox_tp.tv_sec as time_t,
            tv_usec: (redox_tp.tv_nsec / 1000) as suseconds_t,
        });

        if let Some(mut tzp) = tzp {
            tzp.write(timezone {
                tz_minuteswest: 0,
                tz_dsttime: 0,
            });
        }
        Ok(())
    }

    fn getuid() -> uid_t {
        redox_rt::sys::posix_getresugid().ruid as uid_t
    }

    fn linkat(fd1: c_int, oldpath: CStr, fd2: c_int, newpath: CStr, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        // make sure the flags passed are valid.
        // valid states: AT_SYMLINK_FOLLOW, or 0.
        if (flags & !(AT_SYMLINK_FOLLOW)) != 0 {
            return Err(Errno(EINVAL));
        }

        // By default, we don't follow the symlink if there is one.
        // We only follow it if AT_SYMLINK_FOLLOW is passed in flags.
        // We represent this by setting O_NOFOLLOW by default, and clearing it
        // if AT_SYMLINK_FOLLOW is present.
        let mut oflags = fcntl::O_PATH | fcntl::O_CLOEXEC | fcntl::O_NOFOLLOW;
        if (flags & AT_SYMLINK_FOLLOW) == AT_SYMLINK_FOLLOW {
            oflags &= !fcntl::O_NOFOLLOW;
        }

        let file = File::openat(fd1, oldpath, oflags)?;

        let new_path = RedoxStr::new_from_c(newpath.to_cstr()).ok_or(Error::new(EINVAL))?;
        let (new_dfd, new_target) = path::resolve_open_to_dir(fd2, &new_path)?;

        let r = redox_rt::sys::flinkat(
            *file as usize,
            new_dfd.as_raw_fd(),
            new_target.as_ref(),
            flags as u32,
        );

        trace_log!(
            "flinkat({fd1}, {oldpath:?}, {fd2}, {newpath:?}, {flags:x}) = [{:?}] {:?}",
            new_target.as_ref(),
            r
        );

        r.map_err(Into::into)
    }

    fn lseek(fd: c_int, offset: off_t, whence: c_int) -> Result<off_t> {
        // Redox file systems keep no holes, so SEEK_DATA finds data at any
        // offset inside the file and SEEK_HOLE finds the hole POSIX
        // assumes at its end.
        if whence == crate::header::unistd::SEEK_DATA || whence == crate::header::unistd::SEEK_HOLE {
            let mut st = stat::default();
            Self::fstat(fd, Out::from_mut(&mut st))?;
            if offset < 0 || offset >= st.st_size {
                return Err(Errno(ENXIO));
            }
            let target = if whence == crate::header::unistd::SEEK_DATA {
                offset
            } else {
                st.st_size
            };
            return Self::lseek(fd, target, SEEK_SET);
        }
        Ok(syscall::lseek(fd as usize, offset as isize, whence as usize)? as off_t)
    }

    fn mkdirat(dir_fd: c_int, path_name: CStr, mode: mode_t) -> Result<()> {
        // mkdir("dir/") makes "dir", as on Linux: creating a path with a
        // trailing slash is EISDIR for open(), so mkdir failed (CPython
        // test_tarfile test_longname_directory).
        let bytes = path_name.to_bytes();
        let keep = bytes
            .iter()
            .rposition(|&b| b != b'/')
            .map_or(bytes.len().min(1), |i| i + 1);
        let trimmed;
        let path_name = if keep < bytes.len() {
            let mut owned = bytes[..keep].to_vec();
            owned.push(0);
            trimmed = owned;
            CStr::from_bytes_with_nul(&trimmed).map_err(|_| Errno(EINVAL))?
        } else {
            path_name
        };
        File::createat(
            dir_fd,
            path_name,
            fcntl::O_DIRECTORY | fcntl::O_EXCL | fcntl::O_CLOEXEC,
            mode,
        )?;
        Ok(())
    }

    fn mkfifoat(dir_fd: c_int, path_name: CStr, mode: mode_t) -> Result<()> {
        Sys::mknodat(
            dir_fd,
            path_name,
            syscall::MODE_FIFO as mode_t | (mode & 0o777),
            0,
        )
    }

    fn mknodat(dir_fd: c_int, path_name: CStr, mode: mode_t, _dev: dev_t) -> Result<()> {
        // Regular files and FIFOs (which RedoxFS stores) can be made. The
        // file systems have no device or socket nodes: Linux also says
        // EPERM where a file system lacks the node type.
        let kind = mode & sys_stat::S_IFMT;
        match kind {
            0 | sys_stat::S_IFREG | sys_stat::S_IFIFO => {}
            _ => return Err(Errno(EPERM)),
        }
        let file = File::createat(
            dir_fd,
            path_name,
            fcntl::O_CREAT | fcntl::O_EXCL | fcntl::O_CLOEXEC,
            (mode & 0o7777) | (kind & sys_stat::S_IFIFO),
        )?;
        if kind == sys_stat::S_IFIFO {
            // A file system without FIFO nodes ignores the type and makes a
            // regular file, and mkfifo would seem to work (programs that
            // fall back without FIFOs, as make's jobserver, would not).
            let mut st = syscall::Stat::default();
            redox_rt::sys::fstat(*file as usize, &mut st)?;
            if st.st_mode as mode_t & sys_stat::S_IFMT != sys_stat::S_IFIFO {
                drop(file);
                let _ = Self::unlinkat(dir_fd, path_name, 0);
                return Err(Errno(EPERM));
            }
        }
        Ok(())
    }

    #[expect(unused_variables, reason = "Redox never swaps")]
    unsafe fn mlock(addr: *const c_void, len: usize) -> Result<()> {
        Ok(())
    }

    #[expect(unused_variables, reason = "Redox never swaps")]
    unsafe fn mlockall(flags: c_int) -> Result<()> {
        Ok(())
    }

    unsafe fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fildes: c_int,
        off: off_t,
    ) -> Result<*mut c_void> {
        // 0 is invalid per spec
        if len == 0 {
            return Err(Errno(EINVAL));
        }
        let Some(size) = round_up_to_page_size(len) else {
            return Err(Errno(ENOMEM));
        };

        let map = Map {
            offset: off as usize,
            size,
            flags: syscall::MapFlags::from_bits_truncate(
                ((prot as usize) << 16) | ((flags as usize) & 0xFFFF),
            ),
            address: addr as usize,
        };

        Ok(if flags & MAP_ANONYMOUS == MAP_ANONYMOUS {
            (unsafe { syscall::fmap(!0, &map) })?
        } else {
            (unsafe { syscall::fmap(fildes as usize, &map) })?
        } as *mut c_void)
    }

    #[expect(unused_variables, reason = "function not yet implemented")]
    unsafe fn mremap(
        addr: *mut c_void,
        len: usize,
        new_len: usize,
        flags: c_int,
        args: *mut c_void,
    ) -> Result<*mut c_void> {
        Err(Errno(ENOSYS))
    }

    unsafe fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> Result<()> {
        let Some(len) = round_up_to_page_size(len) else {
            return Err(Errno(ENOMEM));
        };
        let Some(prot) = syscall::MapFlags::from_bits((prot as usize) << 16) else {
            return Err(Errno(EINVAL));
        };
        (unsafe { syscall::mprotect(addr as usize, len, prot) })?;
        Ok(())
    }

    unsafe fn msync(addr: *mut c_void, len: usize, flags: c_int) -> Result<()> {
        use crate::header::sys_mman::{MS_ASYNC, MS_INVALIDATE, MS_SYNC};
        let _ = len;
        if !(addr as usize).is_multiple_of(Self::getpagesize())
            || flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
            || flags & (MS_ASYNC | MS_SYNC) == (MS_ASYNC | MS_SYNC)
        {
            return Err(Errno(EINVAL));
        }
        // There is no msync in the kernel or the scheme protocol yet
        // (Opcode::Msync is a TODO). A MAP_SHARED file mapping maps the
        // scheme's own pages, so its writes are already what read() and
        // other mappings of the file see (MS_ASYNC, MS_INVALIDATE); the
        // scheme writes them to storage when they are unmapped (munmap,
        // exit), not yet at MS_SYNC. Failing with ENOSYS made every caller
        // fail outright (Python's mmap.flush(), databases).
        Ok(())
    }

    #[expect(unused_variables, reason = "Redox never swaps")]
    unsafe fn munlock(addr: *const c_void, len: usize) -> Result<()> {
        Ok(())
    }

    unsafe fn munlockall() -> Result<()> {
        // Redox never swaps
        Ok(())
    }

    unsafe fn munmap(addr: *mut c_void, len: usize) -> Result<()> {
        // 0 is invalid per spec
        if len == 0 {
            return Err(Errno(EINVAL));
        }
        let Some(len) = round_up_to_page_size(len) else {
            return Err(Errno(ENOMEM));
        };
        (unsafe { syscall::funmap(addr as usize, len) })?;
        Ok(())
    }

    unsafe fn madvise(addr: *mut c_void, len: usize, flags: c_int) -> Result<()> {
        use crate::header::sys_mman::{
            MADV_DODUMP, MADV_DONTDUMP, MADV_NORMAL, MADV_RANDOM, MADV_SEQUENTIAL, MADV_WILLNEED,
        };
        // Hints that change nothing a program can see: accepted quietly
        // (sshd marks its key memory MADV_DONTDUMP; Redox writes no core
        // dumps). MADV_DONTNEED zeroes anonymous memory on Linux, which is
        // not done here: still logged.
        if matches!(
            flags,
            MADV_NORMAL
                | MADV_RANDOM
                | MADV_SEQUENTIAL
                | MADV_WILLNEED
                | MADV_DONTDUMP
                | MADV_DODUMP
        ) {
            return Ok(());
        }
        todo_skip!(
            0,
            "madvise({:p}, 0x{:x}, 0x{:x}): not implemented",
            addr,
            len,
            flags
        );
        Ok(())
    }

    fn nanosleep(rqtp: &timespec, rmtp: Option<Out<timespec>>) -> Result<()> {
        let redox_rqtp = rqtp.into();
        let mut redox_rmtp = syscall::TimeSpec::default();
        match redox_rt::sys::posix_nanosleep(&redox_rqtp, &mut redox_rmtp) {
            Ok(()) => Ok(()),
            Err(Error { errno: EINTR }) => {
                if let Some(mut rmtp) = rmtp {
                    rmtp.write((&redox_rmtp).into());
                }
                Err(Errno(EINTR))
            }
            Err(Error { errno: e }) => Err(Errno(e)),
        }
    }

    fn openat(dirfd: c_int, path: CStr, oflag: c_int, mode: mode_t) -> Result<c_int> {
        // A path that ends with '/' names a directory (POSIX): it was
        // ignored, so open("missing/", O_CREAT) made a regular file and
        // open("file/") opened the file (CPython shutil.copyfile to a
        // missing directory). O_CREAT on such a path is EISDIR, as on Linux.
        let mut oflag = oflag;
        if ends_with_slash(path) {
            if oflag & fcntl::O_CREAT == fcntl::O_CREAT {
                return Err(Errno(EISDIR));
            }
            oflag |= fcntl::O_DIRECTORY;
        }
        // POSIX states that umask should affect the following:
        //
        // open, openat, creat, mkdir, mkdirat,
        // mkfifo, mkfifoat, mknod, mknodat,
        // mq_open, and sem_open,
        //
        // all of which (the ones that exist thus far) currently call this function.
        let effective_mode = mode & !(redox_rt::sys::get_umask() as mode_t);

        let fd = path::with_c_path(path.to_cstr(), |path| {
            Ok(libredox::openat(dirfd, path, oflag, effective_mode)?)
        })? as c_int;
        if oflag & fcntl::O_CLOFORK == fcntl::O_CLOFORK {
            if let Err(err) = set_clofork(fd) {
                let _ = Self::close(fd);
                return Err(err);
            }
        }

        // BSD O_SHLOCK/O_EXLOCK: take the flock() lock as part of the open
        // (waiting for it unless O_NONBLOCK).
        let lock = if oflag & fcntl::O_EXLOCK == fcntl::O_EXLOCK {
            sys_file::LOCK_EX
        } else if oflag & fcntl::O_SHLOCK == fcntl::O_SHLOCK {
            sys_file::LOCK_SH
        } else {
            0
        };
        if lock != 0 {
            let nb = if oflag & fcntl::O_NONBLOCK == fcntl::O_NONBLOCK {
                sys_file::LOCK_NB
            } else {
                0
            };
            if let Err(err) = Self::flock(fd, lock | nb) {
                let _ = Self::close(fd);
                return Err(err);
            }
        }
        Ok(fd)
    }

    fn pipe2(mut fds: Out<[c_int; 2]>, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        let r = extra::pipe2((flags & !fcntl::O_CLOFORK) as usize);
        trace_log!("pipe2({flags:x}) = {:?}", r);
        let pair = r?;
        if flags & fcntl::O_CLOFORK == fcntl::O_CLOFORK {
            if let Err(err) = set_clofork(pair[0]).and_then(|()| set_clofork(pair[1])) {
                let _ = Self::close(pair[0]);
                let _ = Self::close(pair[1]);
                return Err(err);
            }
        }
        fds.write(pair);
        Ok(())
    }

    fn poll(fds: &mut [pollfd], timeout: c_int) -> Result<c_int> {
        Self::redox_poll(fds, timeout, None)
    }

    fn ppoll(
        fds: &mut [pollfd],
        tmo_opt: Option<&timespec>,
        sigmask: Option<&sigset_t>,
    ) -> Result<c_int> {
        let timeout = match tmo_opt {
            Some(tmo) => {
                if tmo.tv_sec > (c_int::MAX / 1000).into() {
                    c_int::MAX
                } else {
                    #[cfg(target_pointer_width = "64")]
                    let tv_nsec = c_int::try_from(tmo.tv_nsec).unwrap_or(c_int::MAX);
                    #[cfg(target_pointer_width = "32")]
                    let tv_nsec = tmo.tv_nsec;
                    (c_int::try_from(tmo.tv_sec).expect("within bounds") * 1000)
                        + (tv_nsec / 1000000)
                }
            }
            None => -1,
        };
        Self::redox_poll(fds, timeout, sigmask)
    }

    fn posix_fallocate(fd: c_int, offset: u64, length: NonZeroU64) -> Result<()> {
        // No lock, as in glibc: an advisory lock does not keep other writers from changing the
        // length anyway, and this one (a flock, which on Redox is a whole-file OFD lock) was
        // refused while the process held record locks on the file, which SQLite does when it
        // extends a database: the wait never ended. If the file grows between fstat and
        // ftruncate below, ftruncate cuts it back to offset + length.
        // posix_fallocate is less nuanced than the Linux syscall fallocate.
        // If the byte range is already allocated, posix_fallocate doesn't do any extra work.
        // If the byte range is unallocated; free, uninitialized bytes are reserved.
        // posix_fallocate does not shrink files.
        //
        // The main purpose of it is to ensure subsequent writes to a byte range don't fail.
        let length = length.get();
        let total_offset = offset.checked_add(length).ok_or(Errno(EFBIG))?;

        let mut stat: stat = stat::default();
        libredox::fstat(fd as usize, Some(Out::from_mut(&mut stat)))?;
        let st_size = stat.st_size as u64;
        // The difference between total_offset and the file size is the number of bytes to
        // allocate. So, if it's negative then the file is already large enough and we don't
        // need to do any extra work.
        if let Some(total_len) = total_offset
            .checked_sub(st_size)
            .and_then(|diff| st_size.checked_add(diff))
        {
            let total_len: usize = total_len.try_into().map_err(|_| Errno(EFBIG))?;
            libredox::ftruncate(fd as usize, total_len)?;
        }

        Ok(())
    }

    fn posix_getdents(fildes: c_int, buf: &mut [u8]) -> Result<usize> {
        let current_offset = Self::lseek(fildes, 0, SEEK_CUR)? as u64;
        let bytes_read = Self::getdents(fildes, buf, current_offset)?;
        if bytes_read == 0 {
            return Ok(0);
        }
        let mut bytes_processed = 0;
        let mut next_offset = current_offset;

        while bytes_processed < bytes_read {
            let remaining_slice = &buf[bytes_processed..];
            let (reclen, opaque_next) =
                unsafe { Self::dent_reclen_offset(remaining_slice, bytes_processed) }
                    .ok_or(Errno(EIO))?;
            if reclen == 0 {
                return Err(Errno(EIO));
            }

            bytes_processed += reclen as usize;
            next_offset = opaque_next;
        }

        Self::lseek(fildes, next_offset as off_t, SEEK_SET)?;
        Ok(bytes_read)
    }

    unsafe fn rlct_clone(
        stack: *mut usize,
        os_specific: &mut OsSpecific,
    ) -> Result<crate::pthread::OsTid> {
        let _guard = CLONE_LOCK.read();
        let res = unsafe { redox_rt::thread::rlct_clone_impl(stack, os_specific) };

        res.map(|thread_fd| crate::pthread::OsTid { thread_fd })
            .map_err(Errno::from)
    }

    unsafe fn rlct_kill(os_tid: crate::pthread::OsTid, signal: usize) -> Result<()> {
        redox_rt::sys::posix_kill_thread(os_tid.thread_fd, signal as u32)?;
        Ok(())
    }
    fn current_os_tid() -> crate::pthread::OsTid {
        crate::pthread::OsTid {
            thread_fd: RtTcb::current().thread_fd().as_raw_fd(),
        }
    }

    fn read(fd: c_int, buf: &mut [u8]) -> Result<usize> {
        let fd = usize::try_from(fd).map_err(|_| Errno(EBADF))?;
        Ok(redox_rt::sys::posix_read(fd, buf)?)
    }

    fn pread(fd: c_int, buf: &mut [u8], offset: off_t) -> Result<usize> {
        unsafe {
            Ok(syscall::syscall5(
                syscall::SYS_READ2,
                fd as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                offset as usize,
                !0,
            )?)
        }
    }

    unsafe fn readv(fildes: c_int, iov: *const iovec, iovcnt: c_int) -> Result<usize> {
        let iovs = unsafe {
            slice::from_raw_parts(iov, usize::try_from(iovcnt).expect("iovcnt is positive"))
        };
        let mut vec = unsafe { gather(iovs) };

        let n = Self::read(fildes, &mut vec)?;

        unsafe { scatter(iovs, &vec) };

        Ok(n)
    }

    fn fpath(fildes: c_int, out: &mut [u8]) -> Result<usize> {
        // Since this is used by realpath, it converts from the old format to the new one for
        // compatibility reasons
        let mut buf = [0; limits::PATH_MAX];
        let redox_path = path::standard_fpath(fildes as usize, &mut buf)?;

        let mut cursor = io::Cursor::new(out);
        match write!(cursor, "{}", redox_path.as_ref()) {
            Ok(()) => Ok(cursor.position() as usize),
            Err(err) => {
                log::warn!(
                    "fpath is too long for buffer: {:?} {:?}",
                    redox_path.as_ref(),
                    err
                );
                Err(Errno(ENAMETOOLONG))
            }
        }
    }

    fn readlinkat(dirfd: c_int, path: CStr, out: &mut [u8]) -> Result<usize> {
        let _siglock = tmp_disable_signals();
        let file = openat2(
            dirfd,
            path,
            0,
            fcntl::O_RDONLY | fcntl::O_SYMLINK | fcntl::O_CLOEXEC,
        )?;
        Sys::read(*file, out)
    }

    fn renameat2(
        old_dir: c_int,
        old_path: CStr,
        new_dir: c_int,
        new_path: CStr,
        flags: c_uint,
    ) -> Result<()> {
        let _siglock = tmp_disable_signals();
        const MASK: c_uint = !RENAME_NOREPLACE;
        if MASK & flags != 0 {
            return Err(Errno(EOPNOTSUPP));
        }

        let oldpath = RedoxStr::new_from_c(old_path.to_cstr()).ok_or(Error::new(EINVAL))?;
        let newpath = RedoxStr::new_from_c(new_path.to_cstr()).ok_or(Error::new(EINVAL))?;
        let (old_dfd, old_target) = path::resolve_open_to_dir(old_dir, &oldpath)?;
        let (new_dfd, new_target) = path::resolve_open_to_dir(new_dir, &newpath)?;

        let r = redox_rt::sys::frenameat(
            old_dfd.as_raw_fd(),
            old_target.as_ref(),
            new_dfd.as_raw_fd(),
            new_target.as_ref(),
            flags,
        );

        trace_log!(
            "frenameat({old_dir}, {old_path:?}, {new_dir}, {new_path:?}, {flags:x}) = [{:?}] {:?}",
            new_target.as_ref(),
            r
        );

        r.map_err(Into::into)
    }

    fn sched_yield() -> Result<()> {
        syscall::sched_yield()?;
        Ok(())
    }

    fn self_exe(out: &mut [u8]) -> Result<usize> {
        let fd = Self::open(
            c"/scheme/sys/exe".into(),
            fcntl::O_RDONLY | fcntl::O_CLOEXEC,
            0,
        )?;
        let res = Self::read(fd, out);
        let _ = Self::close(fd);
        res
    }

    unsafe fn setgroups(size: size_t, _list: *const gid_t) -> Result<()> {
        // Redox keeps no supplementary group list per process: getgroups
        // reads the effective user's groups from /etc/group. So after the
        // usual setgroups + setuid sequence (login, sshd, su) the process
        // has the groups of the user it became. Only check what POSIX
        // asks for here; failing with ENOSYS made sshd and similar daemons
        // abort before dropping privileges.
        if Self::geteuid() != 0 {
            return Err(Errno(EPERM));
        }
        if size > crate::header::limits::NGROUPS_MAX as size_t {
            return Err(Errno(EINVAL));
        }
        Ok(())
    }

    fn setpgid(pid: pid_t, pgid: pid_t) -> Result<()> {
        redox_rt::sys::posix_setpgid(pid as usize, pgid as usize)?;
        Ok(())
    }

    fn setpriority(which: c_int, who: id_t, prio: c_int) -> Result<()> {
        let clamped_prio = prio.clamp(-20, 19);
        let kernel_prio = (20 + clamped_prio) as u32;

        match redox_rt::sys::posix_setpriority(which, who, kernel_prio) {
            Ok(()) => Ok(()),
            Err(e) => Err(Errno::from(e)),
        }
    }

    fn setsid() -> Result<c_int> {
        Ok(redox_rt::sys::posix_setsid()? as c_int)
    }

    fn setresgid(rgid: gid_t, egid: gid_t, sgid: gid_t) -> Result<()> {
        redox_rt::sys::posix_setresugid(
            &Resugid {
                ruid: None,
                euid: None,
                suid: None,
                rgid: cvt_uid(rgid)?,
                egid: cvt_uid(egid)?,
                sgid: cvt_uid(sgid)?,
            },
            None,
        )?;
        Ok(())
    }

    fn setresuid(ruid: uid_t, euid: uid_t, suid: uid_t) -> Result<()> {
        redox_rt::sys::posix_setresugid(
            &Resugid {
                ruid: cvt_uid(ruid)?,
                euid: cvt_uid(euid)?,
                suid: cvt_uid(suid)?,
                rgid: None,
                egid: None,
                sgid: None,
            },
            None,
        )?;
        Ok(())
    }

    unsafe fn spawn(
        program: CStr,
        fac: Option<&crate::header::spawn::posix_spawn_file_actions_t>,
        fat: Option<&crate::header::spawn::posix_spawnattr_t>,
        argv: NulTerminated<*mut c_char>,
        envp: Option<NulTerminated<*mut c_char>>,
    ) -> Result<pid_t> {
        use crate::header::spawn::Flags;
        let child = redox_rt::proc::new_child_process(&redox_rt::proc::ForkArgs::Managed)?;
        let mut cwd = path::clone_cwd().unwrap_or_default();
        let mut cwd_fd = FdGuard::open_into_upper(cwd.as_str(), syscall::O_STAT)?;
        let proc_fd = child.proc_fd.unwrap();
        let _curr_proc_fd = redox_rt::current_proc_fd(); // TODO use this variable?
        let cur_filetable_fd = RtTcb::current().thread_fd().dup_into_upper(b"filetable")?;
        let file_table = cur_filetable_fd.dup_into_upper(b"copy")?;
        // The child's table is a copy of ours as it is now; these of its
        // descriptors close on exec. The file actions below change that.
        let mut cloexec: alloc::collections::BTreeSet<usize> = redox_rt::current_filetable()
            .inner
            .lock()
            .iter()
            .filter(|&(_, flags)| {
                flags & redox_protocols::protocol::O_CLOEXEC == redox_protocols::protocol::O_CLOEXEC
            })
            .map(|(fd, _)| fd)
            .collect();

        {
            let new_file_table = child.thr_fd.dup_into_upper(b"current-filetable")?;
            new_file_table.write(&file_table.as_raw_fd().to_ne_bytes())?;
        }

        let mut args = Vec::new();
        let mut envs = Vec::new();

        for arg in argv {
            args.push(unsafe { CStr::from_ptr(*arg).to_chars() });
        }

        if let Some(envp) = envp {
            for env in envp {
                envs.push(unsafe { CStr::from_ptr(*env).to_chars() });
            }
        }

        args[0] = program.to_bytes();

        let new_file_table = child.thr_fd.dup_into_upper(b"filetable-binary")?;

        if let Some(fac) = fac {
            for action in fac {
                match action {
                    crate::header::spawn::Action::Open {
                        fd,
                        path,
                        flag,
                        mode,
                    } => {
                        let dirfd = {
                            // TODO: Cannot use cwd_fd (being an upper fd), also
                            // cannot set cwd_fd as regular fd then call to_upper later
                            FdGuard::open(cwd.as_str(), syscall::O_STAT)?
                        };
                        let src_fd = Sys::openat(
                            dirfd.as_c_fd().ok_or(Errno(EMFILE))?,
                            CStr::borrow(&path),
                            flag,
                            mode,
                        )? as usize;
                        new_file_table.call_wo(
                            &src_fd.to_ne_bytes(),
                            syscall::CallFlags::FD,
                            &[u64::try_from(fd).map_err(|_| Errno(EBADFD))?],
                        )?;
                        if flag & fcntl::O_CLOEXEC != 0 {
                            cloexec.insert(fd as usize);
                        } else {
                            cloexec.remove(&(fd as usize));
                        }
                    }
                    crate::header::spawn::Action::Close(fd) => {
                        new_file_table.call_wo(
                            &(fd as usize).to_ne_bytes(),
                            syscall::CallFlags::empty(),
                            &[syscall::flag::FileTableVerb::Close as u64],
                        )?;
                        cloexec.remove(&(fd as usize));
                    }
                    crate::header::spawn::Action::Chdir(path) => {
                        let path_str =
                            core::str::from_utf8(path.as_bytes()).map_err(|_| Errno(EINVAL))?;
                        // Relative to the working directory so far.
                        let absolute = redox_path::canonicalize_using_cwd(
                            Some(cwd.as_str()),
                            path_str,
                        )
                        .ok_or(Errno(ENOENT))?;
                        cwd = to_cwd_path(&absolute)?;
                        let fd = FdGuard::open_into_upper(cwd.as_str(), syscall::O_STAT)?;
                        cwd_fd = fd;
                    }
                    crate::header::spawn::Action::FChdir(fd) => {
                        let mut buf = CwdPath::zero_filled();
                        unsafe {
                            // SAFETY: Sys::fpath is using str::from_utf8 already
                            let res = Sys::fpath(fd, buf.as_bytes_mut())?;
                            buf.set_len(res);
                        }
                        cwd = buf;
                        let fd = FdGuard::open_into_upper(cwd.as_str(), syscall::O_STAT)?;
                        cwd_fd = fd;
                    }
                    crate::header::spawn::Action::Dup2(old, new) => {
                        new_file_table.call_wo(
                            [(old as usize).to_ne_bytes(), (new as usize).to_ne_bytes()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<u8>>()
                                .as_slice(),
                            syscall::CallFlags::empty(),
                            &[syscall::flag::FileTableVerb::Dup2 as u64],
                        )?;
                        // The new descriptor doesn't close on exec, even
                        // when it's old itself (POSIX says so for that case).
                        cloexec.remove(&(new as usize));
                    }
                }
            }
        }

        let dirfd = {
            // TODO: Cannot use cwd_fd (being an upper fd), also
            // cannot set cwd_fd as regular fd then call to_upper later
            FdGuard::open(cwd.as_str(), syscall::O_STAT)?
        };

        let executable = Sys::openat(
            dirfd.as_c_fd().ok_or(Errno(EMFILE))?,
            program,
            fcntl::O_RDONLY,
            0,
        )?;
        let executable = FdGuard::new(executable as usize).to_upper()?;
        let mut executable_stat = syscall::Stat::default();
        executable.fstat(&mut executable_stat)?;
        drop(dirfd);

        // println!(
        //     "RELIBC: spawn {:?} at {:?}",
        //     args.iter()
        //         .map(|s| str::from_utf8(s).unwrap_or("???"))
        //         .collect::<Vec<_>>()
        //         .as_slice(),
        //     cwd.as_str()
        // );

        new_file_table.call_wo(
            &new_file_table.as_raw_fd().to_ne_bytes(),
            syscall::CallFlags::FD | syscall::CallFlags::FD_CLONE,
            &[new_file_table.as_raw_fd() as u64],
        )?;

        {
            // Only descriptors the child has: the whole close fails if
            // one is missing (the executable, opened since, never is).
            let mut fds_to_close: alloc::vec::Vec<usize> = cloexec.into_iter().collect();
            fds_to_close.push(cur_filetable_fd.as_raw_fd());

            let fds_to_close_bytes: &[u8] = unsafe {
                core::slice::from_raw_parts(
                    fds_to_close.as_ptr() as *mut u8,
                    fds_to_close.len() * core::mem::size_of::<usize>(),
                )
            };

            if new_file_table
                .call_wo(
                    fds_to_close_bytes,
                    syscall::CallFlags::empty(),
                    &[syscall::FileTableVerb::Close as u64],
                )
                .is_err()
            {
                // One at a time, then, so the rest still close.
                for fd in &fds_to_close {
                    let _ = new_file_table.call_wo(
                        &fd.to_ne_bytes(),
                        syscall::CallFlags::empty(),
                        &[syscall::FileTableVerb::Close as u64],
                    );
                }
            }
        }

        new_file_table.call_wo(
            &cwd_fd.as_raw_fd().to_ne_bytes(),
            syscall::CallFlags::FD | syscall::CallFlags::FD_CLONE,
            &[cwd_fd.as_raw_fd() as u64],
        )?;

        let extra_info = redox_rt::proc::ExtraInfo {
            cwd: Some(cwd.as_bytes()),
            // Signals set to be ignored by the calling process
            // must also be ignored by the child process, except those that
            // POSIX_SPAWN_SETSIGDEF sets back to the default action.
            sigignmask: match fat {
                Some(attr)
                    if Flags::from_bits_truncate(attr.flags)
                        .contains(Flags::POSIX_SPAWN_SETSIGDEF) =>
                {
                    redox_rt::signal::get_sigignmask_to_inherit() & !attr.sigdefault
                }
                _ => redox_rt::signal::get_sigignmask_to_inherit(),
            },
            sigprocmask: if let Some(fat) = fat
                && Flags::from_bits(fat.flags)
                    .unwrap()
                    .contains(Flags::POSIX_SPAWN_SETSIGMASK)
            {
                fat.sigmask
            } else {
                redox_rt::signal::get_sigmask().unwrap()
            },
            umask: redox_rt::sys::get_umask(),
            thr_fd: child.thr_fd.as_raw_fd(),
            proc_fd: proc_fd.as_raw_fd(),
            ns_fd: redox_rt::current_namespace_fd().ok(),
            cwd_fd: Some(cwd_fd.as_raw_fd()),
            filetable_fd: Some(new_file_table.as_raw_fd()),
            same_process: false,
        };

        if let Some(attr) = fat {
            let flags = Flags::from_bits(attr.flags).ok_or(Errno(EINVAL))?;

            // The child becomes the leader of a new session (and process
            // group), as setsid() in the child would; before SETPGROUP, as
            // glibc orders them. procmgr acts on the process behind the fd.
            if flags.contains(Flags::POSIX_SPAWN_SETSID) {
                redox_rt::sys::sys_call(
                    proc_fd.as_raw_fd(),
                    syscall::CallFlags::empty(),
                    &[redox_protocols::protocol::ProcCall::Setsid as u64],
                )?;
            }

            // pgroup 0 puts the child in a new group of its own.
            if flags.contains(Flags::POSIX_SPAWN_SETPGROUP) {
                let pgroup = match attr.pgroup {
                    0 => child.pid,
                    pgroup => usize::try_from(pgroup).map_err(|_| Errno(EINVAL))?,
                };
                redox_rt::sys::posix_setpgid(child.pid, pgroup)?;
            }

            let set_schedparam = || -> Result<()> {
                if setpriority(
                    PRIO_PROCESS,
                    child.pid as id_t,
                    attr.param.sched_priority,
                ) as usize
                    != 0
                {
                    Err(Errno(ERRNO.get()))
                } else {
                    Ok(())
                }
            };
            // As sched_setscheduler: only SCHED_OTHER is available.
            let set_scheduler = || -> Result<()> {
                use crate::header::sched::{SCHED_FIFO, SCHED_OTHER, SCHED_RR};
                match attr.policy {
                    SCHED_OTHER => Ok(()),
                    SCHED_FIFO | SCHED_RR => Err(Errno(EPERM)),
                    _ => Err(Errno(EINVAL)),
                }
            };

            // scheduling paramters must be set regardless of whether the flag POSIX_SPAWN_SETSCHEDPARAM is set
            if flags.contains(Flags::POSIX_SPAWN_SETSCHEDULER) {
                set_schedparam()?;
                set_scheduler()?;
            } else if flags.contains(Flags::POSIX_SPAWN_SETSCHEDPARAM) {
                set_schedparam()?;
            }

            let parent_resugid = redox_rt::sys::posix_getresugid();

            redox_rt::sys::posix_setresugid(
                &Resugid {
                    ruid: None,
                    euid: Some(if executable_stat.st_mode as mode_t & S_ISUID == S_ISUID {
                        executable_stat.st_uid
                    } else if flags.contains(Flags::POSIX_SPAWN_RESETIDS) {
                        parent_resugid.ruid
                    } else {
                        parent_resugid.euid
                    }),
                    suid: None,
                    rgid: None,
                    egid: Some(if executable_stat.st_mode as mode_t & S_ISGID == S_ISGID {
                        executable_stat.st_gid
                    } else if flags.contains(Flags::POSIX_SPAWN_RESETIDS) {
                        parent_resugid.rgid
                    } else {
                        parent_resugid.egid
                    }),
                    sgid: None,
                },
                Some(proc_fd.as_raw_fd()),
            )?;
        }

        let program = program.to_bytes();

        if let Some(redox_rt::proc::FexecResult::Interp {
            path: interp_path,
            interp_override,
        }) = redox_rt::proc::fexec_impl(
            executable,
            &child.thr_fd,
            &proc_fd,
            program,
            args.as_slice(),
            envs.as_slice(),
            &extra_info,
            None,
        )? {
            let interp_path =
                CStr::from_bytes_with_nul(&interp_path).map_err(|_| Errno(ENOEXEC))?;
            let interp_path =
                RedoxReference::new_from_c(interp_path.to_cstr()).ok_or(Errno(ENOEXEC))?;
            let interpreter = FdGuard::open_into_upper(interp_path.as_ref(), syscall::O_RDONLY)?;

            redox_rt::proc::fexec_impl(
                interpreter,
                &child.thr_fd,
                &proc_fd,
                program,
                args.as_slice(),
                envs.as_slice(),
                &extra_info,
                Some(interp_override),
            )
            .unwrap();
        }

        let start_fd = child.thr_fd.dup_into_upper(b"start")?;
        start_fd.write(&[0])?;

        Ok(pid_t::try_from(child.pid).unwrap())
    }

    fn sethostname(name: &[u8]) -> Result<()> {
        let _siglock = tmp_disable_signals();
        // uname() reads the host name from /etc/hostname every time.
        let mut file = File::create(
            c"/etc/hostname".into(),
            fcntl::O_WRONLY | fcntl::O_CREAT | fcntl::O_TRUNC | fcntl::O_CLOEXEC,
            0o644,
        )?;
        file.write_all(name)
            .map_err(|err| Errno(err.raw_os_error().unwrap_or(EIO)))?;
        Ok(())
    }

    fn symlinkat(path1: CStr, fd: c_int, path2: CStr) -> Result<()> {
        let _siglock = tmp_disable_signals();
        let mut file = File::createat(
            fd,
            path2,
            fcntl::O_WRONLY
                | fcntl::O_CLOEXEC
                | fcntl::O_SYMLINK // create a symlink
                | fcntl::O_NOFOLLOW // do not follow symlink
                | fcntl::O_EXCL // throw EEXIST if already exist
                | fcntl::O_PATH, // do not throw ELOOP because of O_NOFOLLOW
            0o777,
        )?;

        file.write(path1.to_bytes())
            .map_err(|err| Errno(err.raw_os_error().unwrap_or(EIO)))?;

        Ok(())
    }

    fn sync() -> Result<()> {
        Ok(())
    }

    fn timer_create(clock_id: clockid_t, evp: &sigevent) -> Result<timer_t> {
        if evp.sigev_notify == SIGEV_THREAD {
            if evp.sigev_notify_function.is_none() {
                return Err(Errno(EINVAL));
            }
        } else if evp.sigev_notify == SIGEV_SIGNAL {
            // Standard signals, then the realtime ones (the numbers between
            // are reserved for relibc).
            const STD_END: i32 = SIGSYS as i32 + 1;
            const RT_MIN: i32 = SIGRTMIN as i32;
            const RT_MAX: i32 = SIGRTMAX as i32;
            match evp.sigev_signo {
                0..STD_END => {}
                RT_MIN..=RT_MAX => {}
                _ => {
                    return Err(Errno(EINVAL));
                }
            }
        }

        let path = match clock_id {
            CLOCK_REALTIME => "/scheme/time/1",
            // CPU time is checked against monotonic wake-ups
            // (timer::kernel_deadline).
            CLOCK_MONOTONIC | CLOCK_PROCESS_CPUTIME_ID => "/scheme/time/4",
            _ => return Err(Errno(EINVAL)),
        };
        let timerfd = FdGuard::open_into_upper(path, syscall::O_RDWR)?;
        let eventfd = FdGuard::new(event::queue_create(0)?).to_upper()?;

        Ok(RlctTimer::create(clock_id, evp, timerfd, eventfd))
    }

    fn timer_delete(timerid: timer_t) -> Result<()> {
        let mut timers = TIMERS.lock();
        let Some(timer_st) = timers.remove(&timerid.addr()) else {
            return Err(Errno(EINVAL));
        };
        if !timer_st.thread.is_null()
            && let Err(e) = unsafe { pthread::cancel(&*timer_st.thread.cast()) }
        {
            log::warn!("timer_delete: failed to cancel pthread: {e:?}");
        }
        Ok(())
    }

    fn timer_gettime(timerid: timer_t) -> Result<itimerspec> {
        let mut timers = TIMERS.lock();
        let Some(timer_st) = timers.get_mut(&timerid.addr()) else {
            return Err(Errno(EINVAL));
        };
        let mut now = timespec::default();
        Self::clock_gettime(timer_st.clockid, Out::from_mut(&mut now))?;
        let due = timer::ns(&timer_st.next_wake_time.it_value);
        if due == 0 {
            // disarmed
            return Ok(itimerspec::default());
        }
        let interval = timer::ns(&timer_st.next_wake_time.it_interval);
        let now = timer::ns(&now);
        // Past due, the stored time is that of an expiry the timer thread
        // has not handled yet (or, for SIGEV_NONE, never will): a periodic
        // timer is then already into a later period. Reporting 0 there made
        // getitimer() of a running 20 ms ITIMER_REAL read 0 ("disarmed")
        // in about a third of the calls.
        let remaining = if due > now {
            due - now
        } else if interval > 0 {
            interval - (now - due) % interval
        } else {
            0
        };
        Ok(itimerspec {
            it_interval: timer_st.next_wake_time.it_interval.clone(),
            it_value: timespec {
                tv_sec: (remaining / 1_000_000_000) as _,
                tv_nsec: (remaining % 1_000_000_000) as _,
            },
        })
    }

    #[expect(clippy::not_unsafe_ptr_arg_deref)]
    fn timer_settime(
        timerid: timer_t,
        flags: c_int,
        value: &itimerspec,
        ovalue: Option<Out<itimerspec>>,
    ) -> Result<()> {
        if let Some(mut ovalue) = ovalue {
            ovalue.write(Self::timer_gettime(timerid)?);
        }

        let mut timers = TIMERS.lock();
        let Some(timer_st) = timers.get_mut(&timerid.addr()) else {
            return Err(Errno(EINVAL));
        };

        if value.it_value.is_zero() {
            // Disarm. The thread ignores the wake-up already requested.
            timer_st.next_wake_time = itimerspec::default();
            timer_st.next_wake_version += 1;
            return Ok(());
        }

        timer_st.next_wake_time = {
            let mut val = value.clone();
            if flags & TIMER_ABSTIME == 0 {
                let mut now = timespec::default();
                Self::clock_gettime(timer_st.clockid, Out::from_mut(&mut now))?;
                val.it_value = timespec::add(&now, &val.it_value).ok_or(Errno(EINVAL))?;
            }
            val
        };

        event::queue_ctl(
            timer_st.eventfd.as_raw_fd(),
            timer_st.timerfd.as_raw_fd(),
            1,
            0,
        )?;

        let buf_to_write = timer::kernel_deadline(timer_st)?;
        let bytes_written = timer_st.timerfd.write(&buf_to_write)?;
        if bytes_written < mem::size_of::<timespec>() {
            return Err(Errno(EIO));
        }

        if timer_st.thread.is_null() {
            timer_st.thread = match timer_st.evp.sigev_notify {
                SIGEV_THREAD | SIGEV_SIGNAL => unsafe {
                    pthread::create(None, timer_routine, timerid)?
                },
                SIGEV_NONE => ptr::null_mut(),
                _ => {
                    return Err(Errno(EINVAL));
                }
            };
        }

        Ok(())
    }

    fn umask(mask: mode_t) -> mode_t {
        let new_effective_mask = mask & mode_t::from(MODE_PERM) & !S_ISVTX;
        (redox_rt::sys::swap_umask(new_effective_mask as u32) as mode_t) & !S_ISVTX
    }

    fn uname(mut utsname: Out<utsname>) -> Result<(), Errno> {
        let _siglock = tmp_disable_signals();
        fn gethostname(mut name: Out<[u8]>) -> io::Result<()> {
            if name.is_empty() {
                return Ok(());
            }

            let mut file = File::open(c"/etc/hostname".into(), fcntl::O_RDONLY | fcntl::O_CLOEXEC)?;

            let mut buf = [0_u8; UTSLENGTH];
            let mut read = 0;
            let limit = name.len().min(buf.len()) - 1;
            loop {
                match file.read(&mut buf[read..limit])? {
                    0 => break,
                    n => read += n,
                }
                if read == limit {
                    break;
                }
            }
            // The name is the first line: a file written by hand usually
            // ends with a newline, which is not part of the name.
            let len = buf[..read]
                .iter()
                .position(|&b| b == b'\n' || b == b'\r')
                .unwrap_or(read);
            for (i, &b) in buf[..len].iter().enumerate() {
                name.index(i).write(b);
            }
            name.index(len).write(0);
            Ok(())
        }
        out_project! {
            let utsname {
                nodename: [c_char; UTSLENGTH],
                sysname: [c_char; UTSLENGTH],
                release: [c_char; UTSLENGTH],
                machine: [c_char; UTSLENGTH],
                version: [c_char; UTSLENGTH],
                domainname: [c_char; UTSLENGTH],
            } = utsname;
        }

        match gethostname(nodename.as_slice_mut().cast_slice_to::<u8>()) {
            Ok(()) => (),
            Err(_) => return Err(Errno(EIO)),
        }

        let file_path = c"/scheme/sys/uname".into();
        let Ok(mut file) = File::open(file_path, fcntl::O_RDONLY | fcntl::O_CLOEXEC) else {
            return Err(Errno(EIO));
        };
        let mut lines = BufReader::new(&mut file).lines();

        let mut read_line = |mut dst: Out<[u8]>| {
            let Some(Ok(mut line)) = lines.next() else {
                return Err(Errno(EIO));
            };
            line.push('\0');
            let line_slice: &[u8] = line.as_bytes();
            if line_slice.len() > UTSLENGTH {
                return Err(Errno(EIO));
            }

            dst.copy_common_length_from_slice(line_slice);
            Ok(())
        };

        // The file format is currently as follows:
        // <sysname>\n e.g. "Redox"
        // <release>\n e.g. "0.9.0"
        // <machine>\n e.g. "x86_64"
        // <version>\n e.g. "<commit hash of kernel>

        // A future file format might add the domainname.

        // nodename is handled above with /etc/hostname, and the domainname is
        // currently zeroed out.

        read_line(sysname.as_slice_mut().cast_slice_to::<u8>())?;
        read_line(release.as_slice_mut().cast_slice_to::<u8>())?;
        read_line(machine.as_slice_mut().cast_slice_to::<u8>())?;
        read_line(version.as_slice_mut().cast_slice_to::<u8>())?;

        // Redox doesn't provide domainname in uname scheme
        //read_line(domainname.as_slice_mut().cast_slice_to::<u8>())?;
        domainname.as_slice_mut().zero();

        Ok(())
    }

    fn unlinkat(fd: c_int, path: CStr, flags: c_int) -> Result<()> {
        let _siglock = tmp_disable_signals();
        if (flags & !AT_REMOVEDIR) != 0 {
            return Err(Errno(EINVAL));
        }
        let parsed = RedoxStr::new_from_c(path.to_cstr()).ok_or(Errno(EINVAL))?;
        let legacy = matches!(parsed, RedoxStr::Absolute(path::RedoxPath::Legacy(..)));
        let mut target = openat2_path(fd, parsed, 0)?.to_standard();
        let flags = flags.try_into().map_err(|_| Errno(EINVAL))?;
        let mut r = redox_rt::sys::unlink(target.as_ref(), flags).map(|_| ());
        // See path::with_c_path: "C:" is a relative name unless scheme C exists.
        if legacy && matches!(r, Err(Error { errno: ENODEV })) {
            let s = path.to_cstr().to_str().map_err(|_| Errno(EINVAL))?;
            let rel = RedoxStr::Relative(redox_path::RedoxReference::new(s).ok_or(Errno(EINVAL))?);
            target = openat2_path(fd, rel, 0)?.to_standard();
            r = redox_rt::sys::unlink(target.as_ref(), flags).map(|_| ());
        }

        if matches!(r, Err(Error { errno: EXDEV })) {
            // slower path to make this work across scheme
            let target: RedoxStr<'_> = target.into();
            let (new_dfd, new_target) = path::resolve_open_to_dir(fd, &target)?;
            let mut buf = [0; redox_path::PATH_MAX];
            let target =
                path::standard_fpath(new_dfd.as_raw_fd(), &mut buf)?.join_checked(new_target);
            let r = redox_rt::sys::unlink(&target, flags).map(|_| ());
            trace_log!(
                "unlinkat ({fd}, {:?}, {:x}): [{}] {:?}",
                path,
                flags,
                &target,
                r
            );
            r?
        } else {
            trace_log!(
                "unlinkat ({fd}, {:?}, {:x}): [{}] {:?}",
                path,
                flags,
                &target,
                r
            );
            r?
        };

        Ok(())
    }

    #[expect(clippy::unnecessary_literal_unwrap, reason = "res needs refactoring")]
    fn waitpid(pid: pid_t, stat_loc: Option<Out<'_, c_int>>, options: c_int) -> Result<pid_t> {
        let res = None;
        let mut status = 0;

        // waitid() adds WNOWAIT and WAIT_NOEXITED, which procmgr takes too.
        const EXTRA: usize =
            crate::header::sys_wait::WNOWAIT as usize | crate::header::sys_wait::WAIT_NOEXITED;
        let raw = usize::try_from(options).map_err(|_| Errno(EINVAL))?;
        let extra = WaitFlags::from_bits_retain(raw & EXTRA);
        let options = WaitFlags::from_bits(raw & !EXTRA).ok_or(Errno(EINVAL))? | extra;
        // A status taken only to be dropped (below) can't be with WNOWAIT:
        // it would be found again and again.
        let forced = if extra.is_empty() {
            WaitFlags::WUNTRACED
        } else {
            WaitFlags::empty()
        };

        let inner = |status: &mut usize, flags| {
            redox_rt::sys::sys_waitpid(WaitpidTarget::from_posix_arg(pid as isize), status, flags)
        };

        // First, allow ptrace to handle waitpid
        // TODO: Handle special PIDs here (such as -1)
        let _state = ptrace::init_state();
        // TODO: Fix ptrace deadlock seen during openposixtestsuite signals tests
        // let mut sessions = state.sessions.lock();
        // if let Ok(session) = ptrace::get_session(&mut sessions, pid) {
        //     if !options.contains(WaitFlags::WNOHANG) {
        //         let mut _event = PtraceEvent::default();
        //         let _ = (&mut &session.tracer).read(&mut _event);

        //         res = Some(inner(
        //             &mut status,
        //             options | WaitFlags::WNOHANG | WaitFlags::WUNTRACED,
        //         ));
        //         if res == Some(Ok(0)) {
        //             // WNOHANG, just pretend ptrace SIGSTOP:ped this
        //             status = (redox_rt::protocol::SIGSTOP << 8) | 0x7f;
        //             assert!(wifstopped(status));
        //             assert_eq!(wstopsig(status), redox_rt::protocol::SIGSTOP);
        //             res = Some(Ok(pid as usize));
        //         }
        //     }
        // }

        // If ptrace didn't impact this waitpid, proceed *almost* as
        // normal: We still need to add WUNTRACED, but we only return
        // it if (and only if) a ptrace traceme was activated during
        // the wait.
        let res = res.unwrap_or_else(|| {
            loop {
                let res = inner(&mut status, options | forced);

                // TODO: Also handle special PIDs here
                if !wifstopped(status)
                    || options.contains(WaitFlags::WUNTRACED)
                    || ptrace::is_traceme(pid)
                {
                    break res;
                }
            }
        });

        // If stat_loc is non-null, set that and the return
        if let Some(mut stat_loc) = stat_loc {
            stat_loc.write(status as c_int);
        }

        Ok(res? as pid_t)
    }

    fn write(fd: c_int, buf: &[u8]) -> Result<usize> {
        let result = write_no_sigpipe(fd, buf);
        if matches!(result, Err(Errno(EPIPE))) {
            // POSIX: a write to a pipe or FIFO without a reader, or to a
            // stream socket no longer connected, also sends SIGPIPE to the
            // thread (by default, ending the process: `yes | head -1`).
            let _ = <Self as PalSignal>::raise(SIGPIPE as c_int);
        }
        result
    }
    fn pwrite(fd: c_int, buf: &[u8], offset: off_t) -> Result<usize> {
        unsafe {
            Ok(syscall::syscall5(
                syscall::SYS_WRITE2,
                fd as usize,
                buf.as_ptr() as usize,
                buf.len(),
                offset as usize,
                !0,
            )?)
        }
    }

    unsafe fn writev(fildes: c_int, iov: *const iovec, iovcnt: c_int) -> Result<usize> {
        let iovs = unsafe {
            slice::from_raw_parts(iov, usize::try_from(iovcnt).expect("iovcnt is positive"))
        };
        let vec = unsafe { gather(iovs) };

        Self::write(fildes, &vec)
    }

    fn verify() -> bool {
        // YIELD on Redox is 20, which is SYS_ARCH_PRCTL on Linux
        (unsafe { syscall::syscall5(syscall::number::SYS_YIELD, !0, !0, !0, !0, !0) }).is_ok()
    }

    unsafe fn exit_thread(stack_base: *mut (), stack_size: usize) -> ! {
        unsafe { redox_rt::thread::exit_this_thread(stack_base, stack_size) }
    }
}

impl Sys {
    #[expect(unused_variables, reason = "unfinished implementation")]
    fn relative_to_absolute_foffset(
        fd: usize,
        whence: c_short,
        start: off_t,
        len: off_t,
    ) -> Result<(off_t, off_t)> {
        let base = match i32::from(whence) {
            SEEK_SET => 0,
            SEEK_CUR => Self::lseek(fd as c_int, 0, SEEK_CUR)?,
            SEEK_END => {
                let mut st = stat::default();
                Self::fstat(fd as c_int, Out::from_mut(&mut st))?;
                st.st_size
            }
            _ => return Err(Errno(EINVAL)),
        };
        let start = base.checked_add(start).ok_or(Errno(EOVERFLOW))?;
        let (start, len) = if len < 0 {
            (start.checked_add(len).ok_or(Errno(EINVAL))?, -len)
        } else {
            (start, len)
        };
        if start < 0 {
            return Err(Errno(EINVAL));
        }
        // The lock's last byte must be a valid offset (the lock table
        // rejects anything past i64::MAX).
        if len > 0 && start.checked_add(len - 1).is_none() {
            return Err(Errno(EOVERFLOW));
        }
        Ok((start, len))
    }
}

/// Whether `path` ends with '/', so that it has to name a directory.
fn ends_with_slash(path: CStr) -> bool {
    path.to_bytes().last() == Some(&b'/')
}

/// Set FD_CLOFORK on `fd` (redox-rt keeps it; the kernel does not know it).
fn set_clofork(fd: c_int) -> Result<()> {
    let flags = redox_rt::sys::fcntl(fd as usize, fcntl::F_GETFD as usize, 0)?;
    redox_rt::sys::fcntl(
        fd as usize,
        fcntl::F_SETFD as usize,
        flags | redox_rt::sys::FD_CLOFORK,
    )?;
    Ok(())
}
