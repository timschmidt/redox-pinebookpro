// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! flock: manage file locks from shell scripts (util-linux flock(1)).
//!
//! Options are only recognized before the lock file, as in util-linux
//! (`flock [options] FILE COMMAND...`, `flock [options] FILE -c STRING`,
//! `flock [options] FD`). Exit status: the command's (128 + signal when it
//! was killed), the conflict code (default 1) when -n or -w gave up, 64 for
//! usage errors, 66 when the lock file can't be opened and 69 when the
//! command can't be run.

use clap::{crate_version, Arg, ArgAction, Command};
use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process;
use std::time::{Duration, Instant};
use uucore::error::UResult;

const ABOUT: &str = "Manage file locks from shell scripts.";
const USAGE: &str = "flock [options] <file>|<directory> <command> [<argument>...]
flock [options] <file>|<directory> -c <command>
flock [options] <file descriptor number>";

const EX_USAGE: i32 = 64;
const EX_NOINPUT: i32 = 66;
const EX_UNAVAILABLE: i32 = 69;
const EX_OSERR: i32 = 71;

const HELP: &str = "
Usage:
 flock [options] <file>|<directory> <command> [<argument>...]
 flock [options] <file>|<directory> -c <command>
 flock [options] <file descriptor number>

Manage file locks from shell scripts.

Options:
 -s, --shared             get a shared lock
 -x, --exclusive          get an exclusive lock (default)
 -u, --unlock             remove a lock
 -n, --nonblock           fail rather than wait
 -w, --timeout <secs>     wait for a limited amount of time
 -E, --conflict-exit-code <number>  exit code after conflict or timeout
 -o, --close              close file descriptor before running command
 -c, --command <command>  run a single command string through the shell
 -F, --no-fork            execute command without forking
     --fcntl              use fcntl(F_OFD_SETLK) rather than flock()
     --verbose            increase verbosity

 -h, --help               display this help
 -V, --version            display version
";

fn usage_error(msg: &str) -> ! {
    eprintln!("flock: {msg}");
    eprintln!("Try 'flock --help' for more information.");
    process::exit(EX_USAGE);
}

/// A bad operand or option value: util-linux gives no --help hint for these.
fn value_error(msg: &str) -> ! {
    eprintln!("flock: {msg}");
    process::exit(EX_USAGE);
}

struct Options {
    op: i32,
    nonblock: bool,
    timeout: Option<Duration>,
    conflict_code: i32,
    close: bool,
    no_fork: bool,
    fcntl: bool,
    verbose: bool,
}

fn parse_timeout(v: &OsStr) -> Duration {
    let s = v.to_string_lossy();
    match s.trim().parse::<f64>() {
        Ok(secs) if secs.is_finite() && secs >= 0.0 => Duration::from_secs_f64(secs),
        _ => value_error(&format!("invalid timeout value: '{s}'")),
    }
}

fn parse_exit_code(v: &OsStr) -> i32 {
    let s = v.to_string_lossy();
    match s.trim().parse::<i64>() {
        Ok(n) if (0..=255).contains(&n) => n as i32,
        Ok(_) => value_error("exit code out of range (expected 0 to 255)"),
        Err(_) => value_error(&format!("invalid exit code: '{s}'")),
    }
}

/// Parse the options in front of the lock file; return them and the index
/// of the first operand.
fn parse_options(args: &[OsString]) -> (Options, usize) {
    let mut o = Options {
        op: libc::LOCK_EX,
        nonblock: false,
        timeout: None,
        conflict_code: 1,
        close: false,
        no_fork: false,
        fcntl: false,
        verbose: false,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_bytes();
        if arg == b"--" {
            return (o, i + 1);
        }
        if let Some(long) = arg.strip_prefix(b"--") {
            let (name, inline) = match long.iter().position(|&b| b == b'=') {
                Some(eq) => (&long[..eq], Some(OsStr::from_bytes(&long[eq + 1..]))),
                None => (long, None),
            };
            let name = String::from_utf8_lossy(name).into_owned();
            let takes_value = matches!(name.as_str(), "timeout" | "wait" | "conflict-exit-code");
            let value = if takes_value {
                match inline {
                    Some(v) => Some(v.to_os_string()),
                    None => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => Some(v.clone()),
                            None => usage_error(&format!("option '--{name}' requires an argument")),
                        }
                    }
                }
            } else {
                if inline.is_some() {
                    usage_error(&format!("option '--{name}' doesn't allow an argument"));
                }
                None
            };
            match name.as_str() {
                "shared" => o.op = libc::LOCK_SH,
                "exclusive" => o.op = libc::LOCK_EX,
                "unlock" => o.op = libc::LOCK_UN,
                "nonblock" | "nb" => o.nonblock = true,
                "timeout" | "wait" => o.timeout = Some(parse_timeout(&value.unwrap())),
                "conflict-exit-code" => o.conflict_code = parse_exit_code(&value.unwrap()),
                "close" => o.close = true,
                "no-fork" => o.no_fork = true,
                "fcntl" => o.fcntl = true,
                "verbose" => o.verbose = true,
                "help" => {
                    print!("{HELP}");
                    process::exit(0);
                }
                "version" => {
                    println!("flock (uutils util-linux) {}", crate_version!());
                    process::exit(0);
                }
                _ => usage_error(&format!(
                    "unrecognized option '{}'",
                    String::from_utf8_lossy(arg)
                )),
            }
            i += 1;
            continue;
        }
        if arg.len() < 2 || arg[0] != b'-' {
            break;
        }
        let mut j = 1;
        while j < arg.len() {
            let c = arg[j];
            j += 1;
            match c {
                b's' => o.op = libc::LOCK_SH,
                b'x' | b'e' => o.op = libc::LOCK_EX,
                b'u' => o.op = libc::LOCK_UN,
                b'n' => o.nonblock = true,
                b'o' => o.close = true,
                b'F' => o.no_fork = true,
                b'h' => {
                    print!("{HELP}");
                    process::exit(0);
                }
                b'V' => {
                    println!("flock (uutils util-linux) {}", crate_version!());
                    process::exit(0);
                }
                b'w' | b'E' => {
                    let value = if j < arg.len() {
                        let v = OsStr::from_bytes(&arg[j..]).to_os_string();
                        j = arg.len();
                        v
                    } else {
                        i += 1;
                        match args.get(i) {
                            Some(v) => v.clone(),
                            None => usage_error(&format!(
                                "option requires an argument -- '{}'",
                                c as char
                            )),
                        }
                    };
                    if c == b'w' {
                        o.timeout = Some(parse_timeout(&value));
                    } else {
                        o.conflict_code = parse_exit_code(&value);
                    }
                }
                _ => usage_error(&format!("invalid option -- '{}'", c as char)),
            }
        }
        i += 1;
    }
    (o, i)
}

fn open_lock_file(path: &OsStr) -> i32 {
    let cpath = match CString::new(path.as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            eprintln!(
                "flock: cannot open lock file {}: Invalid argument",
                path.to_string_lossy()
            );
            process::exit(EX_NOINPUT);
        }
    };
    // Like util-linux: create the file if need be; directories can only be
    // opened read-only (flock() needs no write access).
    let mut fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_NOCTTY | libc::O_CREAT,
            0o666 as libc::c_uint,
        )
    };
    if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EISDIR) {
        fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NOCTTY) };
    }
    if fd < 0 {
        eprintln!(
            "flock: cannot open lock file {}: {}",
            path.to_string_lossy(),
            uucore::error::UIoError::from(io::Error::last_os_error())
        );
        process::exit(EX_NOINPUT);
    }
    fd
}

/// One lock attempt; Ok(false) when someone else holds a conflicting lock.
fn try_lock(fd: i32, op: i32, block: bool, use_fcntl: bool) -> io::Result<bool> {
    let r = if use_fcntl {
        ofd_lock(fd, op, block)
    } else {
        let op = if block { op } else { op | libc::LOCK_NB };
        unsafe { libc::flock(fd, op) }
    };
    if r == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(e) if e == libc::EWOULDBLOCK || e == libc::EAGAIN || e == libc::EACCES => Ok(false),
        _ => Err(err),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn ofd_lock(fd: i32, op: i32, block: bool) -> i32 {
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = match op {
        libc::LOCK_SH => libc::F_RDLCK,
        libc::LOCK_UN => libc::F_UNLCK,
        _ => libc::F_WRLCK,
    } as _;
    fl.l_whence = libc::SEEK_SET as _;
    let cmd = if block {
        libc::F_OFD_SETLKW
    } else {
        libc::F_OFD_SETLK
    };
    unsafe { libc::fcntl(fd, cmd, &mut fl) }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn ofd_lock(fd: i32, op: i32, block: bool) -> i32 {
    // Redox's flock() is a whole-file F_OFD_SETLK lock already.
    let op = if block { op } else { op | libc::LOCK_NB };
    unsafe { libc::flock(fd, op) }
}

/// Take the lock as asked; on conflict (with -n) or timeout, exit with the
/// conflict code.
fn acquire(fd: i32, o: &Options, name: &OsStr) {
    let start = Instant::now();
    let deadline = if o.nonblock {
        Some(Duration::ZERO)
    } else {
        o.timeout
    };
    let result = match deadline {
        None => loop {
            match try_lock(fd, o.op, true, o.fcntl) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => break other,
            }
        },
        Some(limit) => {
            let mut pause = Duration::from_millis(1);
            loop {
                match try_lock(fd, o.op, false, o.fcntl) {
                    Ok(false) if start.elapsed() < limit => {
                        let left = limit - start.elapsed();
                        std::thread::sleep(pause.min(left));
                        pause = (pause * 2).min(Duration::from_millis(50));
                    }
                    other => break other,
                }
            }
        }
    };
    match result {
        Ok(true) => {}
        Ok(false) => {
            if o.verbose {
                if o.nonblock || o.timeout == Some(Duration::ZERO) {
                    eprintln!("flock: failed to get lock");
                } else {
                    eprintln!("flock: timeout while waiting to get lock");
                }
            }
            process::exit(o.conflict_code);
        }
        Err(e) => {
            eprintln!(
                "flock: {}: {}",
                name.to_string_lossy(),
                uucore::error::UIoError::from(e)
            );
            process::exit(1);
        }
    }
    if o.verbose {
        let t = start.elapsed();
        println!(
            "flock: getting lock took {}.{:06} seconds",
            t.as_secs(),
            t.subsec_micros()
        );
    }
}

fn run(fd: i32, o: &Options, argv: Vec<OsString>) -> ! {
    if o.verbose {
        println!("flock: executing {}", argv[0].to_string_lossy());
    }
    let _ = io::stdout().flush();
    let mut cmd = process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if o.close {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let fail = |e: io::Error| -> ! {
        eprintln!(
            "flock: failed to execute {}: {}",
            argv[0].to_string_lossy(),
            uucore::error::UIoError::from(io::Error::from_raw_os_error(
                e.raw_os_error().unwrap_or(libc::ENOENT)
            ))
        );
        process::exit(if e.raw_os_error() == Some(libc::ENOMEM) {
            EX_OSERR
        } else {
            EX_UNAVAILABLE
        });
    };
    if o.no_fork {
        fail(cmd.exec());
    }
    let status = match cmd.status() {
        Ok(s) => s,
        Err(e) => fail(e),
    };
    process::exit(match (status.code(), status.signal()) {
        (Some(code), _) => code,
        (None, Some(sig)) => 128 + sig,
        _ => 1,
    });
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let args: Vec<OsString> = args.skip(1).collect();
    if args.is_empty() {
        usage_error("not enough arguments");
    }
    let (o, first) = parse_options(&args);
    let rest = &args[first..];
    if rest.is_empty() {
        value_error("requires file descriptor, file or directory");
    }
    if rest.len() >= 2 {
        let name = &rest[0];
        let argv: Vec<OsString> = if rest[1] == "-c" || rest[1] == "--command" {
            if rest.len() != 3 {
                value_error("-c requires exactly one command argument");
            }
            let shell = std::env::var_os("SHELL")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/bin/sh".into());
            vec![shell, "-c".into(), rest[2].clone()]
        } else {
            rest[1..].to_vec()
        };
        let fd = open_lock_file(name);
        acquire(fd, &o, name);
        run(fd, &o, argv);
    }
    let text = rest[0].to_string_lossy();
    let fd = match text.parse::<i32>() {
        Ok(fd) if fd >= 0 => fd,
        _ => value_error(&format!("bad file descriptor: '{text}'")),
    };
    acquire(fd, &o, &rest[0]);
    Ok(())
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(USAGE)
        .infer_long_args(true)
        .arg(
            Arg::new("shared")
                .short('s')
                .long("shared")
                .action(ArgAction::SetTrue)
                .help("get a shared lock"),
        )
        .arg(
            Arg::new("exclusive")
                .short('x')
                .long("exclusive")
                .action(ArgAction::SetTrue)
                .help("get an exclusive lock (default)"),
        )
        .arg(
            Arg::new("unlock")
                .short('u')
                .long("unlock")
                .action(ArgAction::SetTrue)
                .help("remove a lock"),
        )
        .arg(
            Arg::new("nonblock")
                .short('n')
                .long("nonblock")
                .action(ArgAction::SetTrue)
                .help("fail rather than wait"),
        )
        .arg(
            Arg::new("timeout")
                .short('w')
                .long("timeout")
                .value_name("secs")
                .help("wait for a limited amount of time"),
        )
        .arg(
            Arg::new("conflict-exit-code")
                .short('E')
                .long("conflict-exit-code")
                .value_name("number")
                .help("exit code after conflict or timeout"),
        )
        .arg(
            Arg::new("close")
                .short('o')
                .long("close")
                .action(ArgAction::SetTrue)
                .help("close file descriptor before running command"),
        )
        .arg(
            Arg::new("command")
                .short('c')
                .long("command")
                .value_name("command")
                .help("run a single command string through the shell"),
        )
        .arg(
            Arg::new("no-fork")
                .short('F')
                .long("no-fork")
                .action(ArgAction::SetTrue)
                .help("execute command without forking"),
        )
        .arg(
            Arg::new("fcntl")
                .long("fcntl")
                .action(ArgAction::SetTrue)
                .help("use fcntl(F_OFD_SETLK) rather than flock()"),
        )
        .arg(
            Arg::new("verbose")
                .long("verbose")
                .action(ArgAction::SetTrue)
                .help("increase verbosity"),
        )
}
