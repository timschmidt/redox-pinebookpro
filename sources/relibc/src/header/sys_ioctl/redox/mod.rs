use core::{fmt::Write, mem, ptr, slice};
use redox_protocols::protocol::{ProcCall, TtyCall};
use syscall::{self, flag::CallFlags};

use crate::{
    error::{Errno, Result},
    header::{
        bits_sigset_t::sigset_t,
        bits_winsize::winsize,
        errno::{EINTR, EINVAL, EIO, ENOTTY, EPERM, ESRCH},
        fcntl,
        signal::{SIG_BLOCK, SIG_IGN, SIGTTOU, sigaction},
        sys_ioctl::constants::{
            FIONBIO, SIOCATMARK, TCFLSH, TCGETS, TCSBRK, TCSETS, TCSETSF, TCSETSW, TCXONC,
            TIOCGPGRP, TIOCGPTLCK, TIOCGPTN, TIOCGSID, TIOCGWINSZ, TIOCNOTTY, TIOCPKT, TIOCSCTTY,
            TIOCSPGRP, TIOCSPTLCK, TIOCSWINSZ,
        },
        termios,
    },
    platform::{
        Pal, PalSignal, Sys,
        types::{c_int, c_ulong, c_ulonglong, c_void, pid_t},
    },
};

// TODO: Find a better way to represent whether each call is read or write
const REQ_READ: u64 = 0;
const REQ_WRITE: u64 = 1;

/// ptyd's call verb for packet mode, after `TtyCall::Winsize` (7); libredox's
/// `TtyCall` does not have it yet.
const TTY_CALL_PACKET: u64 = 8;

/// Turn packet mode (`TIOCPKT`) on or off on a pseudoterminal master.
pub(crate) fn set_packet_mode(fd: c_int, on: bool) -> Result<()> {
    let value = u32::from(on).to_ne_bytes();
    redox_rt::sys::sys_call_wo(
        fd as usize,
        &value,
        CallFlags::WRITE,
        &[TTY_CALL_PACKET, REQ_WRITE],
    )?;
    Ok(())
}

/// ptyd's call verb for the controlling-terminal state: a read gives the
/// session the terminal controls (0 for none), its foreground process group
/// and `SESSION_MASTER` for the manager side; a write of a session id and
/// flags releases the terminal from that session.
const TTY_CALL_SESSION: u64 = 9;
const SESSION_MASTER: u32 = 1;
/// Release flag: send SIGHUP and SIGCONT to the foreground process group.
const SESSION_HANGUP: u32 = 1;

struct TtyState {
    /// Session the terminal is the controlling terminal of, 0 for none.
    sid: pid_t,
    pgrp: pid_t,
    master: bool,
}

fn tty_state(fd: c_int) -> Result<TtyState> {
    let mut buf = [0u8; 12];
    redox_rt::sys::sys_call_ro(
        fd as usize,
        &mut buf,
        CallFlags::READ,
        &[TTY_CALL_SESSION, REQ_READ],
    )
    .map_err(not_a_tty)?;
    let word = |i: usize| u32::from_ne_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
    Ok(TtyState {
        sid: word(0) as pid_t,
        pgrp: word(4) as pid_t,
        master: word(8) & SESSION_MASTER != 0,
    })
}

fn release_ctty(fd: c_int, sid: pid_t, flags: u32) -> Result<()> {
    let mut buf = [0u8; 8];
    buf[..4].copy_from_slice(&(sid as u32).to_ne_bytes());
    buf[4..].copy_from_slice(&flags.to_ne_bytes());
    redox_rt::sys::sys_call_wo(
        fd as usize,
        &buf,
        CallFlags::WRITE,
        &[TTY_CALL_SESSION, REQ_WRITE],
    )
    .map_err(not_a_tty)?;
    Ok(())
}

/// The terminal state, if `fd` is the caller's controlling terminal.
fn controlling_tty(fd: c_int) -> Result<TtyState> {
    let state = tty_state(fd)?;
    if state.sid == 0 || state.sid != Sys::getsid(0)? {
        return Err(Errno(ENOTTY));
    }
    Ok(state)
}

/// A small formatting buffer: TIOCSCTTY runs between fork and exec
/// (login_tty, Command::pre_exec), where allocating is not safe.
struct StackStr {
    buf: [u8; 32],
    len: usize,
}

impl Write for StackStr {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        self.buf
            .get_mut(self.len..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// TIOCSCTTY: ptyd records the session (a "session/<sid>" handle), and
/// procmgr keeps that handle until the session leader exits, which releases
/// the terminal.
fn set_ctty(fd: c_int, arg: c_int) -> Result<()> {
    let steal = match arg {
        0 => false,
        1 => true,
        _ => return Err(Errno(EINVAL)),
    };
    let sid = Sys::getsid(0)?;
    if Sys::getpid() != sid {
        return Err(Errno(EPERM));
    }
    let state = tty_state(fd)?;
    if state.sid == sid {
        return Ok(());
    }
    // As on Linux, only root may take a terminal from another session.
    let steal = steal && Sys::geteuid() == 0;
    if state.sid != 0 && !steal {
        return Err(Errno(EPERM));
    }

    let mut path = StackStr {
        buf: [0; 32],
        len: 0,
    };
    let _ = write!(path, "session/{sid}");
    if steal {
        let _ = path.write_str("/steal");
    }
    let handle = redox_rt::sys::dup(fd as usize, &path.buf[..path.len])?;

    let sent = redox_rt::sys::dup(redox_rt::current_proc_fd().as_raw_fd(), b"proc-obj").and_then(
        |proc_obj| {
            let res = redox_rt::sys::sys_call_wo(
                proc_obj,
                &handle.to_ne_bytes(),
                CallFlags::FD | CallFlags::FD_CLONE, // on_sendfd in procmgr
                &[ProcCall::ControlTerm as u64, u64::from(steal)],
            );
            let _ = redox_rt::sys::close(proc_obj);
            res
        },
    );
    if sent.is_err() {
        // Release before closing the handle, which would hang up the session.
        let _ = release_ctty(fd, sid, 0);
    }
    let _ = redox_rt::sys::close(handle);
    sent?;
    Ok(())
}

/// tcsetpgrp's checks: `pgrp` must be a process group of the caller's
/// session, and a caller outside the foreground group gets SIGTTOU unless it
/// ignores or blocks it.
fn check_set_pgrp(state: &TtyState, pgrp: pid_t) -> Result<()> {
    if pgrp <= 0 {
        return Err(Errno(EINVAL));
    }
    match Sys::getpgid(pgrp) {
        Ok(group) if group == pgrp => {
            if Sys::getsid(pgrp).ok() != Some(state.sid) {
                return Err(Errno(EPERM));
            }
        }
        // A process in another session.
        Err(Errno(EPERM)) => return Err(Errno(EPERM)),
        // No process leads such a group, but the group outlives its leader
        // while other members are left.
        _ => {
            if Sys::kill(-pgrp, 0) == Err(Errno(ESRCH)) {
                return Err(Errno(EPERM));
            }
        }
    }

    let own = Sys::getpgid(0)?;
    if own == state.pgrp {
        return Ok(());
    }
    let bit: sigset_t = 1 << (SIGTTOU - 1);
    let mut mask: sigset_t = 0;
    Sys::sigprocmask(SIG_BLOCK, None, Some(&mut mask))?;
    let mut action: sigaction = unsafe { mem::zeroed() };
    Sys::sigaction(SIGTTOU as c_int, None, Some(&mut action))?;
    if mask & bit != 0 || action.sa_handler.map_or(0, |f| f as usize) == SIG_IGN {
        return Ok(());
    }
    // An orphaned group is not stopped: EIO. Only the parent is looked at: a
    // parent in another group of this session keeps the group from being
    // orphaned.
    let ppid = Sys::getppid();
    let parent_in_session = Sys::getsid(ppid).ok() == Some(state.sid);
    if !parent_in_session || Sys::getpgid(ppid).ok() == Some(own) {
        return Err(Errno(EIO));
    }
    let _ = Sys::kill(-own, SIGTTOU as c_int);
    Err(Errno(EINTR))
}

mod drm;

// TODO: some of the structs passed as T have padding bytes, so casting to a byte slice is UB

/// A file whose scheme has no terminal calls (a regular file, a pipe, a
/// socket) is not a terminal: ENOTTY, as POSIX says for terminal ioctls
/// (callers such as CPython's os.get_terminal_size check for it).
fn not_a_tty(err: syscall::Error) -> syscall::Error {
    match err.errno {
        syscall::EOPNOTSUPP | syscall::ENOSYS => syscall::Error::new(syscall::ENOTTY),
        _ => err,
    }
}

fn sys_call_read<T>(fd: c_int, verb: TtyCall, t: &mut T) -> syscall::Result<usize> {
    let size = mem::size_of::<T>();

    let payload =
        unsafe { slice::from_raw_parts_mut(core::ptr::from_mut::<T>(t).cast::<u8>(), size) };

    let bytes = redox_rt::sys::sys_call_ro(
        fd as usize,
        payload,
        CallFlags::READ,
        &[verb as u64, REQ_READ],
    )
    .map_err(not_a_tty)?;

    Ok(bytes / size)
}

// FIXME: unsound
fn sys_call_write<T>(fd: c_int, verb: TtyCall, t: &T) -> Result<usize> {
    let size = mem::size_of::<T>();

    let payload = unsafe { slice::from_raw_parts(core::ptr::from_ref::<T>(t).cast::<u8>(), size) };

    let bytes = redox_rt::sys::sys_call_wo(
        fd as usize,
        payload,
        CallFlags::WRITE,
        &[verb as u64, REQ_WRITE],
    )
    .map_err(not_a_tty)?;

    Ok(bytes / size)
}

#[derive(Debug)]
enum IoctlBuffer {
    None,
    Read(*mut c_void, usize),    // read (write to userspace)
    Write(*const c_void, usize), // write (read from userspace)
    ReadWrite(*mut c_void, usize),
}

impl IoctlBuffer {
    unsafe fn read<T>(&self) -> Result<T> {
        let (ptr, size) = match *self {
            Self::Write(ptr, size) => (ptr, size),
            Self::ReadWrite(ptr, size) => (ptr.cast_const(), size),
            _ => {
                return Err(Errno(EINVAL));
            }
        };
        if size == mem::size_of::<T>() {
            let value = unsafe { ptr::read(ptr.cast::<T>()) };
            Ok(value)
        } else {
            Err(Errno(EINVAL))
        }
    }

    unsafe fn write<T>(&mut self, value: T) -> Result<()> {
        let (Self::Read(ptr, size) | Self::ReadWrite(ptr, size)) = *self else {
            return Err(Errno(EINVAL));
        };
        if size == mem::size_of::<T>() {
            unsafe { ptr::write(ptr.cast::<T>(), value) };
            Ok(())
        } else {
            Err(Errno(EINVAL))
        }
    }
}

pub unsafe fn ioctl_inner(fd: c_int, request: c_ulong, out: *mut c_void) -> Result<c_int> {
    match request {
        FIONBIO => {
            let mut flags = Sys::fcntl(fd, fcntl::F_GETFL, 0)?;
            flags = if unsafe { *out.cast::<c_int>() } == 0 {
                flags & !fcntl::O_NONBLOCK
            } else {
                flags | fcntl::O_NONBLOCK
            };
            Sys::fcntl(fd, fcntl::F_SETFL, flags as c_ulonglong)?;
        }
        // tcgetattr()
        TCGETS => {
            let termios = unsafe { &mut *out.cast::<termios::termios>() };
            sys_call_read(fd, TtyCall::Termios, termios)?;
        }
        // TODO: give these different behaviors
        TCSETS | TCSETSW | TCSETSF => {
            let termios = unsafe { &*(out as *const termios::termios) };
            sys_call_write(fd, TtyCall::Termios, termios)?;
        }
        // tcflush()
        TCFLSH => {
            let queue = out as c_int;
            sys_call_write(fd, TtyCall::Flush, &queue)?;
        }
        // tcsendbreak() and tcdrain()
        TCSBRK => {
            // tcsendbreak == ioctl(TCSBRK, 0)
            // tcdrain == ioctl(TCSBRK, <nonzero>)
            let duration = out as c_int;
            sys_call_write(fd, TtyCall::SendBreak, &duration)?;
        }
        // tcflow()
        TCXONC => {
            let arg = out as c_int;
            sys_call_write(fd, TtyCall::Flow, &arg)?;
        }
        TIOCSCTTY => set_ctty(fd, out as c_int)?,
        TIOCNOTTY => {
            let state = controlling_tty(fd)?;
            // The session leader gives the terminal up for its session. Other
            // processes have no terminal of their own to drop.
            if Sys::getpid() == state.sid {
                release_ctty(fd, state.sid, SESSION_HANGUP)?;
            }
        }
        // tcgetpgrp(): the manager side may ask for any session.
        TIOCGPGRP => {
            let state = tty_state(fd)?;
            if !state.master && (state.sid == 0 || state.sid != Sys::getsid(0)?) {
                return Err(Errno(ENOTTY));
            }
            unsafe { *out.cast::<pid_t>() = state.pgrp };
        }
        // tcgetsid()
        TIOCGSID => {
            let state = tty_state(fd)?;
            if state.sid == 0 || (!state.master && state.sid != Sys::getsid(0)?) {
                return Err(Errno(ENOTTY));
            }
            unsafe { *out.cast::<pid_t>() = state.sid };
        }
        // tcsetpgrp()
        TIOCSPGRP => {
            let pgrp = unsafe { *(out as *const pid_t) };
            let state = controlling_tty(fd)?;
            check_set_pgrp(&state, pgrp)?;
            sys_call_write(fd, TtyCall::Pgrp, &pgrp)?;
        }
        // tcgetwinsize()
        TIOCGWINSZ => {
            let winsize = unsafe { &mut *out.cast::<winsize>() };
            sys_call_read(fd, TtyCall::Winsize, winsize)?;
        }
        // tcsetwinsize()
        TIOCSWINSZ => {
            let winsize = unsafe { &*(out as *const winsize) };
            sys_call_write(fd, TtyCall::Winsize, winsize)?;
        }
        TIOCGPTLCK => {
            let lock = unsafe { &mut *out.cast::<c_int>() };
            sys_call_read(fd, TtyCall::PtLock, lock)?;
        }
        TIOCSPTLCK => {
            let lock = unsafe { *(out as *const c_int) };
            sys_call_write(fd, TtyCall::PtLock, &lock)?;
        }
        TIOCPKT => {
            let on = unsafe { *(out as *const c_int) } != 0;
            set_packet_mode(fd, on)?;
        }
        TIOCGPTN => {
            let name = unsafe { &mut *out.cast::<c_int>() };
            sys_call_read(fd, TtyCall::PtsName, name)?;
        }
        SIOCATMARK => {
            todo_skip!(0, "ioctl SIOCATMARK");
        }
        _ => {
            // See https://docs.kernel.org/userspace-api/ioctl/ioctl-decoding.html for details
            let dir = (request >> 30) & 0b11;
            let size = ((request >> 16) & 0x3FFF) as usize;
            let name = (((request >> 8) & 0xFF) as u8) as char;
            let func = (request & 0xFF) as u8;
            match name {
                'd' => {
                    let buf = match dir {
                        0b10 => IoctlBuffer::Read(out, size),
                        0b01 => IoctlBuffer::Write(out, size),
                        0b11 => IoctlBuffer::ReadWrite(out, size),
                        _ => IoctlBuffer::None,
                    };
                    return unsafe { drm::ioctl(fd, func, buf) };
                }
                _ => {
                    return Err(Errno(EINVAL));
                }
            }
        }
    }
    Ok(0)
}
