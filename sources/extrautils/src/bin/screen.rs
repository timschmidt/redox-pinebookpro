// screen: a terminal multiplexer with detachable sessions.
//
// A session is a server process holding the windows (each a shell on a
// pseudo-terminal, emulated by a vt100 parser) and listening on a Unix
// socket in /tmp/screens/S-USER/PID.NAME. Clients put the terminal in raw
// mode, send keys and the window size, and print what the server sends:
// the difference between the screen the client last showed and the active
// window's screen, so switching windows and re-attaching redraw exactly.
//
// Keys after the command character Ctrl-a: c new window, n/space next,
// p/backspace previous, 0-9 select, Ctrl-a last window, a literal Ctrl-a,
// d detach, k kill window, w or " window list, \ quit, ? help.

extern crate libc;
extern crate vt100;

use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: screen [-S NAME] [COMMAND [ARGS]]
       screen -r [-d] [SESSION]    resume a detached session (-d: detach it elsewhere first)
       screen -x [SESSION]         attach to a session that is attached elsewhere too
       screen -d [SESSION]         detach a session
       screen -dm [-S NAME] [COMMAND]  start a session detached
       screen -ls | -list          list sessions; -wipe removes dead ones
       screen [-S SESSION] -X quit end a session
Keys: Ctrl-a then c new window, n next, p previous, 0-9 select, Ctrl-a last,
      a send Ctrl-a, d detach, k kill window, w window list, \\ quit, ? help";

// Messages: one type byte, a 4-byte little-endian length, the payload.
const M_ATTACH: u8 = b'A'; // client: rows u16, cols u16, flags u8 (1 = detach others)
const M_INPUT: u8 = b'I'; // client: keys
const M_SIZE: u8 = b'W'; // client: rows u16, cols u16
const M_DETACH: u8 = b'D'; // client: detach the attached clients
const M_QUIT: u8 = b'Q'; // client: end the session
const M_STATUS: u8 = b'S'; // client: query; server: attached count u32
const M_OUTPUT: u8 = b'O'; // server: terminal output
const M_EXIT: u8 = b'X'; // server: client is done; payload = message

fn send(stream: &mut UnixStream, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut msg = Vec::with_capacity(5 + payload.len());
    msg.push(kind);
    msg.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    msg.extend_from_slice(payload);
    stream.write_all(&msg)
}

fn recv(stream: &mut UnixStream) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    stream.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 1 << 24 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad message"));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

fn size_payload(rows: u16, cols: u16) -> Vec<u8> {
    let mut p = rows.to_le_bytes().to_vec();
    p.extend_from_slice(&cols.to_le_bytes());
    p
}

fn parse_size(p: &[u8]) -> Option<(u16, u16)> {
    if p.len() < 4 {
        return None;
    }
    let rows = u16::from_le_bytes([p[0], p[1]]);
    let cols = u16::from_le_bytes([p[2], p[3]]);
    if rows == 0 || cols == 0 {
        None
    } else {
        Some((rows, cols))
    }
}

fn user_name() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::geteuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
        }
        libc::geteuid().to_string()
    }
}

fn host_name() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    let n = buf.iter().position(|&b| b == 0).unwrap_or(0);
    if ok && n > 0 {
        String::from_utf8_lossy(&buf[..n]).into_owned()
    } else {
        "localhost".to_string()
    }
}

fn socket_dir() -> PathBuf {
    let base = env::var_os("SCREENDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/screens"));
    base.join(format!("S-{}", user_name()))
}

fn ensure_socket_dir() -> io::Result<PathBuf> {
    let dir = socket_dir();
    if let Some(parent) = dir.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
            let _ =
                fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o1777));
        }
    }
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }
    let _ = fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    Ok(dir)
}

fn terminal_size() -> (u16, u16) {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(0, libc::TIOCGWINSZ as _, &mut ws) == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
            return (ws.ws_row, ws.ws_col);
        }
    }
    let rows = env::var("LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    let cols = env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(80);
    (rows, cols)
}

// ---------------------------------------------------------------- server

struct Window {
    number: usize,
    title: String,
    master: File,
    child: Child,
    parser: vt100::Parser,
    bell: bool,
}

struct Client {
    stream: UnixStream,
    attached: bool,
    prefix: bool,
}

struct Server {
    path: PathBuf,
    windows: Vec<Window>,
    active: usize,
    last: Option<usize>,
    clients: Vec<Client>,
    rows: u16,
    cols: u16,
    displayed: Option<vt100::Screen>,
    message_until: Option<Instant>,
}

/// The output in what a read of the master side returned: Redox's ptyd
/// starts each read with a packet-mode flag byte (0 before output).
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

fn set_pty_size(fd: RawFd, rows: u16, cols: u16) {
    unsafe {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws);
    }
}

impl Server {
    fn open_window(&mut self, command: &[String]) -> io::Result<()> {
        let (mut master, mut slave) = (-1, -1);
        let ws = libc::winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let res = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &ws as *const _ as _,
            )
        };
        if res != 0 {
            return Err(io::Error::last_os_error());
        }
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        let number = (0..)
            .find(|n| !self.windows.iter().any(|w| w.number == *n))
            .unwrap();
        let shell = env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let (program, args): (String, Vec<String>) = if command.is_empty() {
            (shell, Vec::new())
        } else {
            (command[0].clone(), command[1..].to_vec())
        };
        let title = Path::new(&program)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.clone());
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .env("STY", self.path.file_name().unwrap_or_default())
            .env("WINDOW", number.to_string())
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        let window = Window {
            number,
            title,
            master,
            child,
            parser: vt100::Parser::new(self.rows, self.cols, 0),
            bell: false,
        };
        self.windows.push(window);
        self.windows.sort_by_key(|w| w.number);
        let idx = self
            .windows
            .iter()
            .position(|w| w.number == number)
            .unwrap();
        self.select(idx);
        Ok(())
    }

    fn select(&mut self, idx: usize) {
        if idx >= self.windows.len() {
            return;
        }
        if idx != self.active {
            self.last = self.windows.get(self.active).map(|w| w.number);
        }
        self.active = idx;
        self.windows[idx].bell = false;
        self.redraw();
    }

    fn select_number(&mut self, number: usize) {
        match self.windows.iter().position(|w| w.number == number) {
            Some(idx) => self.select(idx),
            None => self.message(&format!("Window {} does not exist", number)),
        }
    }

    fn broadcast(&mut self, data: &[u8]) {
        let mut dead = Vec::new();
        for (i, c) in self.clients.iter_mut().enumerate() {
            if c.attached && send(&mut c.stream, M_OUTPUT, data).is_err() {
                dead.push(i);
            }
        }
        for i in dead.into_iter().rev() {
            self.clients.remove(i);
        }
    }

    fn attached(&self) -> usize {
        self.clients.iter().filter(|c| c.attached).count()
    }

    /// Clears the clients' terminals and draws the active window.
    fn redraw(&mut self) {
        self.message_until = None;
        let Some(w) = self.windows.get(self.active) else {
            return;
        };
        let screen = w.parser.screen().clone();
        let mut out = b"\x1b[?1049l\x1b[0m\x1b[H\x1b[2J".to_vec();
        out.extend_from_slice(&screen.state_formatted());
        self.displayed = Some(screen);
        self.broadcast(&out);
    }

    /// Sends the changes in the active window since the last update.
    fn update(&mut self) {
        if self.message_until.is_some() {
            return;
        }
        let Some(w) = self.windows.get(self.active) else {
            return;
        };
        let screen = w.parser.screen().clone();
        let out = match &self.displayed {
            Some(prev) if prev.size() == screen.size() => screen.state_diff(prev),
            _ => {
                let mut out = b"\x1b[H\x1b[2J".to_vec();
                out.extend_from_slice(&screen.state_formatted());
                out
            }
        };
        self.displayed = Some(screen);
        if !out.is_empty() {
            self.broadcast(&out);
        }
    }

    /// Shows a message on the last line for a few seconds.
    fn message(&mut self, text: &str) {
        let width = self.cols as usize;
        let text: String = text.chars().take(width.saturating_sub(1)).collect();
        let out = format!(
            "\x1b7\x1b[{};1H\x1b[0m\x1b[7m{}\x1b[0m\x1b[K\x1b8",
            self.rows, text
        );
        self.broadcast(out.as_bytes());
        self.message_until = Some(Instant::now() + Duration::from_secs(3));
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        if (rows, cols) == (self.rows, self.cols) {
            return;
        }
        self.rows = rows;
        self.cols = cols;
        for w in &mut self.windows {
            w.parser.screen_mut().set_size(rows, cols);
            set_pty_size(w.master.as_raw_fd(), rows, cols);
            unsafe {
                libc::kill(-(w.child.id() as libc::pid_t), libc::SIGWINCH);
            }
        }
        self.displayed = None;
    }

    fn kill_window(&mut self, idx: usize) {
        let w = &mut self.windows[idx];
        unsafe {
            libc::kill(-(w.child.id() as libc::pid_t), libc::SIGHUP);
        }
        let _ = w.child.kill();
        let _ = w.child.wait();
        self.remove_window(idx);
    }

    fn remove_window(&mut self, idx: usize) {
        let removed = self.windows.remove(idx);
        if self.windows.is_empty() {
            return;
        }
        if self.active == idx {
            let target = self
                .last
                .and_then(|n| self.windows.iter().position(|w| w.number == n))
                .unwrap_or_else(|| idx.min(self.windows.len() - 1));
            self.active = usize::MAX;
            self.select(target);
            self.message(&format!(
                "Window {} ({}) is gone.",
                removed.number, removed.title
            ));
        } else if self.active > idx {
            self.active -= 1;
        }
    }

    fn window_list(&self) -> String {
        self.windows
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let flag = if i == self.active {
                    "*"
                } else if Some(w.number) == self.last {
                    "-"
                } else if w.bell {
                    "!"
                } else {
                    ""
                };
                format!("{}{} {}", w.number, flag, w.title)
            })
            .collect::<Vec<_>>()
            .join("  ")
    }

    fn detach_client(&mut self, ci: usize, text: &str) {
        let c = &mut self.clients[ci];
        let _ = send(&mut c.stream, M_EXIT, text.as_bytes());
        c.attached = false;
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
    }

    fn detached_text(&self) -> String {
        format!(
            "[detached from {}]",
            self.path.file_name().unwrap_or_default().to_string_lossy()
        )
    }

    /// Handles keys from client `ci`; returns false to end the session.
    fn keys(&mut self, ci: usize, keys: &[u8]) -> bool {
        let mut pass = Vec::new();
        for &k in keys {
            if !self.clients[ci].prefix {
                if k == 0x01 {
                    self.clients[ci].prefix = true;
                } else {
                    pass.push(k);
                }
                continue;
            }
            self.clients[ci].prefix = false;
            if !pass.is_empty() {
                self.write_active(&pass);
                pass.clear();
            }
            if self.message_until.is_some() {
                self.redraw();
            }
            match k {
                b'c' | 0x03 => {
                    if let Err(e) = self.open_window(&[]) {
                        self.message(&format!("Cannot open a window: {}", e));
                    }
                }
                b'n' | b' ' | 0x0e => {
                    if !self.windows.is_empty() {
                        let next = (self.active + 1) % self.windows.len();
                        self.select(next);
                    }
                }
                b'p' | 0x10 | 0x08 | 0x7f => {
                    if !self.windows.is_empty() {
                        let n = self.windows.len();
                        self.select((self.active + n - 1) % n);
                    }
                }
                b'0'..=b'9' => self.select_number((k - b'0') as usize),
                0x01 => match self.last {
                    Some(n) => self.select_number(n),
                    None => self.message("No other window."),
                },
                b'a' => self.write_active(&[0x01]),
                b'd' | 0x04 => {
                    let text = self.detached_text();
                    self.detach_client(ci, &text);
                    return true;
                }
                b'k' | 0x0b => {
                    if !self.windows.is_empty() {
                        let idx = self.active;
                        self.kill_window(idx);
                        if self.windows.is_empty() {
                            return false;
                        }
                    }
                }
                b'w' | 0x17 | b'"' => {
                    let list = self.window_list();
                    self.message(&list);
                }
                b'\\' | 0x1c => return false,
                b'l' | 0x0c => self.redraw(),
                b'?' => self.message(
                    "c:new n:next p:prev 0-9:select ^A:last a:send ^A d:detach k:kill w:list \\:quit",
                ),
                _ => {}
            }
        }
        if !pass.is_empty() {
            if self.message_until.is_some() {
                self.redraw();
            }
            self.write_active(&pass);
        }
        true
    }

    fn write_active(&mut self, data: &[u8]) {
        if let Some(w) = self.windows.get_mut(self.active) {
            let _ = w.master.write_all(data);
        }
    }

    /// Handles one message from client `ci`; returns false to end the
    /// session.
    fn client_message(&mut self, ci: usize, kind: u8, payload: Vec<u8>) -> bool {
        match kind {
            M_ATTACH => {
                if payload.get(4) == Some(&1) {
                    let text = self.detached_text();
                    for other in 0..self.clients.len() {
                        if other != ci && self.clients[other].attached {
                            self.detach_client(other, &text);
                        }
                    }
                }
                self.clients[ci].attached = true;
                if let Some((rows, cols)) = parse_size(&payload) {
                    self.resize(rows, cols);
                }
                self.redraw();
            }
            M_INPUT => return self.keys(ci, &payload),
            M_SIZE => {
                if let Some((rows, cols)) = parse_size(&payload) {
                    self.resize(rows, cols);
                    self.redraw();
                }
            }
            M_DETACH => {
                let text = self.detached_text();
                for other in 0..self.clients.len() {
                    if other != ci && self.clients[other].attached {
                        self.detach_client(other, &text);
                    }
                }
                let _ = send(&mut self.clients[ci].stream, M_EXIT, b"");
            }
            M_STATUS => {
                let n = self.attached() as u32;
                let _ = send(&mut self.clients[ci].stream, M_STATUS, &n.to_le_bytes());
            }
            M_QUIT => return false,
            _ => {}
        }
        true
    }

    fn shutdown(&mut self) {
        for w in &mut self.windows {
            unsafe {
                libc::kill(-(w.child.id() as libc::pid_t), libc::SIGHUP);
            }
            let _ = w.child.kill();
            let _ = w.child.wait();
        }
        self.windows.clear();
        for c in &mut self.clients {
            let _ = send(&mut c.stream, M_EXIT, b"[screen is terminating]");
        }
        let _ = fs::remove_file(&self.path);
    }

    fn run(&mut self, listener: UnixListener) {
        listener.set_nonblocking(true).ok();
        let mut buf = vec![0u8; 16384];
        // Clients whose messages arrive in pieces keep them here.
        let mut partial: HashMap<RawFd, Vec<u8>> = HashMap::new();
        loop {
            if self.windows.is_empty() {
                break;
            }
            let mut fds = vec![libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            for c in &self.clients {
                fds.push(libc::pollfd {
                    fd: c.stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for w in &self.windows {
                fds.push(libc::pollfd {
                    fd: w.master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 500) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    break;
                }
                continue;
            }
            let nclients = self.clients.len();

            // Window output.
            let mut changed = false;
            let mut gone = Vec::new();
            for (wi, pfd) in fds[1 + nclients..].iter().enumerate() {
                if pfd.revents == 0 {
                    continue;
                }
                let w = &mut self.windows[wi];
                match w.master.read(&mut buf) {
                    Ok(0) => gone.push(wi),
                    Ok(n) => {
                        let data = session_data(&buf[..n]);
                        if data.contains(&0x07) && wi != self.active {
                            w.bell = true;
                        }
                        w.parser.process(data);
                        if wi == self.active {
                            changed = true;
                            if data.contains(&0x07) {
                                self.broadcast(b"\x07");
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        if pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                            gone.push(wi);
                        }
                    }
                }
            }
            if changed {
                self.update();
            }
            // Windows whose program ended.
            for (wi, w) in self.windows.iter_mut().enumerate() {
                if !gone.contains(&wi) {
                    if let Ok(Some(_)) = w.child.try_wait() {
                        gone.push(wi);
                    }
                }
            }
            gone.sort();
            gone.dedup();
            for wi in gone.into_iter().rev() {
                let _ = self.windows[wi].child.try_wait();
                self.remove_window(wi);
            }
            if self.windows.is_empty() {
                break;
            }

            // Client messages.
            let mut drop_clients = Vec::new();
            let mut quit = false;
            for ci in 0..nclients {
                if fds[1 + ci].revents == 0 || ci >= self.clients.len() {
                    continue;
                }
                let fd = self.clients[ci].stream.as_raw_fd();
                let r = (&self.clients[ci].stream).read(&mut buf);
                match r {
                    Ok(0) => drop_clients.push(ci),
                    Ok(n) => {
                        let pending = partial.entry(fd).or_default();
                        pending.extend_from_slice(&buf[..n]);
                        loop {
                            let pending = partial.get_mut(&fd).unwrap();
                            if pending.len() < 5 {
                                break;
                            }
                            let len = u32::from_le_bytes([
                                pending[1], pending[2], pending[3], pending[4],
                            ]) as usize;
                            if pending.len() < 5 + len {
                                break;
                            }
                            let kind = pending[0];
                            let payload = pending[5..5 + len].to_vec();
                            pending.drain(..5 + len);
                            if !self.client_message(ci, kind, payload) {
                                quit = true;
                                break;
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::Interrupted
                            || e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => drop_clients.push(ci),
                }
                if quit {
                    break;
                }
            }
            if quit {
                break;
            }
            for ci in drop_clients.into_iter().rev() {
                let fd = self.clients[ci].stream.as_raw_fd();
                partial.remove(&fd);
                self.clients.remove(ci);
            }

            // New clients.
            if fds[0].revents != 0 {
                while let Ok((stream, _)) = listener.accept() {
                    let _ = stream.set_nonblocking(false);
                    self.clients.push(Client {
                        stream,
                        attached: false,
                        prefix: false,
                    });
                }
            }

            if let Some(t) = self.message_until {
                if Instant::now() >= t {
                    self.redraw();
                }
            }
            // The socket was removed (screen -wipe or by hand): end.
            if !self.path.exists() {
                break;
            }
        }
        self.shutdown();
    }
}

fn server_main(name: &str, command: Vec<String>) -> ! {
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
    }
    let dir = match ensure_socket_dir() {
        Ok(d) => d,
        Err(_) => process::exit(1),
    };
    let path = dir.join(format!("{}.{}", process::id(), name));
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(_) => process::exit(1),
    };
    let (rows, cols) = (
        env::var("SCREEN_ROWS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(24),
        env::var("SCREEN_COLS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(80),
    );
    env::remove_var("SCREEN_ROWS");
    env::remove_var("SCREEN_COLS");
    let mut server = Server {
        path: path.clone(),
        windows: Vec::new(),
        active: 0,
        last: None,
        clients: Vec::new(),
        rows,
        cols,
        displayed: None,
        message_until: None,
    };
    if server.open_window(&command).is_err() {
        let _ = fs::remove_file(&path);
        process::exit(1);
    }
    server.run(listener);
    process::exit(0);
}

// ---------------------------------------------------------------- client

static SAVED_TERMIOS: Mutex<Option<libc::termios>> = Mutex::new(None);

fn raw_mode() {
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut t) != 0 {
            return;
        }
        *SAVED_TERMIOS.lock().unwrap() = Some(t);
        let mut raw = t;
        libc::cfmakeraw(&mut raw);
        libc::tcsetattr(0, libc::TCSANOW, &raw);
    }
}

fn restore_mode() {
    if let Some(t) = SAVED_TERMIOS.lock().unwrap().take() {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &t);
        }
    }
}

fn finish(text: &str, code: i32) -> ! {
    restore_mode();
    let mut out = io::stdout();
    // Leave the screen as the session had it, below its last line.
    let _ = out.write_all(b"\x1b[0m\x1b[?25h\x1b[?1l\x1b>");
    let (rows, _) = terminal_size();
    let _ = write!(out, "\x1b[{};1H\r\n", rows);
    if !text.is_empty() {
        let _ = writeln!(out, "{}", text);
    }
    let _ = out.flush();
    process::exit(code);
}

fn attach(path: &Path, detach_others: bool) -> ! {
    let mut stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("screen: cannot connect to {}: {}", path.display(), e);
            process::exit(1);
        }
    };
    let (rows, cols) = terminal_size();
    let mut payload = size_payload(rows, cols);
    payload.push(detach_others as u8);
    if send(&mut stream, M_ATTACH, &payload).is_err() {
        eprintln!("screen: the session did not answer");
        process::exit(1);
    }
    raw_mode();

    // Keys go to the server.
    let mut keys_stream = stream.try_clone().expect("socket");
    thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if send(&mut keys_stream, M_INPUT, &buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    // Size changes (not every terminal sends SIGWINCH) go to the server.
    let mut size_stream = stream.try_clone().expect("socket");
    thread::spawn(move || {
        let mut last = (rows, cols);
        loop {
            thread::sleep(Duration::from_millis(1000));
            let now = terminal_size();
            if now != last {
                last = now;
                if send(&mut size_stream, M_SIZE, &size_payload(now.0, now.1)).is_err() {
                    break;
                }
            }
        }
    });

    let mut out = io::stdout();
    loop {
        match recv(&mut stream) {
            Ok((M_OUTPUT, data)) => {
                let _ = out.write_all(&data);
                let _ = out.flush();
            }
            Ok((M_EXIT, text)) => finish(&String::from_utf8_lossy(&text), 0),
            Ok(_) => {}
            Err(_) => finish("[screen is terminating]", 0),
        }
    }
}

struct Session {
    path: PathBuf,
    name: String,
    attached: Option<u32>,
}

fn sessions() -> Vec<Session> {
    let mut list = Vec::new();
    let Ok(entries) = fs::read_dir(socket_dir()) else {
        return list;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let is_socket = fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_socket() || m.mode() & 0o170000 == 0o140000)
            .unwrap_or(false);
        if !is_socket && !name.contains('.') {
            continue;
        }
        let attached = UnixStream::connect(&path).ok().and_then(|mut s| {
            s.set_read_timeout(Some(Duration::from_secs(2))).ok();
            send(&mut s, M_STATUS, b"").ok()?;
            match recv(&mut s) {
                Ok((M_STATUS, p)) if p.len() >= 4 => {
                    Some(u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
                }
                _ => None,
            }
        });
        list.push(Session {
            path,
            name,
            attached,
        });
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

fn matches(s: &Session, want: &str) -> bool {
    if want.is_empty() {
        return true;
    }
    let (pid, name) = s.name.split_once('.').unwrap_or((&s.name, ""));
    s.name == want
        || name == want
        || pid == want
        || s.name.starts_with(want)
        || name.starts_with(want)
}

fn list_sessions(wipe: bool) -> ! {
    let list = sessions();
    let dir = socket_dir();
    if list.is_empty() {
        println!("No Sockets found in {}.", dir.display());
        process::exit(1);
    }
    println!(
        "There {} on:",
        if list.len() == 1 {
            "is a screen".to_string()
        } else {
            "are screens".to_string()
        }
    );
    let mut removed = 0;
    for s in &list {
        let state = match s.attached {
            Some(0) => "(Detached)".to_string(),
            Some(_) => "(Attached)".to_string(),
            None => {
                if wipe {
                    let _ = fs::remove_file(&s.path);
                    removed += 1;
                    "(Removed)".to_string()
                } else {
                    "(Dead ???)".to_string()
                }
            }
        };
        println!("\t{}\t{}", s.name, state);
    }
    let live = list.len() - removed;
    println!(
        "{} Socket{} in {}.",
        live,
        if live == 1 { "" } else { "s" },
        dir.display()
    );
    process::exit(0);
}

fn find_session(want: &str, pick: impl Fn(&Session) -> bool) -> Result<Session, String> {
    let mut found: Vec<Session> = sessions()
        .into_iter()
        .filter(|s| s.attached.is_some() && matches(s, want) && pick(s))
        .collect();
    match found.len() {
        0 => Err(if want.is_empty() {
            "There is no screen to be resumed.".to_string()
        } else {
            format!("There is no screen to be resumed matching {}.", want)
        }),
        1 => Ok(found.remove(0)),
        _ => {
            let mut msg = "There are several suitable screens on:".to_string();
            for s in &found {
                msg.push_str(&format!(
                    "\n\t{}\t{}",
                    s.name,
                    if s.attached == Some(0) {
                        "(Detached)"
                    } else {
                        "(Attached)"
                    }
                ));
            }
            msg.push_str("\nType \"screen [-d] -r [pid.]tty.host\" to resume one of them.");
            Err(msg)
        }
    }
}

fn start_server(name: &str, command: &[String]) -> PathBuf {
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("screen"));
    let (rows, cols) = terminal_size();
    let mut cmd = Command::new(exe);
    cmd.arg("--server").arg(name).args(command);
    cmd.env("SCREEN_ROWS", rows.to_string())
        .env("SCREEN_COLS", cols.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("screen: cannot start the session: {}", e);
            process::exit(1);
        }
    };
    let path = socket_dir().join(format!("{}.{}", child.id(), name));
    // The server makes its socket once its first window runs.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if UnixStream::connect(&path).is_ok() {
            return path;
        }
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!("screen: the session did not start");
    process::exit(1);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--server") {
        let name = args.get(1).cloned().unwrap_or_default();
        server_main(&name, args[2..].to_vec());
    }
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let mut name: Option<String> = None;
    let mut resume = false;
    let mut detach = false;
    let mut multi = false;
    let mut start_detached = false;
    let mut list = false;
    let mut wipe = false;
    let mut command_x: Option<String> = None;
    let mut target: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !a.starts_with('-') || a == "-" {
            break;
        }
        match a.as_str() {
            "-ls" | "-list" | "--list" => list = true,
            "-wipe" => {
                list = true;
                wipe = true;
            }
            "-h" | "--help" | "-help" => {
                println!("{}", USAGE);
                return;
            }
            "-v" | "--version" => {
                println!("Screen version 1.0 (Redox extrautils)");
                return;
            }
            _ => {
                let cs: Vec<char> = a[1..].chars().collect();
                let mut k = 0;
                while k < cs.len() {
                    let rest: String = cs[k + 1..].iter().collect();
                    let value = |i: &mut usize| -> String {
                        if !rest.is_empty() {
                            rest.clone()
                        } else {
                            *i += 1;
                            args.get(*i).cloned().unwrap_or_else(|| {
                                eprintln!("screen: -{} needs an argument", cs[k]);
                                process::exit(1);
                            })
                        }
                    };
                    match cs[k] {
                        'S' => {
                            name = Some(value(&mut i));
                            break;
                        }
                        'X' => {
                            command_x = Some(value(&mut i));
                            break;
                        }
                        'r' | 'R' => resume = true,
                        'x' => {
                            resume = true;
                            multi = true;
                        }
                        'd' | 'D' => detach = true,
                        'm' => start_detached = true,
                        'q' | 'U' | 'a' | 'A' | 'O' => {}
                        'e' | 'c' | 'T' | 'h' | 'L' | 'p' | 't' | 's' => {
                            let _ = value(&mut i);
                            break;
                        }
                        c => {
                            eprintln!("screen: unknown option -{}", c);
                            eprintln!("{}", USAGE);
                            process::exit(1);
                        }
                    }
                    k += 1;
                }
            }
        }
        i += 1;
    }
    let rest: Vec<String> = args[i..].to_vec();
    if (resume || (detach && !start_detached) || command_x.is_some()) && !rest.is_empty() {
        target = Some(rest[0].clone());
    }

    if list {
        list_sessions(wipe);
    }

    if let Some(cmd) = command_x {
        let want = name.clone().or(target).unwrap_or_default();
        let s = match find_session(&want, |_| true) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}", e.replace("to be resumed", "running"));
                process::exit(1);
            }
        };
        let Ok(mut stream) = UnixStream::connect(&s.path) else {
            eprintln!("screen: cannot connect to {}", s.name);
            process::exit(1);
        };
        match cmd.as_str() {
            "quit" | "kill" => {
                let _ = send(&mut stream, M_QUIT, b"");
            }
            "detach" => {
                let _ = send(&mut stream, M_DETACH, b"");
                let _ = recv(&mut stream);
            }
            _ => {
                eprintln!("screen: -X supports quit and detach");
                process::exit(1);
            }
        }
        return;
    }

    if start_detached {
        let name = name.unwrap_or_else(|| format!("pts.{}", host_name()));
        start_server(&name, &rest);
        return;
    }

    if resume || detach {
        let want = target.clone().or(name.clone()).unwrap_or_default();
        if detach && !resume {
            let s = match find_session(&want, |s| s.attached != Some(0)) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("{}", e.replace("to be resumed", "to be detached"));
                    process::exit(1);
                }
            };
            if let Ok(mut stream) = UnixStream::connect(&s.path) {
                let _ = send(&mut stream, M_DETACH, b"");
                let _ = recv(&mut stream);
            }
            println!("[{} detached.]", s.name);
            return;
        }
        let s = match find_session(&want, |s| multi || detach || s.attached == Some(0)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}", e);
                process::exit(1);
            }
        };
        attach(&s.path, detach && !multi);
    }

    let name = name.unwrap_or_else(|| {
        let tty = unsafe {
            let t = libc::ttyname(0);
            if t.is_null() {
                "tty".to_string()
            } else {
                std::ffi::CStr::from_ptr(t).to_string_lossy().into_owned()
            }
        };
        let tty = tty
            .trim_end_matches('/')
            .rsplit('/')
            .take(2)
            .collect::<Vec<_>>();
        let tty = tty.into_iter().rev().collect::<Vec<_>>().join("");
        format!("{}.{}", tty, host_name())
    });
    if unsafe { libc::isatty(0) } == 0 {
        eprintln!("screen: must be connected to a terminal.");
        process::exit(1);
    }
    let path = start_server(&name, &rest);
    attach(&path, false);
}
