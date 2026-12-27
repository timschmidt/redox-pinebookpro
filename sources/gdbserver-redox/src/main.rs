//! A GDB remote server for Redox on aarch64.
//!
//!     gdbserver [HOST]:PORT PROGRAM [ARG...]
//!     gdbserver --attach [HOST]:PORT PID
//!
//! It debugs the main thread of a process through procmgr's
//! `/scheme/proc/trace/PID` handles: `trace` (stops and events, memory
//! mapped from the thread's current address space), `regs/int`,
//! `regs/float` and `debug-regs`. Breakpoints are hardware breakpoints
//! (program text is a shared mapping of the file, so it is never written):
//! the CPU has six, and four watchpoints.

use std::env;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::process::exit;

// syscall::flag::PtraceFlags
const PTRACE_STOP_PRE_SYSCALL: u64 = 0x01;
const PTRACE_STOP_POST_SYSCALL: u64 = 0x02;
const PTRACE_STOP_SINGLESTEP: u64 = 0x04;
const PTRACE_STOP_SIGNAL: u64 = 0x08;
const PTRACE_STOP_BREAKPOINT: u64 = 0x10;
const PTRACE_STOP_EXIT: u64 = 0x20;
const PTRACE_STOP_MASK: u64 = 0xff;
const PTRACE_EVENT_ADDRSPACE_SWITCH: u64 = 0x200;
const PTRACE_FLAG_IGNORE: u64 = 0x1000;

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

/// syscall::IntRegisters on aarch64: x30 down to x0, then sp, pc, pstate.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct IntRegisters {
    x_rev: [usize; 31],
    sp: usize,
    pc: usize,
    pstate: usize,
}

impl IntRegisters {
    fn x(&self, i: usize) -> usize {
        self.x_rev[30 - i]
    }
    fn set_x(&mut self, i: usize, value: usize) {
        self.x_rev[30 - i] = value;
    }
}

/// syscall::FloatRegisters on aarch64
#[derive(Clone, Copy)]
#[repr(C)]
struct FloatRegisters {
    v: [u128; 32],
    fpsr: u32,
    fpcr: u32,
}

/// syscall::DebugRegisters
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct DebugRegisters {
    bvr: [usize; 16],
    bcr: [usize; 16],
    wvr: [usize; 16],
    wcr: [usize; 16],
    breakpoints: usize,
    watchpoints: usize,
}

fn as_bytes<T>(value: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts((value as *const T).cast(), std::mem::size_of::<T>()) }
}

fn as_bytes_mut<T>(value: &mut T) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut((value as *mut T).cast(), std::mem::size_of::<T>()) }
}

// GDB's signal numbers (not the host's)
const GDB_SIGINT: u8 = 2;
const GDB_SIGILL: u8 = 4;
const GDB_SIGTRAP: u8 = 5;
const GDB_SIGBUS: u8 = 10;
const GDB_SIGSEGV: u8 = 11;

/// The signal a fault (aarch64 exception class) becomes.
fn fault_signal(ec: usize) -> u8 {
    match ec {
        0x00 => GDB_SIGILL,
        0x3c => GDB_SIGTRAP,
        0x22 | 0x26 => GDB_SIGBUS,
        _ => GDB_SIGSEGV,
    }
}

const TARGET_XML: &str = include_str!("target.xml");

#[derive(Clone, Copy, PartialEq)]
enum WatchKind {
    Write,
    Read,
    Access,
}

struct Watch {
    addr: usize,
    len: usize,
    kind: WatchKind,
}

struct Inferior {
    pid: usize,
    launched: bool,
    trace: File,
    regs: File,
    float: Option<File>,
    debug: File,
    breakpoints: Vec<(usize, usize)>,
    watches: Vec<Watch>,
    hw_breakpoints: usize,
    hw_watchpoints: usize,
    exited: bool,
}

fn proc_path(pid: usize, what: &str) -> String {
    if what.is_empty() {
        format!("/scheme/proc/trace/{pid}")
    } else {
        format!("/scheme/proc/trace/{pid}/{what}")
    }
}

fn open_rw(path: &str) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

impl Inferior {
    fn open(pid: usize, launched: bool) -> io::Result<Self> {
        let trace = open_rw(&proc_path(pid, ""))?;
        let regs = open_rw(&proc_path(pid, "regs/int"))?;
        let float = open_rw(&proc_path(pid, "regs/float")).ok();
        let mut debug = open_rw(&proc_path(pid, "debug-regs"))?;
        let mut dregs = DebugRegisters::default();
        debug.read(as_bytes_mut(&mut dregs))?;
        Ok(Inferior {
            pid,
            launched,
            trace,
            regs,
            float,
            debug,
            breakpoints: Vec::new(),
            watches: Vec::new(),
            hw_breakpoints: dregs.breakpoints,
            hw_watchpoints: dregs.watchpoints,
            exited: false,
        })
    }

    fn set_flags(&mut self, flags: u64) -> io::Result<()> {
        self.trace.write_all(&flags.to_ne_bytes())
    }

    fn read_regs(&mut self) -> io::Result<IntRegisters> {
        let mut regs = IntRegisters::default();
        self.regs.read(as_bytes_mut(&mut regs))?;
        Ok(regs)
    }

    fn write_regs(&mut self, regs: &IntRegisters) -> io::Result<()> {
        self.regs.write_all(as_bytes(regs))
    }

    fn read_float(&mut self) -> Option<FloatRegisters> {
        let file = self.float.as_mut()?;
        let mut regs = FloatRegisters {
            v: [0; 32],
            fpsr: 0,
            fpcr: 0,
        };
        file.read(as_bytes_mut(&mut regs)).ok()?;
        Some(regs)
    }

    /// Loads the breakpoints and watchpoints into the thread's registers.
    fn sync_debug_regs(&mut self) -> io::Result<()> {
        let mut regs = DebugRegisters::default();
        for (i, &(addr, _)) in self.breakpoints.iter().enumerate() {
            regs.bvr[i] = addr;
            // E | BAS = 0b1111 (an A64 instruction)
            regs.bcr[i] = 1 | (0xf << 5);
        }
        for (i, watch) in self.watches.iter().enumerate() {
            let aligned = watch.addr & !7;
            let bas = ((1usize << watch.len) - 1) << (watch.addr - aligned);
            let lsc = match watch.kind {
                WatchKind::Read => 0b01,
                WatchKind::Write => 0b10,
                WatchKind::Access => 0b11,
            };
            regs.wvr[i] = aligned;
            regs.wcr[i] = 1 | (lsc << 3) | (bas << 5);
        }
        self.debug.write_all(as_bytes(&regs))
    }

    fn insert_breakpoint(&mut self, addr: usize) -> bool {
        if let Some(bp) = self.breakpoints.iter_mut().find(|bp| bp.0 == addr) {
            bp.1 += 1;
            return true;
        }
        if self.breakpoints.len() >= self.hw_breakpoints || addr % 4 != 0 {
            return false;
        }
        self.breakpoints.push((addr, 1));
        if self.sync_debug_regs().is_err() {
            self.breakpoints.pop();
            return false;
        }
        true
    }

    fn remove_breakpoint(&mut self, addr: usize) -> bool {
        let Some(i) = self.breakpoints.iter().position(|bp| bp.0 == addr) else {
            return false;
        };
        self.breakpoints[i].1 -= 1;
        if self.breakpoints[i].1 == 0 {
            self.breakpoints.remove(i);
            return self.sync_debug_regs().is_ok();
        }
        true
    }

    fn insert_watch(&mut self, addr: usize, len: usize, kind: WatchKind) -> bool {
        // One watchpoint covers bytes of one aligned doubleword.
        if len == 0 || len > 8 || (addr & 7) + len > 8 {
            return false;
        }
        if self.watches.len() >= self.hw_watchpoints {
            return false;
        }
        self.watches.push(Watch { addr, len, kind });
        if self.sync_debug_regs().is_err() {
            self.watches.pop();
            return false;
        }
        true
    }

    fn remove_watch(&mut self, addr: usize, len: usize, kind: WatchKind) -> bool {
        let Some(i) = self
            .watches
            .iter()
            .position(|w| w.addr == addr && w.len == len && w.kind == kind)
        else {
            return false;
        };
        self.watches.remove(i);
        self.sync_debug_regs().is_ok()
    }

    /// Maps the page holding `addr` and runs `f` on it at `addr`, for at
    /// most `len` bytes; returns how many bytes `f` got.
    fn with_page<R>(
        &self,
        addr: usize,
        len: usize,
        writable: bool,
        f: impl FnOnce(*mut u8, usize) -> R,
    ) -> Option<(R, usize)> {
        let page = addr & !0xfff;
        let prot = if writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                0x1000,
                prot,
                libc::MAP_SHARED,
                self.trace.as_raw_fd(),
                page as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let count = len.min(page + 0x1000 - addr);
        let result = f(unsafe { ptr.cast::<u8>().add(addr - page) }, count);
        unsafe { libc::munmap(ptr, 0x1000) };
        Some((result, count))
    }

    fn read_memory(&self, mut addr: usize, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let want = len - out.len();
            let Some((bytes, count)) = self.with_page(addr, want, false, |ptr, count| unsafe {
                std::slice::from_raw_parts(ptr, count).to_vec()
            }) else {
                break;
            };
            out.extend_from_slice(&bytes);
            addr += count;
        }
        out
    }

    fn write_memory(&self, mut addr: usize, data: &[u8]) -> bool {
        let mut done = 0;
        while done < data.len() {
            let rest = &data[done..];
            let Some(((), count)) = self.with_page(addr, rest.len(), true, |ptr, count| unsafe {
                std::ptr::copy_nonoverlapping(rest.as_ptr(), ptr, count)
            }) else {
                return false;
            };
            done += count;
            addr += count;
        }
        true
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn parse_hex(text: &str) -> Option<usize> {
    usize::from_str_radix(text, 16).ok()
}

/// The GDB remote protocol on a TCP connection.
struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    ack: bool,
}

enum Incoming {
    Packet(String),
    Interrupt,
}

impl Conn {
    fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 4096];
        let n = self.stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "gdb disconnected"));
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    fn next(&mut self) -> io::Result<Incoming> {
        loop {
            // Skip acks; 0x03 is an interrupt request.
            while let Some(&b) = self.buf.first() {
                match b {
                    b'+' | b'-' => {
                        self.buf.remove(0);
                    }
                    0x03 => {
                        self.buf.remove(0);
                        return Ok(Incoming::Interrupt);
                    }
                    b'$' => break,
                    _ => {
                        self.buf.remove(0);
                    }
                }
            }
            if let Some(hash) = self.buf.iter().position(|&b| b == b'#') {
                if self.buf.len() >= hash + 3 {
                    let body = self.buf[1..hash].to_vec();
                    let sum = std::str::from_utf8(&self.buf[hash + 1..hash + 3])
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok());
                    self.buf.drain(..hash + 3);
                    let ok = sum == Some(body.iter().fold(0u8, |a, &b| a.wrapping_add(b)));
                    if self.ack {
                        self.stream.write_all(if ok { b"+" } else { b"-" })?;
                    }
                    if !ok {
                        continue;
                    }
                    // Unescape (binary data): '}' then the byte ^ 0x20.
                    let mut data = Vec::with_capacity(body.len());
                    let mut iter = body.into_iter();
                    while let Some(b) = iter.next() {
                        if b == b'}' {
                            data.push(iter.next().unwrap_or(0) ^ 0x20);
                        } else {
                            data.push(b);
                        }
                    }
                    return Ok(Incoming::Packet(String::from_utf8_lossy(&data).into_owned()));
                }
            }
            self.fill()?;
        }
    }

    fn send(&mut self, data: &str) -> io::Result<()> {
        let sum = data.bytes().fold(0u8, |a, b| a.wrapping_add(b));
        let packet = format!("${data}#{sum:02x}");
        self.stream.write_all(packet.as_bytes())?;
        if self.ack {
            // Wait for the '+' (resend on '-').
            loop {
                while self.buf.is_empty() {
                    self.fill()?;
                }
                match self.buf[0] {
                    b'+' => {
                        self.buf.remove(0);
                        break;
                    }
                    b'-' => {
                        self.buf.remove(0);
                        self.stream.write_all(packet.as_bytes())?;
                    }
                    _ => break,
                }
            }
        }
        Ok(())
    }
}

fn log(message: &str) {
    eprintln!("gdbserver: {message}");
}

enum Stop {
    Reply(String),
    Exited(String),
}

/// What the debugged thread is doing, apart from the connection to gdb.
struct Tracee {
    inf: Inferior,
    /// Launched: the exec has happened (the first stop comes after it).
    exec_seen: bool,
    /// The signal of the fault the thread stopped at, if any.
    pending_signal: Option<u8>,
}

enum Action {
    Reply(String),
    /// The reply was sent already.
    Replied,
    /// End the session.
    Quit,
}

struct Server {
    tracee: Tracee,
    conn: Conn,
    last_stop: String,
}

impl Server {
    /// Resumes with `flags` and waits for the next stop. A 0x03 from gdb
    /// asks to stop: the thread stops at its next system call.
    fn resume(&mut self, flags: u64) -> io::Result<Stop> {
        self.tracee.inf.set_flags(flags)?;
        let mut interrupted = false;
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.tracee.inf.trace.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.conn.stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if fds[1].revents != 0 && !interrupted {
                let mut byte = [0u8; 1];
                match self.conn.stream.read(&mut byte) {
                    Ok(0) | Err(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "gdb disconnected",
                        ))
                    }
                    Ok(_) if byte[0] == 0x03 => {
                        interrupted = true;
                        self.tracee.inf.set_flags(flags | PTRACE_STOP_PRE_SYSCALL)?;
                    }
                    Ok(_) => self.conn.buf.push(byte[0]),
                }
            }
            if fds[0].revents != 0 {
                if let Some(stop) = self.tracee.read_events(interrupted, false)? {
                    return Ok(stop);
                }
            }
        }
    }
}

impl Tracee {
    /// Reads the queued events; returns the stop they end with, if any.
    /// `startup`: stop only at the first syscall stop after an exec.
    fn read_events(&mut self, interrupted: bool, startup: bool) -> io::Result<Option<Stop>> {
        let mut events = [PtraceEvent::default(); 16];
        let n = loop {
            match self.inf.trace.read(as_bytes_mut(&mut events)) {
                Ok(n) => break n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        };
        if n == 0 {
            return Ok(Some(self.exit_status()));
        }
        for event in &events[..n / std::mem::size_of::<PtraceEvent>()] {
            if event.cause & PTRACE_EVENT_ADDRSPACE_SWITCH != 0 {
                self.exec_seen = true;
                continue;
            }
            match event.cause & PTRACE_STOP_MASK {
                PTRACE_STOP_PRE_SYSCALL | PTRACE_STOP_POST_SYSCALL => {
                    if startup && !self.exec_seen {
                        self.inf.set_flags(STARTUP_FLAGS)?;
                        continue;
                    }
                    let sig = if interrupted { GDB_SIGINT } else { GDB_SIGTRAP };
                    return Ok(Some(Stop::Reply(format!("T{sig:02x}thread:01;"))));
                }
                PTRACE_STOP_SINGLESTEP => {
                    return Ok(Some(Stop::Reply(format!("T{GDB_SIGTRAP:02x}thread:01;"))));
                }
                PTRACE_STOP_BREAKPOINT => {
                    let reply = if event.a == 0x34 {
                        // A watchpoint: the address that was accessed.
                        let kind = self
                            .inf
                            .watches
                            .iter()
                            .find(|w| (w.addr & !7) == (event.c & !7))
                            .map_or(WatchKind::Write, |w| w.kind);
                        let name = match kind {
                            WatchKind::Write => "watch",
                            WatchKind::Read => "rwatch",
                            WatchKind::Access => "awatch",
                        };
                        format!("T{GDB_SIGTRAP:02x}{name}:{:x};thread:01;", event.c)
                    } else {
                        format!("T{GDB_SIGTRAP:02x}hwbreak:;thread:01;")
                    };
                    return Ok(Some(Stop::Reply(reply)));
                }
                PTRACE_STOP_SIGNAL => {
                    let sig = fault_signal(event.a);
                    self.pending_signal = Some(sig);
                    return Ok(Some(Stop::Reply(format!("T{sig:02x}thread:01;"))));
                }
                PTRACE_STOP_EXIT => return Ok(Some(self.exit_status())),
                _ => {}
            }
        }
        Ok(None)
    }

    fn exit_status(&mut self) -> Stop {
        self.inf.exited = true;
        if !self.inf.launched {
            return Stop::Exited("W00".into());
        }
        let mut status = 0;
        unsafe { libc::waitpid(self.inf.pid as libc::pid_t, &mut status, 0) };
        if libc::WIFSIGNALED(status) {
            Stop::Exited(format!("X{:02x}", host_to_gdb_signal(libc::WTERMSIG(status))))
        } else {
            Stop::Exited(format!("W{:02x}", libc::WEXITSTATUS(status)))
        }
    }
}

const STARTUP_FLAGS: u64 = PTRACE_STOP_PRE_SYSCALL
    | PTRACE_STOP_POST_SYSCALL
    | PTRACE_STOP_EXIT
    | PTRACE_EVENT_ADDRSPACE_SWITCH;
const RUN_FLAGS: u64 = PTRACE_STOP_BREAKPOINT | PTRACE_STOP_SIGNAL | PTRACE_STOP_EXIT;

fn host_to_gdb_signal(sig: i32) -> u8 {
    // Redox numbers its signals like Linux for these; GDB differs for some.
    match sig {
        libc::SIGBUS => GDB_SIGBUS,
        libc::SIGSEGV => GDB_SIGSEGV,
        libc::SIGILL => GDB_SIGILL,
        libc::SIGTRAP => GDB_SIGTRAP,
        libc::SIGINT => GDB_SIGINT,
        libc::SIGKILL => 9,
        libc::SIGTERM => 15,
        libc::SIGABRT => 6,
        other => other as u8,
    }
}

impl Server {
    fn regs_reply(&mut self) -> String {
        let Ok(regs) = self.tracee.inf.read_regs() else {
            return "E01".into();
        };
        let mut out = String::new();
        for i in 0..31 {
            out += &hex(&regs.x(i).to_le_bytes());
        }
        out += &hex(&regs.sp.to_le_bytes());
        out += &hex(&regs.pc.to_le_bytes());
        out += &hex(&(regs.pstate as u32).to_le_bytes());
        if let Some(float) = self.tracee.inf.read_float() {
            for v in float.v {
                out += &hex(&v.to_le_bytes());
            }
            out += &hex(&float.fpsr.to_le_bytes());
            out += &hex(&float.fpcr.to_le_bytes());
        }
        out
    }

    fn read_register(&mut self, n: usize) -> String {
        let Ok(regs) = self.tracee.inf.read_regs() else {
            return "E01".into();
        };
        match n {
            0..=30 => hex(&regs.x(n).to_le_bytes()),
            31 => hex(&regs.sp.to_le_bytes()),
            32 => hex(&regs.pc.to_le_bytes()),
            33 => hex(&(regs.pstate as u32).to_le_bytes()),
            34..=65 => match self.tracee.inf.read_float() {
                Some(f) => hex(&f.v[n - 34].to_le_bytes()),
                None => "E01".into(),
            },
            66 | 67 => match self.tracee.inf.read_float() {
                Some(f) => hex(&if n == 66 { f.fpsr } else { f.fpcr }.to_le_bytes()),
                None => "E01".into(),
            },
            _ => "E01".into(),
        }
    }

    fn write_register(&mut self, n: usize, bytes: &[u8]) -> String {
        let Ok(mut regs) = self.tracee.inf.read_regs() else {
            return "E01".into();
        };
        let mut word = [0u8; 8];
        let len = bytes.len().min(8);
        word[..len].copy_from_slice(&bytes[..len]);
        let value = usize::from_le_bytes(word);
        match n {
            0..=30 => regs.set_x(n, value),
            31 => regs.sp = value,
            32 => regs.pc = value,
            33 => regs.pstate = value,
            _ => return "E01".into(),
        }
        match self.tracee.inf.write_regs(&regs) {
            Ok(()) => "OK".into(),
            Err(_) => "E01".into(),
        }
    }

    fn write_all_registers(&mut self, data: &[u8]) -> String {
        if data.len() < 33 * 8 + 4 {
            return "E01".into();
        }
        let Ok(mut regs) = self.tracee.inf.read_regs() else {
            return "E01".into();
        };
        let word = |i: usize| usize::from_le_bytes(data[i * 8..i * 8 + 8].try_into().unwrap());
        for i in 0..31 {
            regs.set_x(i, word(i));
        }
        regs.sp = word(31);
        regs.pc = word(32);
        regs.pstate = u32::from_le_bytes(data[33 * 8..33 * 8 + 4].try_into().unwrap()) as usize;
        match self.tracee.inf.write_regs(&regs) {
            Ok(()) => "OK".into(),
            Err(_) => "E01".into(),
        }
    }

    fn features(&self, annex: &str, offset: usize, len: usize) -> String {
        if annex != "target.xml" {
            return "E00".into();
        }
        let data = TARGET_XML.as_bytes();
        if offset >= data.len() {
            return "l".into();
        }
        let end = (offset + len).min(data.len());
        let chunk = String::from_utf8_lossy(&data[offset..end]);
        let mut out = String::from(if end == data.len() { "l" } else { "m" });
        // Escape what the protocol reserves.
        for c in chunk.chars() {
            match c {
                '#' | '$' | '}' | '*' => {
                    out.push('}');
                    out.push(((c as u8) ^ 0x20) as char);
                }
                _ => out.push(c),
            }
        }
        out
    }

    /// Resume flags for continue/step: a pending fault is delivered when
    /// gdb passes its signal, and dropped otherwise.
    fn run_flags(&mut self, step: bool, signal: Option<u8>) -> u64 {
        let mut flags = RUN_FLAGS;
        if step {
            flags |= PTRACE_STOP_SINGLESTEP;
        }
        let pending = self.tracee.pending_signal.take();
        if pending.is_none() || signal.is_none() {
            flags |= PTRACE_FLAG_IGNORE;
        }
        flags
    }

    fn do_resume(&mut self, step: bool, signal: Option<u8>) -> io::Result<Action> {
        let flags = self.run_flags(step, signal);
        let (Stop::Reply(reply) | Stop::Exited(reply)) = self.resume(flags)?;
        self.last_stop = reply.clone();
        Ok(Action::Reply(reply))
    }

    fn handle(&mut self, packet: &str) -> io::Result<Action> {
        let reply = match packet.as_bytes().first() {
            None => String::new(),
            Some(b'?') => self.last_stop.clone(),
            Some(b'g') => self.regs_reply(),
            Some(b'G') => match unhex(&packet[1..]) {
                Some(data) => self.write_all_registers(&data),
                None => "E01".into(),
            },
            Some(b'p') => match parse_hex(&packet[1..]) {
                Some(n) => self.read_register(n),
                None => "E01".into(),
            },
            Some(b'P') => {
                let parsed = packet[1..]
                    .split_once('=')
                    .and_then(|(n, v)| Some((parse_hex(n)?, unhex(v)?)));
                match parsed {
                    Some((n, bytes)) => self.write_register(n, &bytes),
                    None => "E01".into(),
                }
            }
            Some(b'm') => {
                let parsed = packet[1..]
                    .split_once(',')
                    .and_then(|(a, l)| Some((parse_hex(a)?, parse_hex(l)?)));
                match parsed {
                    Some((addr, len)) => {
                        let data = self.tracee.inf.read_memory(addr, len.min(0x1000));
                        if data.is_empty() && len > 0 {
                            "E14".into()
                        } else {
                            hex(&data)
                        }
                    }
                    None => "E01".into(),
                }
            }
            Some(b'M') => {
                let parsed = packet[1..].split_once(':').and_then(|(head, data)| {
                    let (addr, _) = head.split_once(',')?;
                    Some((parse_hex(addr)?, unhex(data)?))
                });
                match parsed {
                    Some((addr, data)) if self.tracee.inf.write_memory(addr, &data) => "OK".into(),
                    _ => "E14".into(),
                }
            }
            Some(b'c') => return self.do_resume(false, None),
            Some(b's') => return self.do_resume(true, None),
            Some(b'C') => {
                let sig = packet[1..].split(';').next().and_then(|s| u8::from_str_radix(s, 16).ok());
                return self.do_resume(false, sig);
            }
            Some(b'S') => {
                let sig = packet[1..].split(';').next().and_then(|s| u8::from_str_radix(s, 16).ok());
                return self.do_resume(true, sig);
            }
            Some(b'Z') | Some(b'z') => {
                let insert = packet.starts_with('Z');
                let mut parts = packet[1..].split(',');
                let kind = parts.next().unwrap_or("");
                let addr = parts.next().and_then(parse_hex);
                let len = parts.next().and_then(|l| parse_hex(l.split(';').next().unwrap_or("")));
                match (kind, addr, len) {
                    ("0" | "1", Some(addr), _) => {
                        let ok = if insert {
                            self.tracee.inf.insert_breakpoint(addr)
                        } else {
                            self.tracee.inf.remove_breakpoint(addr)
                        };
                        if ok { "OK" } else { "E01" }.into()
                    }
                    ("2" | "3" | "4", Some(addr), Some(len)) => {
                        let wk = match kind {
                            "2" => WatchKind::Write,
                            "3" => WatchKind::Read,
                            _ => WatchKind::Access,
                        };
                        let ok = if insert {
                            self.tracee.inf.insert_watch(addr, len, wk)
                        } else {
                            self.tracee.inf.remove_watch(addr, len, wk)
                        };
                        if ok { "OK" } else { "E01" }.into()
                    }
                    _ => String::new(),
                }
            }
            Some(b'k') => {
                self.kill();
                return Ok(Action::Quit);
            }
            Some(b'D') => {
                self.detach();
                self.conn.send("OK")?;
                return Ok(Action::Quit);
            }
            Some(b'H') | Some(b'T') => "OK".into(),
            Some(b'v') => {
                if packet == "vCont?" {
                    "vCont;c;C;s;S".into()
                } else if let Some(actions) = packet.strip_prefix("vCont;") {
                    let action = actions.split(';').next().unwrap_or("c");
                    let action = action.split(':').next().unwrap_or("c");
                    let (cmd, sig) = action.split_at(1);
                    let sig = u8::from_str_radix(sig, 16).ok();
                    return match cmd {
                        "s" | "S" => self.do_resume(true, sig),
                        _ => self.do_resume(false, sig),
                    };
                } else if packet.starts_with("vKill") {
                    self.kill();
                    self.conn.send("OK")?;
                    return Ok(Action::Quit);
                } else {
                    String::new()
                }
            }
            Some(b'q') => {
                if packet.starts_with("qSupported") {
                    "PacketSize=4000;QStartNoAckMode+;qXfer:features:read+;hwbreak+".into()
                } else if let Some(rest) = packet.strip_prefix("qXfer:features:read:") {
                    let parsed = rest.split_once(':').and_then(|(annex, range)| {
                        let (off, len) = range.split_once(',')?;
                        Some((annex.to_string(), parse_hex(off)?, parse_hex(len)?))
                    });
                    match parsed {
                        Some((annex, off, len)) => self.features(&annex, off, len),
                        None => "E00".into(),
                    }
                } else if packet == "qAttached" {
                    if self.tracee.inf.launched { "0" } else { "1" }.into()
                } else if packet == "qC" {
                    "QC01".into()
                } else if packet == "qfThreadInfo" {
                    "m01".into()
                } else if packet == "qsThreadInfo" {
                    "l".into()
                } else if packet.starts_with("qSymbol") {
                    "OK".into()
                } else {
                    String::new()
                }
            }
            Some(b'Q') => {
                if packet == "QStartNoAckMode" {
                    self.conn.send("OK")?;
                    self.conn.ack = false;
                    return Ok(Action::Replied);
                }
                String::new()
            }
            _ => String::new(),
        };
        Ok(Action::Reply(reply))
    }

    fn kill(&mut self) {
        if !self.tracee.inf.exited {
            unsafe { libc::kill(self.tracee.inf.pid as libc::pid_t, libc::SIGKILL) };
            if self.tracee.inf.launched {
                let mut status = 0;
                unsafe { libc::waitpid(self.tracee.inf.pid as libc::pid_t, &mut status, 0) };
            }
            self.tracee.inf.exited = true;
        }
    }

    fn detach(&mut self) {
        if !self.tracee.inf.exited {
            self.tracee.inf.breakpoints.clear();
            self.tracee.inf.watches.clear();
            let _ = self.tracee.inf.sync_debug_regs();
            // No stops any more: resumes the thread; closing ends the session.
            let _ = self.tracee.inf.set_flags(PTRACE_FLAG_IGNORE);
        }
    }
}

fn usage() -> ! {
    eprintln!("usage: gdbserver [HOST]:PORT PROGRAM [ARG...]");
    eprintln!("       gdbserver --attach [HOST]:PORT PID");
    exit(1);
}

fn bind(addr: &str) -> TcpListener {
    let addr = if addr.starts_with(':') {
        format!("0.0.0.0{addr}")
    } else {
        addr.to_string()
    };
    TcpListener::bind(&addr).unwrap_or_else(|err| {
        log(&format!("cannot listen on {addr}: {err}"));
        exit(1)
    })
}

/// Starts PROGRAM stopped at its first instruction (the stop after exec).
fn launch(args: &[String]) -> io::Result<Inferior> {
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
        unsafe {
            libc::close(go[1]);
            let mut byte = 0u8;
            libc::read(go[0], (&mut byte as *mut u8).cast(), 1);
            libc::close(go[0]);
            libc::execvp(argv_ptrs[0], argv_ptrs.as_ptr());
            let err = io::Error::last_os_error();
            let _ = writeln!(io::stderr(), "gdbserver: {}: {err}", args[0]);
            libc::_exit(127);
        }
    }
    unsafe { libc::close(go[0]) };
    let inf = Inferior::open(pid as usize, true);
    let inf = match inf {
        Ok(mut inf) => {
            inf.set_flags(STARTUP_FLAGS)?;
            inf
        }
        Err(err) => {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            return Err(err);
        }
    };
    unsafe {
        libc::write(go[1], b"x".as_ptr().cast(), 1);
        libc::close(go[1]);
    }
    Ok(inf)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let (listen, attach, rest) = match args.first().map(String::as_str) {
        Some("--attach") if args.len() == 3 => (args[1].clone(), true, args[2..].to_vec()),
        Some(addr) if args.len() >= 2 && !addr.starts_with('-') => {
            (addr.to_string(), false, args[1..].to_vec())
        }
        _ => usage(),
    };

    let (inf, launched) = if attach {
        let pid = rest[0].parse::<usize>().unwrap_or_else(|_| usage());
        match Inferior::open(pid, false) {
            Ok(mut inf) => {
                // Stops at the next system call.
                if let Err(err) = inf.set_flags(PTRACE_STOP_PRE_SYSCALL | RUN_FLAGS) {
                    log(&format!("attach: {err}"));
                    exit(1);
                }
                (inf, false)
            }
            Err(err) => {
                log(&format!("cannot trace process {pid}: {err}"));
                exit(1);
            }
        }
    } else {
        match launch(&rest) {
            Ok(inf) => (inf, true),
            Err(err) => {
                log(&format!("cannot start {}: {err}", rest[0]));
                exit(1);
            }
        }
    };
    let pid = inf.pid;
    log(&format!(
        "process {pid} ({} hardware breakpoints, {} watchpoints)",
        inf.hw_breakpoints, inf.hw_watchpoints
    ));
    let mut tracee = Tracee {
        inf,
        exec_seen: !launched,
        pending_signal: None,
    };

    // The first stop (after the exec, or at the next system call) comes
    // before gdb connects, as with GNU gdbserver.
    let first = loop {
        match tracee.read_events(false, launched) {
            Ok(Some(stop)) => break stop,
            Ok(None) => continue,
            Err(err) => {
                log(&format!("waiting for the process: {err}"));
                exit(1);
            }
        }
    };
    let last_stop = match first {
        Stop::Reply(reply) => reply,
        Stop::Exited(_) => {
            log("the process exited before it stopped");
            exit(1)
        }
    };

    let listener = bind(&listen);
    log(&format!(
        "listening on {}",
        listener.local_addr().map_or(listen.clone(), |a| a.to_string())
    ));
    let (stream, peer) = match listener.accept() {
        Ok(conn) => conn,
        Err(err) => {
            log(&format!("accept: {err}"));
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            exit(1);
        }
    };
    drop(listener);
    log(&format!("gdb connected from {peer}"));
    let _ = stream.set_nodelay(true);
    let mut server = Server {
        tracee,
        conn: Conn {
            stream,
            buf: Vec::new(),
            ack: true,
        },
        last_stop,
    };

    loop {
        let packet = match server.conn.next() {
            Ok(Incoming::Packet(packet)) => packet,
            // Not running: nothing to interrupt.
            Ok(Incoming::Interrupt) => continue,
            Err(_) => {
                log("gdb disconnected");
                break;
            }
        };
        match server.handle(&packet) {
            Ok(Action::Reply(reply)) => {
                let exited = reply.starts_with('W') || reply.starts_with('X');
                if server.conn.send(&reply).is_err() {
                    break;
                }
                if exited {
                    log(&format!("process {pid} exited ({reply})"));
                    return;
                }
            }
            Ok(Action::Replied) => {}
            Ok(Action::Quit) => break,
            Err(err) => {
                log(&format!("{err}"));
                break;
            }
        }
    }
    if launched {
        server.kill();
    } else {
        server.detach();
    }
}
