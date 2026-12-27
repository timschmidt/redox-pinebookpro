//! strace for Redox: prints the system calls of a program, or of a running
//! process, with their results.
//!
//! It uses the kernel's trace sessions: procmgr's `/scheme/proc/trace/PID`
//! is a trace handle of the process's main thread. Writing PtraceFlags to it
//! says which stops to make (and resumes a stopped thread); reading it
//! returns PtraceEvents. A syscall-entry event holds the number and first
//! five arguments, a syscall-exit event the number and the result.
//!
//! Only the main thread is traced, and argument memory (paths, buffers) is
//! not read. For root, the path a successful openat opened is shown (from
//! procmgr's `fds/PID/N`).

use std::env;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::exit;

const PTRACE_STOP_PRE_SYSCALL: u64 = 0x01;
const PTRACE_STOP_POST_SYSCALL: u64 = 0x02;
const PTRACE_STOP_EXIT: u64 = 0x20;
const PTRACE_STOP_MASK: u64 = 0xff;

/// syscall::data::PtraceEvent
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct PtraceEvent {
    cause: u64,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
}

// syscall::number
const SYS_CLASS_PATH: usize = 0x1000_0000;
const SYS_CLASS_FILE: usize = 0x2000_0000;
const SYS_ARG_SLICE: usize = 0x0100_0000;
const SYS_ARG_MSLICE: usize = 0x0200_0000;
const SYS_RET_FILE: usize = 0x0010_0000;

const SYS_OPENAT_INTO: usize = SYS_CLASS_PATH | SYS_RET_FILE | 987;
const SYS_OPENAT_INTO2: usize = SYS_CLASS_PATH | SYS_RET_FILE | 986;
const SYS_CLOSE: usize = SYS_CLASS_FILE | 6;
const SYS_DUP_INTO: usize = SYS_CLASS_FILE | SYS_RET_FILE | 988;
const SYS_READ: usize = SYS_CLASS_FILE | SYS_ARG_MSLICE | 3;
const SYS_READ2: usize = SYS_CLASS_FILE | SYS_ARG_MSLICE | 35;
const SYS_WRITE: usize = SYS_CLASS_FILE | SYS_ARG_SLICE | 4;
const SYS_WRITE2: usize = SYS_CLASS_FILE | SYS_ARG_SLICE | 45;
const SYS_LSEEK: usize = SYS_CLASS_FILE | 19;
const SYS_FCHOWN: usize = SYS_CLASS_FILE | 207;
const SYS_FCNTL: usize = SYS_CLASS_FILE | 55;
const SYS_FEVENT: usize = SYS_CLASS_FILE | 927;
const SYS_CALL: usize = SYS_CLASS_FILE | SYS_ARG_SLICE | SYS_ARG_MSLICE | 0xCA11;
const SYS_FMAP: usize = SYS_CLASS_FILE | SYS_ARG_SLICE | 900;
const SYS_FUNMAP: usize = SYS_CLASS_FILE | 92;
const SYS_MREMAP: usize = 155;
const SYS_FPATH: usize = SYS_CLASS_FILE | SYS_ARG_MSLICE | 928;
const SYS_FSYNC: usize = SYS_CLASS_FILE | 118;
const SYS_CLOCK_GETTIME: usize = 265;
const SYS_FUTEX: usize = 240;
const SYS_MPROTECT: usize = 125;
const SYS_NANOSLEEP: usize = 162;
const SYS_YIELD: usize = 158;

/// Name and number of arguments shown.
fn syscall_info(nr: usize) -> (String, usize) {
    let (name, args) = match nr {
        SYS_OPENAT_INTO => ("openat_into", 5),
        SYS_OPENAT_INTO2 => ("openat", 5),
        SYS_CLOSE => ("close", 1),
        SYS_DUP_INTO => ("dup", 4),
        SYS_READ => ("read", 3),
        SYS_READ2 => ("pread", 5),
        SYS_WRITE => ("write", 3),
        SYS_WRITE2 => ("pwrite", 5),
        SYS_LSEEK => ("lseek", 3),
        SYS_FCHOWN => ("fchown", 3),
        SYS_FCNTL => ("fcntl", 3),
        SYS_FEVENT => ("fevent", 2),
        SYS_CALL => ("call", 5),
        SYS_FMAP => ("fmap", 3),
        SYS_FUNMAP => ("funmap", 2),
        SYS_MREMAP => ("mremap", 5),
        SYS_FPATH => ("fpath", 3),
        SYS_FSYNC => ("fsync", 1),
        SYS_CLOCK_GETTIME => ("clock_gettime", 2),
        SYS_FUTEX => ("futex", 5),
        SYS_MPROTECT => ("mprotect", 3),
        SYS_NANOSLEEP => ("nanosleep", 2),
        SYS_YIELD => ("sched_yield", 0),
        _ => return (format!("syscall_{nr:#x}"), 5),
    };
    (name.to_string(), args)
}

fn is_fd_syscall(nr: usize) -> bool {
    nr & SYS_CLASS_FILE == SYS_CLASS_FILE
}

/// Descriptors in the upper half of the file table (bit 62) are redox-rt's
/// own (its process and thread handles, the cached event queue): `^N`.
const UPPER_FD: usize = 1 << 62;

fn format_fd(fd: usize) -> String {
    if fd & UPPER_FD != 0 && fd < UPPER_FD << 1 {
        format!("^{}", fd & !UPPER_FD)
    } else {
        format!("{fd}")
    }
}

/// The result as strace shows it: errors as -1 ENAME (message).
fn format_result(nr: usize, ret: usize, pid: usize) -> String {
    let as_signed = ret as isize;
    if (-4095..0).contains(&as_signed) {
        let errno = -as_signed as i32;
        let err = io::Error::from_raw_os_error(errno).to_string();
        // std appends " (os error N)": the name already says which.
        let message = err.split(" (os error").next().unwrap_or(&err);
        return format!("-1 {} ({})", errno_name(errno), message);
    }
    if matches!(nr, SYS_OPENAT_INTO | SYS_OPENAT_INTO2 | SYS_DUP_INTO) {
        if let Some(path) = fd_path(pid, ret) {
            return format!("{} <{path}>", format_fd(ret));
        }
        return format_fd(ret);
    }
    if matches!(nr, SYS_FMAP | SYS_MREMAP) {
        return format!("{ret:#x}");
    }
    format!("{ret}")
}

fn errno_name(errno: i32) -> &'static str {
    match errno {
        1 => "EPERM",
        2 => "ENOENT",
        3 => "ESRCH",
        4 => "EINTR",
        5 => "EIO",
        9 => "EBADF",
        10 => "ECHILD",
        11 => "EAGAIN",
        12 => "ENOMEM",
        13 => "EACCES",
        14 => "EFAULT",
        16 => "EBUSY",
        17 => "EEXIST",
        20 => "ENOTDIR",
        21 => "EISDIR",
        22 => "EINVAL",
        25 => "ENOTTY",
        28 => "ENOSPC",
        29 => "ESPIPE",
        32 => "EPIPE",
        36 => "ENAMETOOLONG",
        38 => "ENOSYS",
        39 => "ENOTEMPTY",
        95 => "EOPNOTSUPP",
        110 => "ETIMEDOUT",
        111 => "ECONNREFUSED",
        115 => "EINPROGRESS",
        _ => "E?",
    }
}

/// The path of the tracee's descriptor `fd` (root only: procmgr's fds/PID/N).
fn fd_path(pid: usize, fd: usize) -> Option<String> {
    let file = File::open(format!("/scheme/proc/fds/{pid}/{fd}")).ok()?;
    let mut buf = [0u8; 4096];
    let len = libredox::call::fpath(file.as_raw_fd() as usize, &mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..len]).into_owned())
}

/// The tracee's memory: pages holding an argument are mapped (shared,
/// read-only) through the trace handle, which maps from the thread's
/// current address space, while the thread is stopped.
struct Memory {
    fd: libc::c_int,
}

const SHOWN_BYTES: usize = 32;

impl Memory {
    fn read(&self, addr: usize, len: usize) -> Option<Vec<u8>> {
        if len == 0 {
            return Some(Vec::new());
        }
        let page = addr & !0xfff;
        let end = addr.checked_add(len)?;
        let map_len = (end - page + 0xfff) & !0xfff;
        let map = |size: usize| unsafe {
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ,
                libc::MAP_SHARED,
                self.fd,
                page as libc::off_t,
            );
            (ptr != libc::MAP_FAILED).then_some(ptr)
        };
        // The second page may not be mapped: then only what the first holds.
        let (ptr, size) = match map(map_len) {
            Some(ptr) => (ptr, map_len),
            None => (map(0x1000)?, 0x1000),
        };
        let avail = (page + size).saturating_sub(addr).min(len);
        let bytes =
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().add(addr - page), avail) }
                .to_vec();
        unsafe { libc::munmap(ptr, size) };
        Some(bytes)
    }

    /// `"text"` as strace shows it, cut after `limit` bytes.
    fn quoted(&self, addr: usize, len: usize, limit: usize) -> Option<String> {
        let bytes = self.read(addr, len.min(limit))?;
        let mut out = String::from("\"");
        for &b in &bytes {
            match b {
                b'\n' => out.push_str("\\n"),
                b'\t' => out.push_str("\\t"),
                b'\r' => out.push_str("\\r"),
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                0x20..=0x7e => out.push(b as char),
                _ => out.push_str(&format!("\\x{b:02x}")),
            }
        }
        out.push('"');
        if len > limit {
            out.push_str("...");
        }
        Some(out)
    }
}

/// A syscall that has entered and not returned yet.
struct Pending {
    prefix: String,
    nr: usize,
    args: [usize; 5],
    shown: Vec<String>,
}

impl Pending {
    fn line(&self) -> String {
        format!("{}({})", self.prefix, self.shown.join(", "))
    }
}

struct Options {
    output: Box<dyn Write>,
    timestamps: bool,
}

fn usage() -> ! {
    eprintln!("usage: strace [-o FILE] [-t] COMMAND [ARG...]");
    eprintln!("       strace [-o FILE] [-t] -p PID");
    eprintln!();
    eprintln!("Prints the system calls of COMMAND (or of process PID) to stderr.");
    eprintln!("Only the main thread is traced; argument memory is not read.");
    exit(1);
}

fn open_trace(pid: usize) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/scheme/proc/trace/{pid}"))
}

fn set_flags(trace: &mut File, flags: u64) -> io::Result<()> {
    trace.write_all(&flags.to_ne_bytes())
}

fn timestamp() -> String {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    let day = ts.tv_sec % 86400;
    format!(
        "{:02}:{:02}:{:02}.{:06} ",
        day / 3600,
        day % 3600 / 60,
        day % 60,
        ts.tv_nsec / 1000
    )
}

/// Reads events until the tracee is gone, printing each syscall.
fn trace_loop(trace: &mut File, pid: usize, opts: &mut Options) -> io::Result<()> {
    let flags = PTRACE_STOP_PRE_SYSCALL | PTRACE_STOP_POST_SYSCALL | PTRACE_STOP_EXIT;
    let mut events = [PtraceEvent::default(); 16];
    // The syscall entered last, printed when it returns.
    let mut pending: Option<Pending> = None;
    let memory = Memory {
        fd: trace.as_raw_fd(),
    };
    loop {
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                events.as_mut_ptr().cast::<u8>(),
                std::mem::size_of_val(&events),
            )
        };
        let read = match trace.read(bytes) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let mut stopped = false;
        for event in &events[..read / std::mem::size_of::<PtraceEvent>()] {
            match event.cause & PTRACE_STOP_MASK {
                PTRACE_STOP_PRE_SYSCALL => {
                    stopped = true;
                    if let Some(p) = pending.take() {
                        writeln!(opts.output, "{} = ?", p.line())?;
                    }
                    let (name, nargs) = syscall_info(event.a);
                    let args = [event.b, event.c, event.d, event.e, event.f];
                    let mut shown: Vec<String> = args[..nargs]
                        .iter()
                        .enumerate()
                        .map(|(i, &arg)| {
                            if i == 0 && (is_fd_syscall(event.a) || event.a == SYS_OPENAT_INTO2) {
                                format_fd(arg)
                            } else if arg < 0x10000 {
                                format!("{arg}")
                            } else {
                                format!("{arg:#x}")
                            }
                        })
                        .collect();
                    let stamp = if opts.timestamps {
                        timestamp()
                    } else {
                        String::new()
                    };
                    // What the arguments point to, where it is known.
                    match event.a {
                        SYS_OPENAT_INTO | SYS_OPENAT_INTO2 => {
                            if let Some(path) = memory.quoted(args[1], args[2], 4096) {
                                shown[1] = path;
                            }
                        }
                        SYS_WRITE | SYS_WRITE2 => {
                            if let Some(data) = memory.quoted(args[1], args[2], SHOWN_BYTES) {
                                shown[1] = data;
                            }
                        }
                        _ => {}
                    }
                    pending = Some(Pending {
                        prefix: format!("{stamp}{name}"),
                        nr: event.a,
                        args,
                        shown,
                    });
                }
                PTRACE_STOP_POST_SYSCALL => {
                    stopped = true;
                    let line = match pending.take() {
                        Some(mut p) if p.nr == event.a => {
                            // read and pread: what was read.
                            let ret = event.b as isize;
                            if matches!(p.nr, SYS_READ | SYS_READ2) && ret >= 0 {
                                if let Some(data) =
                                    memory.quoted(p.args[1], ret as usize, SHOWN_BYTES)
                                {
                                    p.shown[1] = data;
                                }
                            }
                            p.line()
                        }
                        _ => format!("<... {} resumed>", syscall_info(event.a).0),
                    };
                    writeln!(opts.output, "{line} = {}", format_result(event.a, event.b, pid))?;
                }
                PTRACE_STOP_EXIT => {
                    if let Some(p) = pending.take() {
                        writeln!(opts.output, "{} = ?", p.line())?;
                    }
                    writeln!(opts.output, "+++ exited +++")?;
                }
                _ => {}
            }
        }
        opts.output.flush()?;
        if stopped {
            // Resume the thread, keeping the same stops.
            if let Err(err) = set_flags(trace, flags) {
                if err.raw_os_error() == Some(libc::ESRCH) {
                    break;
                }
                return Err(err);
            }
        }
    }
    Ok(())
}

fn run_command(args: &[String], opts: &mut Options) -> io::Result<i32> {
    let argv: Vec<CString> = args
        .iter()
        .map(|a| CString::new(a.as_bytes()).expect("argument with a NUL byte"))
        .collect();
    let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());

    let mut go = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(go.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // Child: wait until the parent has its trace handle, then exec.
        unsafe {
            libc::close(go[1]);
            let mut byte = 0u8;
            libc::read(go[0], (&mut byte as *mut u8).cast(), 1);
            libc::close(go[0]);
            libc::execvp(argv_ptrs[0], argv_ptrs.as_ptr());
            let err = io::Error::last_os_error();
            let _ = writeln!(io::stderr(), "strace: {}: {err}", args[0]);
            libc::_exit(127);
        }
    }
    unsafe { libc::close(go[0]) };
    let pid = pid as usize;

    let traced = open_trace(pid).and_then(|mut trace| {
        set_flags(
            &mut trace,
            PTRACE_STOP_PRE_SYSCALL | PTRACE_STOP_POST_SYSCALL | PTRACE_STOP_EXIT,
        )?;
        Ok(trace)
    });
    // Let the child go in any case: untraced if the handle failed.
    unsafe {
        libc::write(go[1], b"x".as_ptr().cast(), 1);
        libc::close(go[1]);
    }
    let mut trace = traced?;
    trace_loop(&mut trace, pid, opts)?;
    drop(trace);

    let mut status = 0;
    unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
    Ok(if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        writeln!(opts.output, "+++ killed by signal {} +++", libc::WTERMSIG(status))?;
        128 + libc::WTERMSIG(status)
    } else {
        0
    })
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut opts = Options {
        output: Box::new(io::stderr()),
        timestamps: false,
    };
    let mut attach = None;
    while let Some(arg) = args.first().cloned() {
        match arg.as_str() {
            "-o" if args.len() > 1 => {
                let file = File::create(&args[1]).unwrap_or_else(|err| {
                    eprintln!("strace: {}: {err}", args[1]);
                    exit(1)
                });
                opts.output = Box::new(io::BufWriter::new(file));
                args.drain(..2);
            }
            "-t" => {
                opts.timestamps = true;
                args.remove(0);
            }
            "-p" if args.len() > 1 => {
                attach = Some(args[1].parse::<usize>().unwrap_or_else(|_| usage()));
                args.drain(..2);
            }
            "-h" | "--help" => usage(),
            "--" => {
                args.remove(0);
                break;
            }
            _ if arg.starts_with('-') => usage(),
            _ => break,
        }
    }

    let result = match attach {
        Some(pid) => open_trace(pid).and_then(|mut trace| {
            set_flags(
                &mut trace,
                PTRACE_STOP_PRE_SYSCALL | PTRACE_STOP_POST_SYSCALL | PTRACE_STOP_EXIT,
            )?;
            trace_loop(&mut trace, pid, &mut opts)?;
            Ok(0)
        }),
        None if args.is_empty() => usage(),
        None => run_command(&args, &mut opts),
    };
    match result {
        Ok(code) => exit(code),
        Err(err) => {
            eprintln!("strace: {err}");
            exit(1)
        }
    }
}
