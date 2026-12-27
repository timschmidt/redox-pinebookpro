// fuser: show (or kill) the processes using files, file systems or ports.

extern crate libc;
#[cfg(target_os = "redox")]
extern crate libredox;

#[path = "../procfds.rs"]
mod procfds;

use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::process;

use procfds::Looker;

const USAGE: &str = "Usage: fuser [-k [-SIGNAL]] [-m] [-s] [-u] [-v] [-n tcp|udp|file] NAME...
       fuser -l
  NAME is a file, or PORT/tcp or PORT/udp for a socket.";

const SIGNALS: &[(&str, i32)] = &[
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("BUS", 7),
    ("FPE", 8),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("STKFLT", 16),
    ("CHLD", 17),
    ("CONT", 18),
    ("STOP", 19),
    ("TSTP", 20),
    ("TTIN", 21),
    ("TTOU", 22),
    ("URG", 23),
    ("XCPU", 24),
    ("XFSZ", 25),
    ("VTALRM", 26),
    ("PROF", 27),
    ("WINCH", 28),
    ("IO", 29),
    ("PWR", 30),
    ("SYS", 31),
];

enum Target {
    File { dev: u64, ino: u64, mount: bool },
    Port { proto: String, port: String },
}

fn usage_error(msg: &str) -> ! {
    eprintln!("fuser: {}", msg);
    eprintln!("{}", USAGE);
    process::exit(1);
}

fn main() {
    procfds::default_sigpipe();
    let mut kill = false;
    let mut signal = libc::SIGKILL;
    let mut mount = false;
    let mut silent = false;
    let mut show_user = false;
    let mut verbose = false;
    let mut namespace: Option<String> = None;
    let mut names: Vec<String> = Vec::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-l" {
            let names: Vec<&str> = SIGNALS.iter().map(|s| s.0).collect();
            println!("{}", names.join(" "));
            return;
        }
        if a == "-n" {
            i += 1;
            namespace = Some(
                args.get(i)
                    .cloned()
                    .unwrap_or_else(|| usage_error("-n needs a value")),
            );
        } else if a == "-h" || a == "--help" {
            println!("{}", USAGE);
            return;
        } else if a.starts_with('-')
            && a.len() > 1
            && a[1..]
                .chars()
                .next()
                .map_or(false, |c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            let s = &a[1..];
            signal = match s.parse::<i32>() {
                Ok(n) => n,
                Err(_) => {
                    let s = s.strip_prefix("SIG").unwrap_or(s);
                    SIGNALS
                        .iter()
                        .find(|(n, _)| *n == s)
                        .map(|x| x.1)
                        .unwrap_or_else(|| usage_error(&format!("unknown signal: {}", a)))
                }
            };
        } else if a.starts_with('-') && a.len() > 1 {
            for c in a[1..].chars() {
                match c {
                    'k' => kill = true,
                    'm' | 'M' | 'c' => mount = true,
                    's' => silent = true,
                    'u' => show_user = true,
                    'v' => verbose = true,
                    'a' | 'w' | 'i' | '4' | '6' => {}
                    _ => usage_error(&format!("unknown option: -{}", c)),
                }
            }
        } else {
            names.push(a.clone());
        }
        i += 1;
    }
    if names.is_empty() {
        usage_error("no process specification given");
    }

    let mut targets: Vec<(String, Target)> = Vec::new();
    for n in &names {
        let port = n.rsplit_once('/').filter(|(p, proto)| {
            (*proto == "tcp" || *proto == "udp") && p.chars().all(|c| c.is_ascii_digit())
        });
        let port = match (&namespace, port) {
            (Some(ns), _) if ns == "tcp" || ns == "udp" => {
                Some((n.split('/').next().unwrap_or(n), ns.as_str()))
            }
            (Some(ns), _) if ns == "file" => None,
            (_, p) => p,
        };
        if let Some((port, proto)) = port {
            targets.push((
                n.clone(),
                Target::Port {
                    proto: proto.to_string(),
                    port: port.split(',').next().unwrap_or(port).to_string(),
                },
            ));
            continue;
        }
        match fs::metadata(n) {
            Ok(m) => targets.push((
                n.clone(),
                Target::File {
                    dev: m.dev(),
                    ino: m.ino(),
                    mount,
                },
            )),
            Err(e) => {
                eprintln!("{}: {}", n, e);
            }
        }
    }

    let procs = match procfds::processes() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fuser: /scheme/proc/ps: {}", e);
            process::exit(1);
        }
    };
    let me = process::id() as usize;
    // For each target, the processes using it with their uid and name.
    let mut found: Vec<Vec<(usize, u32, String)>> = vec![Vec::new(); targets.len()];
    let mut looker = Looker::new();
    let mut denied = false;
    for p in &procs {
        if p.pid == me {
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
        for fd in fds {
            let Ok(info) = looker.get(p.pid, fd) else {
                continue;
            };
            for (k, (_, t)) in targets.iter().enumerate() {
                let hit = match t {
                    Target::File { dev, ino, mount } => {
                        info.dev == *dev && (*mount || info.ino == *ino)
                    }
                    Target::Port { proto, port } => match procfds::socket_parts(&info.path) {
                        Some((pr, _, local)) => {
                            pr == proto && local.rsplit(':').next() == Some(port.as_str())
                        }
                        None => false,
                    },
                };
                if hit && !found[k].iter().any(|f| f.0 == p.pid) {
                    found[k].push((p.pid, p.uid, p.name.clone()));
                }
            }
        }
    }
    if denied && found.iter().all(|f| f.is_empty()) {
        eprintln!("fuser: permission denied: only root can see other processes' files");
    }

    let mut any = false;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for ((name, _), users) in targets.iter().zip(found.iter()) {
        if !users.is_empty() {
            any = true;
        }
        if verbose {
            if !silent {
                let _ = writeln!(out, "{:<20} {:<10} {:>6} COMMAND", "", "USER", "PID");
                for (pid, uid, pname) in users {
                    let _ = writeln!(
                        out,
                        "{:<20} {:<10} {:>6} {}",
                        name,
                        procfds::user_name(*uid),
                        pid,
                        pname
                    );
                }
            }
        } else if !silent {
            // As psmisc: names and user names to stderr, PIDs to stdout.
            eprint!("{}:", name);
            for (pid, uid, _) in users {
                let _ = write!(out, " {}", pid);
                let _ = out.flush();
                if show_user {
                    eprint!("({})", procfds::user_name(*uid));
                }
            }
            let _ = out.flush();
            eprintln!();
        }
        if kill {
            for (pid, _, _) in users {
                unsafe {
                    libc::kill(*pid as libc::pid_t, signal);
                }
            }
        }
    }
    process::exit(if any { 0 } else { 1 });
}
