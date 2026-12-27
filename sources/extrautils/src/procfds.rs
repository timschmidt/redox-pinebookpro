// Open files of other processes, for lsof and fuser.
//
// The process manager lists processes at /scheme/proc/ps, a process's
// file descriptors at /scheme/proc/fds/PID, and opens descriptor N itself
// at /scheme/proc/fds/PID/N (root only). Paths come from fpath, which goes
// to the scheme daemon that owns the file: a hung daemon would hang the
// caller, so each lookup runs on a worker thread with a time limit.

#![allow(dead_code)]

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub struct Proc {
    pub pid: usize,
    pub uid: u32,
    pub name: String,
}

#[derive(Clone)]
pub struct FdInfo {
    pub fd: usize,
    pub path: String,
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub accmode: Option<i32>,
}

/// Descriptors at and above this are redox-rt's own (the upper file table).
const UPPER: usize = 1 << 40;

pub fn processes() -> io::Result<Vec<Proc>> {
    let data = fs::read_to_string("/scheme/proc/ps")?;
    let mut procs = Vec::new();
    // PID PGID PPID SID RUID RGID EUID EGID NTHRD STATUS NAME
    for line in data.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let (Ok(pid), Ok(uid)) = (fields[0].parse(), fields[6].parse()) else {
            continue;
        };
        if fields[9] == "X" {
            continue;
        }
        procs.push(Proc {
            pid,
            uid,
            name: fields[10..].join(" "),
        });
    }
    procs.sort_by_key(|p| p.pid);
    Ok(procs)
}

pub fn fds(pid: usize) -> io::Result<Vec<usize>> {
    let data = fs::read_to_string(format!("/scheme/proc/fds/{}", pid))?;
    let mut fds: Vec<usize> = data
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .filter(|&fd| fd < UPPER)
        .collect();
    fds.sort();
    Ok(fds)
}

fn lookup(pid: usize, fd: usize) -> io::Result<FdInfo> {
    let file = File::open(format!("/scheme/proc/fds/{}/{}", pid, fd))?;
    let raw = file.as_raw_fd() as usize;
    let mut buf = vec![0_u8; 4096];
    let path = match fpath(raw, &mut buf) {
        Some(n) => String::from_utf8_lossy(&buf[..n]).into_owned(),
        None => String::new(),
    };
    let (mode, dev, ino, size) = match file.metadata() {
        Ok(m) => (m.mode(), m.dev(), m.ino(), m.size()),
        Err(_) => (0, 0, 0, 0),
    };
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    Ok(FdInfo {
        fd,
        path,
        mode,
        dev,
        ino,
        size,
        accmode: if flags >= 0 {
            Some(flags & libc::O_ACCMODE)
        } else {
            None
        },
    })
}

#[cfg(target_os = "redox")]
fn fpath(fd: usize, buf: &mut [u8]) -> Option<usize> {
    libredox::call::fpath(fd, buf).ok()
}

#[cfg(not(target_os = "redox"))]
fn fpath(fd: usize, buf: &mut [u8]) -> Option<usize> {
    let p = fs::read_link(format!("/proc/self/fd/{}", fd)).ok()?;
    let s = p.to_string_lossy();
    let n = s.len().min(buf.len());
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
    Some(n)
}

/// Looks up descriptors one at a time on a worker thread. A lookup that
/// takes too long is given up (its thread is left behind) and reported as
/// Err(TimedOut).
pub struct Looker {
    tx: Option<mpsc::Sender<(usize, usize)>>,
    rx: Option<mpsc::Receiver<io::Result<FdInfo>>>,
    timeout: Duration,
}

impl Looker {
    pub fn new() -> Looker {
        Looker {
            tx: None,
            rx: None,
            timeout: Duration::from_secs(2),
        }
    }

    fn start(&mut self) {
        let (req_tx, req_rx) = mpsc::channel::<(usize, usize)>();
        let (res_tx, res_rx) = mpsc::channel();
        thread::spawn(move || {
            for (pid, fd) in req_rx {
                if res_tx.send(lookup(pid, fd)).is_err() {
                    break;
                }
            }
        });
        self.tx = Some(req_tx);
        self.rx = Some(res_rx);
    }

    pub fn get(&mut self, pid: usize, fd: usize) -> io::Result<FdInfo> {
        if self.tx.is_none() {
            self.start();
        }
        self.tx.as_ref().unwrap().send((pid, fd)).ok();
        match self.rx.as_ref().unwrap().recv_timeout(self.timeout) {
            Ok(r) => r,
            Err(_) => {
                self.tx = None;
                self.rx = None;
                Err(io::Error::new(io::ErrorKind::TimedOut, "no reply"))
            }
        }
    }
}

pub fn user_name(uid: u32) -> String {
    unsafe {
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
        }
    }
    uid.to_string()
}

pub fn file_type(mode: u32) -> &'static str {
    match mode & 0o170000 {
        0o100000 => "REG",
        0o040000 => "DIR",
        0o020000 => "CHR",
        0o060000 => "BLK",
        0o010000 => "FIFO",
        0o120000 => "LINK",
        0o140000 => "sock",
        _ => "unknown",
    }
}

/// Network sockets: (protocol, remote, local) from a netstack path such as
/// /scheme/tcp/1.2.3.4:80/10.0.0.2:51000.
pub fn socket_parts(path: &str) -> Option<(&str, &str, &str)> {
    let rest = path.strip_prefix("/scheme/")?;
    let (proto, rest) = rest.split_once('/')?;
    if proto != "tcp" && proto != "udp" {
        return None;
    }
    let (remote, local) = rest.split_once('/').unwrap_or((rest, ""));
    Some((proto, remote, local))
}

/// Puts SIGPIPE back to the default, so `lsof | head` ends quietly.
pub fn default_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
