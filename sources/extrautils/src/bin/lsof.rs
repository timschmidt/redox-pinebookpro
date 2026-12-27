// lsof: list open files (root sees every process; others see nothing).

extern crate libc;
#[cfg(target_os = "redox")]
extern crate libredox;

#[path = "../procfds.rs"]
mod procfds;

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::process;

use procfds::{FdInfo, Looker, Proc};

const USAGE: &str = "Usage: lsof [-a] [-t] [-n] [-P] [-l] [-p PID[,PID]] [-u USER[,USER]]
            [-c NAME] [-i [4|6][tcp|udp][@HOST][:PORT]] [+D DIR] [FILE...]";

#[derive(Default)]
struct Inet {
    proto: Option<String>,
    host: Option<String>,
    port: Option<String>,
}

#[derive(Default)]
struct Opts {
    and: bool,
    terse: bool,
    numeric_uid: bool,
    pids: Vec<usize>,
    users: Vec<String>,
    commands: Vec<String>,
    inet: Option<Inet>,
    dirs: Vec<String>,
    files: Vec<(String, u64, u64)>,
}

fn usage_error(msg: &str) -> ! {
    eprintln!("lsof: {}", msg);
    eprintln!("{}", USAGE);
    process::exit(1);
}

fn parse_inet(spec: &str) -> Inet {
    let mut inet = Inet::default();
    let mut s = spec.trim_start_matches(|c| c == '4' || c == '6');
    for p in ["tcp", "udp", "TCP", "UDP"] {
        if let Some(rest) = s.strip_prefix(p) {
            inet.proto = Some(p.to_lowercase());
            s = rest;
            break;
        }
    }
    if let Some(i) = s.rfind(':') {
        inet.port = Some(s[i + 1..].to_string());
        s = &s[..i];
    }
    if let Some(h) = s.strip_prefix('@') {
        inet.host = Some(h.trim_matches(|c| c == '[' || c == ']').to_string());
    }
    inet
}

fn looks_like_inet(s: &str) -> bool {
    let t = s.trim_start_matches(|c| c == '4' || c == '6');
    s.len() > 0
        && (t.is_empty()
            || t.starts_with(':')
            || t.starts_with('@')
            || t.to_lowercase().starts_with("tcp")
            || t.to_lowercase().starts_with("udp"))
}

fn parse_args() -> Opts {
    let mut o = Opts::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let value = |i: &mut usize, inline: &str, name: char| -> String {
        if !inline.is_empty() {
            return inline.to_string();
        }
        *i += 1;
        match args.get(*i) {
            Some(v) => v.clone(),
            None => usage_error(&format!("-{} needs a value", name)),
        }
    };
    while i < args.len() {
        let arg = args[i].clone();
        if arg == "--" {
            i += 1;
            break;
        }
        if arg == "-h" || arg == "--help" || arg == "-?" {
            println!("{}", USAGE);
            process::exit(0);
        }
        if arg == "+D" {
            i += 1;
            let d = args
                .get(i)
                .cloned()
                .unwrap_or_else(|| usage_error("+D needs a directory"));
            o.dirs.push(d.trim_end_matches('/').to_string());
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let cs: Vec<char> = arg[1..].chars().collect();
            let mut k = 0;
            while k < cs.len() {
                let c = cs[k];
                let inline: String = cs[k + 1..].iter().collect();
                match c {
                    'a' => o.and = true,
                    't' => o.terse = true,
                    'l' => o.numeric_uid = true,
                    'n' | 'P' | 'w' | 'V' | 'b' => {}
                    'p' => {
                        for p in value(&mut i, &inline, 'p').split(',') {
                            match p.parse() {
                                Ok(pid) => o.pids.push(pid),
                                Err(_) => usage_error(&format!("invalid PID: {}", p)),
                            }
                        }
                        break;
                    }
                    'u' => {
                        o.users
                            .extend(value(&mut i, &inline, 'u').split(',').map(String::from));
                        break;
                    }
                    'c' => {
                        o.commands.push(value(&mut i, &inline, 'c'));
                        break;
                    }
                    'i' => {
                        let spec = if !inline.is_empty() {
                            inline.clone()
                        } else if args.get(i + 1).map_or(false, |a| looks_like_inet(a)) {
                            i += 1;
                            args[i].clone()
                        } else {
                            String::new()
                        };
                        o.inet = Some(parse_inet(&spec));
                        break;
                    }
                    _ => usage_error(&format!("unknown option: -{}", c)),
                }
                k += 1;
            }
            i += 1;
            continue;
        }
        break;
    }
    for name in &args[i..] {
        match fs::metadata(name) {
            Ok(m) => o.files.push((name.clone(), m.dev(), m.ino())),
            Err(e) => {
                eprintln!("lsof: status error on {}: {}", name, e);
            }
        }
    }
    if i < args.len() && o.files.is_empty() {
        process::exit(1);
    }
    o
}

/// The name to show: RedoxFS paths without their /scheme/file prefix,
/// sockets as local->remote.
fn display_name(info: &FdInfo) -> (String, String, String) {
    if let Some((proto, remote, local)) = procfds::socket_parts(&info.path) {
        let star = |a: &str| -> String {
            match a.strip_prefix("0.0.0.0:") {
                Some(port) => format!("*:{}", port),
                None => a.to_string(),
            }
        };
        let unconnected = remote.is_empty() || remote == "0.0.0.0:0";
        let name = if unconnected {
            if proto == "tcp" {
                format!("{} (LISTEN)", star(local))
            } else {
                star(local)
            }
        } else {
            format!("{}->{}", star(local), remote)
        };
        return ("IPv4".into(), proto.to_uppercase(), name);
    }
    let name = match info.path.strip_prefix("/scheme/file") {
        Some(rest) if rest.is_empty() => "/".to_string(),
        Some(rest) if rest.starts_with('/') => rest.to_string(),
        // Anonymous pipes have no path.
        _ if info.path.is_empty() && info.mode & 0o170000 == 0o010000 => "pipe".to_string(),
        _ => info.path.clone(),
    };
    (
        procfds::file_type(info.mode).into(),
        info.ino.to_string(),
        name,
    )
}

fn inet_matches(inet: &Inet, info: &FdInfo) -> bool {
    let Some((proto, remote, local)) = procfds::socket_parts(&info.path) else {
        return false;
    };
    if let Some(p) = &inet.proto {
        if p != proto {
            return false;
        }
    }
    let port_of = |a: &str| a.rsplit(':').next().unwrap_or("").to_string();
    let host_of = |a: &str| a.rsplit_once(':').map(|x| x.0).unwrap_or("").to_string();
    if let Some(port) = &inet.port {
        if port_of(local) != *port && port_of(remote) != *port {
            return false;
        }
    }
    if let Some(host) = &inet.host {
        if host_of(local) != *host && host_of(remote) != *host {
            return false;
        }
    }
    true
}

fn main() {
    procfds::default_sigpipe();
    let o = parse_args();
    let procs = match procfds::processes() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("lsof: /scheme/proc/ps: {}", e);
            process::exit(1);
        }
    };
    let me = process::id() as usize;
    let has_proc_sel = !o.pids.is_empty() || !o.users.is_empty() || !o.commands.is_empty();
    let has_file_sel = o.inet.is_some() || !o.files.is_empty() || !o.dirs.is_empty();
    let proc_selected = |p: &Proc| -> bool {
        if !has_proc_sel {
            return true;
        }
        let user = procfds::user_name(p.uid);
        o.pids.contains(&p.pid)
            || o.users
                .iter()
                .any(|u| *u == user || *u == p.uid.to_string())
            || o.commands
                .iter()
                .any(|c| command_name(&p.name).starts_with(c.as_str()))
    };
    let file_selected = |info: &FdInfo, name: &str| -> bool {
        if !has_file_sel {
            return true;
        }
        if let Some(inet) = &o.inet {
            if inet_matches(inet, info) {
                return true;
            }
        }
        if o.files
            .iter()
            .any(|(_, dev, ino)| info.ino == *ino && info.dev == *dev)
        {
            return true;
        }
        o.dirs
            .iter()
            .any(|d| name == d || name.starts_with(&format!("{}/", d)))
    };

    let mut rows: Vec<[String; 9]> = Vec::new();
    let mut terse: Vec<usize> = Vec::new();
    let mut denied = false;
    let mut looker = Looker::new();
    for p in &procs {
        if p.pid == me {
            continue;
        }
        let ps = proc_selected(p);
        if o.and && has_proc_sel && !ps {
            continue;
        }
        if !has_file_sel && !ps {
            continue;
        }
        let fds = match procfds::fds(p.pid) {
            Ok(f) => f,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    denied = true;
                }
                continue;
            }
        };
        let user = if o.numeric_uid {
            p.uid.to_string()
        } else {
            procfds::user_name(p.uid)
        };
        for fd in fds {
            let info = match looker.get(p.pid, fd) {
                Ok(i) => i,
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => FdInfo {
                    fd,
                    path: "(no reply from scheme)".into(),
                    mode: 0,
                    dev: 0,
                    ino: 0,
                    size: 0,
                    accmode: None,
                },
                Err(_) => continue,
            };
            let (ty, node, name) = display_name(&info);
            let fs = file_selected(&info, &name);
            let keep = if o.and && has_proc_sel && has_file_sel {
                ps && fs
            } else if has_proc_sel && has_file_sel {
                ps || fs
            } else if has_file_sel {
                fs
            } else {
                ps
            };
            if !keep {
                continue;
            }
            if o.terse {
                if terse.last() != Some(&p.pid) {
                    terse.push(p.pid);
                }
                continue;
            }
            let mode = match info.accmode {
                Some(m) if m == libc::O_RDONLY => "r",
                Some(m) if m == libc::O_WRONLY => "w",
                Some(m) if m == libc::O_RDWR => "u",
                _ => "",
            };
            let is_socket = node == "TCP" || node == "UDP";
            let size = if is_socket || (ty != "REG" && ty != "DIR") {
                String::new()
            } else {
                info.size.to_string()
            };
            let device = if is_socket || info.dev == 0 {
                String::new()
            } else {
                info.dev.to_string()
            };
            rows.push([
                command_name(&p.name).chars().take(9).collect(),
                p.pid.to_string(),
                user.clone(),
                format!("{}{}", fd, mode),
                ty,
                device,
                size,
                node,
                name,
            ]);
        }
    }
    if o.terse {
        for pid in &terse {
            println!("{}", pid);
        }
        process::exit(if terse.is_empty() { 1 } else { 0 });
    }
    if denied && rows.is_empty() {
        eprintln!("lsof: permission denied: only root can list other processes' files");
        process::exit(1);
    }
    if rows.is_empty() {
        process::exit(1);
    }
    let header = [
        "COMMAND", "PID", "USER", "FD", "TYPE", "DEVICE", "SIZE/OFF", "NODE", "NAME",
    ];
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for r in &rows {
        for (k, c) in r.iter().enumerate() {
            widths[k] = widths[k].max(c.chars().count());
        }
    }
    // Numbers and FD are right-aligned, as in lsof.
    let right = [false, true, false, true, false, true, true, true, false];
    let line = |cells: &[&str]| -> String {
        let mut s = String::new();
        for (k, c) in cells.iter().enumerate() {
            if k == cells.len() - 1 {
                s.push_str(c);
            } else if right[k] {
                s.push_str(&format!("{:>w$} ", c, w = widths[k]));
            } else {
                s.push_str(&format!("{:<w$} ", c, w = widths[k]));
            }
        }
        s
    };
    let mut out = String::new();
    out.push_str(&line(&header));
    out.push('\n');
    for r in &rows {
        let cells: Vec<&str> = r.iter().map(|s| s.as_str()).collect();
        out.push_str(&line(&cells));
        out.push('\n');
    }
    use std::io::Write;
    let _ = std::io::stdout().write_all(out.as_bytes());
}

fn command_name(name: &str) -> &str {
    let first = name.split_whitespace().next().unwrap_or(name);
    first.rsplit('/').next().unwrap_or(first)
}
