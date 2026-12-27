// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! script: runs a shell (or a command) on a new pseudo-terminal and copies
//! everything it prints to the terminal and to a file (the typescript).

use clap::{crate_version, Arg, ArgAction, Command};
#[cfg(unix)]
use uucore::error::{FromIo, USimpleError};
use uucore::{error::UResult, format_usage};

const ABOUT: &str = "Make a typescript of a terminal session.";
const USAGE: &str = "{} [options] [file]";

mod options {
    pub const FILE: &str = "file";
    pub const APPEND: &str = "append";
    pub const COMMAND: &str = "command";
    pub const RETURN: &str = "return";
    pub const FLUSH: &str = "flush";
    pub const QUIET: &str = "quiet";
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{self, ExitStatus, Stdio};
    use std::time::Duration;

    /// The terminal settings of standard input, put back when dropped.
    pub struct RawMode(libc::termios);

    impl RawMode {
        /// Switches standard input to raw mode (keys go to the session
        /// unchanged, ^C included), if it is a terminal.
        pub fn enable() -> Option<Self> {
            // SAFETY: termios is plain data, filled in by tcgetattr.
            unsafe {
                if libc::isatty(0) != 1 {
                    return None;
                }
                let mut saved: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut saved) != 0 {
                    return None;
                }
                let mut raw = saved;
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(0, libc::TCSANOW, &raw);
                Some(Self(saved))
            }
        }
    }

    impl Drop for RawMode {
        fn drop(&mut self) {
            // SAFETY: restores the settings tcgetattr returned.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
        }
    }

    /// The window size of standard input, if it is a terminal.
    pub fn window_size() -> Option<libc::winsize> {
        // SAFETY: winsize is plain data, filled in by the ioctl.
        unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            #[allow(clippy::useless_conversion)]
            let ok = libc::ioctl(0, libc::TIOCGWINSZ.into(), &mut size) == 0;
            (ok && size.ws_col > 0).then_some(size)
        }
    }

    /// The name of standard input's terminal.
    pub fn terminal_name() -> Option<String> {
        // SAFETY: ttyname returns a C string or null.
        unsafe {
            let name = libc::ttyname(0);
            (!name.is_null()).then(|| {
                std::ffi::CStr::from_ptr(name)
                    .to_string_lossy()
                    .into_owned()
            })
        }
    }

    /// A new pseudo-terminal (master, slave) of the given size.
    pub fn open_pty(size: Option<libc::winsize>) -> io::Result<(OwnedFd, OwnedFd)> {
        let (mut master, mut slave) = (-1, -1);
        let size_ptr = size.as_ref().map_or(std::ptr::null(), |s| s as *const _);
        // SAFETY: openpty writes the two descriptors; the name is not asked for.
        let res = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                size_ptr as _,
            )
        };
        if res != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors were just opened and are owned here.
        unsafe { Ok((OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))) }
    }

    /// Starts `shell` (with `-c command`) in a new session on the slave
    /// side, which becomes its controlling terminal.
    pub fn spawn(
        shell: &str,
        command: Option<&str>,
        slave: &OwnedFd,
    ) -> io::Result<process::Child> {
        let mut cmd = process::Command::new(shell);
        if let Some(command) = command {
            cmd.arg("-c").arg(command);
        }
        cmd.stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave.try_clone()?));
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                #[allow(clippy::useless_conversion)]
                libc::ioctl(0, libc::TIOCSCTTY.into(), 0);
                Ok(())
            });
        }
        cmd.spawn()
    }

    /// Whether `fd` has data to read within `timeout_ms`.
    fn readable(fd: RawFd, timeout_ms: i32) -> io::Result<bool> {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut pfd, 1, timeout_ms) } {
            n if n > 0 => Ok(true),
            0 => Ok(false),
            _ => {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    Ok(false)
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Copies standard input to the session, in the background.
    pub fn forward_input(master: &OwnedFd) -> io::Result<()> {
        let mut to_session = File::from(master.try_clone()?);
        std::thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if to_session.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });
        Ok(())
    }

    /// The output in what a read of the master side returned. Redox's ptyd
    /// works in packet mode (as Linux's TIOCPKT): each read starts with a
    /// flag byte, 0 before output and other values for flow control events,
    /// which carry no output.
    fn session_data(read: &[u8]) -> &[u8] {
        if cfg!(target_os = "redox") {
            match read.split_first() {
                Some((0, data)) => data,
                _ => &[],
            }
        } else {
            read
        }
    }

    /// Copies the session's output to standard output and `log` until the
    /// session ends; returns how it ended.
    pub fn copy_output(
        master: OwnedFd,
        child: &mut process::Child,
        log: &mut File,
    ) -> io::Result<ExitStatus> {
        let fd = master.as_raw_fd();
        let mut from_session = File::from(master);
        let mut stdout = io::stdout().lock();
        let mut buf = [0u8; 4096];
        let mut copy = |from: &mut File| -> io::Result<bool> {
            match from.read(&mut buf) {
                Ok(0) => Ok(false),
                Ok(n) => {
                    let data = session_data(&buf[..n]);
                    stdout.write_all(data)?;
                    stdout.flush()?;
                    log.write_all(data)?;
                    Ok(true)
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(true),
                // EIO: the slave side is closed.
                Err(_) => Ok(false),
            }
        };
        loop {
            match readable(fd, 100) {
                Ok(true) => {
                    if !copy(&mut from_session)? {
                        break;
                    }
                }
                Ok(false) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
            if child.try_wait()?.is_some() {
                // What the session printed last.
                while readable(fd, 0).unwrap_or(false) && copy(&mut from_session)? {}
                break;
            }
        }
        child.wait()
    }

    /// The exit code of the session for -e, signals as 128 + n.
    pub fn exit_code(status: ExitStatus) -> i32 {
        status
            .code()
            .or_else(|| status.signal().map(|s| 128 + s))
            .unwrap_or(1)
    }
}

#[cfg(unix)]
#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    use std::fs::OpenOptions;
    use std::io::Write;

    let matches = uu_app().try_get_matches_from(args)?;
    let path = matches
        .get_one::<String>(options::FILE)
        .map_or("typescript", String::as_str);
    let command = matches
        .get_one::<String>(options::COMMAND)
        .map(String::as_str);
    let quiet = matches.get_flag(options::QUIET);

    let mut log = OpenOptions::new()
        .create(true)
        .write(true)
        .append(matches.get_flag(options::APPEND))
        .truncate(!matches.get_flag(options::APPEND))
        .open(path)
        .map_err_context(|| format!("cannot open {path}"))?;

    let size = unix::window_size();
    let now = || chrono::Local::now().format("%Y-%m-%d %H:%M:%S%:z");
    let mut info = Vec::new();
    if let Some(command) = command {
        info.push(format!("COMMAND=\"{command}\""));
    }
    if let Ok(term) = std::env::var("TERM") {
        info.push(format!("TERM=\"{term}\""));
    }
    if let Some(tty) = unix::terminal_name() {
        info.push(format!("TTY=\"{tty}\""));
    }
    if let Some(size) = size {
        info.push(format!(
            "COLUMNS=\"{}\" LINES=\"{}\"",
            size.ws_col, size.ws_row
        ));
    }
    writeln!(log, "Script started on {} [{}]", now(), info.join(" "))?;

    let (master, slave) = unix::open_pty(size)
        .map_err(|e| USimpleError::new(1, format!("cannot open a pseudo-terminal: {e}")))?;
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string());
    let mut child = unix::spawn(&shell, command, &slave)
        .map_err_context(|| format!("failed to execute {shell}"))?;
    drop(slave);

    if !quiet {
        println!("Script started, output log file is '{path}'.");
    }
    let status = {
        let _raw = unix::RawMode::enable();
        unix::forward_input(&master)?;
        unix::copy_output(master, &mut child, &mut log)?
    };
    let code = unix::exit_code(status);
    writeln!(
        log,
        "\nScript done on {} [COMMAND_EXIT_CODE=\"{code}\"]",
        now()
    )?;
    if !quiet {
        println!("Script done.");
    }
    if matches.get_flag(options::RETURN) {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(not(unix))]
#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let _ = uu_app().try_get_matches_from(args)?;
    Err(uucore::error::USimpleError::new(
        1,
        "script is only supported on Unix",
    ))
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(format_usage(USAGE))
        .infer_long_args(true)
        .arg(
            Arg::new(options::APPEND)
                .short('a')
                .long(options::APPEND)
                .help("append to the log file")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new(options::COMMAND)
                .short('c')
                .long(options::COMMAND)
                .value_name("command")
                .help("run the command rather than an interactive shell"),
        )
        .arg(
            Arg::new(options::RETURN)
                .short('e')
                .long(options::RETURN)
                .help("return the exit code of the child process")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new(options::FLUSH)
                .short('f')
                .long(options::FLUSH)
                .help("run flush after each write (the log is never buffered)")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new(options::QUIET)
                .short('q')
                .long(options::QUIET)
                .help("be quiet")
                .action(ArgAction::SetTrue),
        )
        .arg(Arg::new(options::FILE).value_name("file").index(1))
}
