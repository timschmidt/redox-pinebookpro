//! netstat and ss: TCP and UDP sockets from netstack's netcfg scheme
//! (/scheme/netcfg/sockets), in net-tools' and iproute2's formats. The
//! program behaves as ss when called by that name.
//!
//!   netstat [-t] [-u] [-l|-a] [-n] [-e] [-W]
//!   ss [-t] [-u] [-l|-a] [-n] [-H]
//!
//! Without -l or -a, listening (and, for UDP, unconnected) sockets are
//! left out; -l shows only them, -a both. Addresses are always numeric
//! (-n is accepted). netstack does not know which process owns a socket,
//! so -p is refused.

use std::fs;
use std::process::ExitCode;

const SOCKETS: &str = "/scheme/netcfg/sockets";

struct Sock {
    proto: String,
    recv_q: u64,
    send_q: u64,
    local: String,
    remote: String,
    /// smoltcp's state name (LISTEN, SYN-SENT, ...), "-" for UDP.
    state: String,
}

impl Sock {
    fn parse(line: &str) -> Option<Sock> {
        let mut f = line.split_whitespace();
        Some(Sock {
            proto: f.next()?.to_string(),
            recv_q: f.next()?.parse().ok()?,
            send_q: f.next()?.parse().ok()?,
            local: f.next()?.to_string(),
            remote: f.next()?.to_string(),
            state: f.next()?.to_string(),
        })
    }

    /// Listening TCP sockets and UDP sockets without a peer.
    fn is_server(&self) -> bool {
        self.state == "LISTEN" || (self.proto == "udp" && self.remote.starts_with('*'))
    }
}

/// "*:22" as netstat ("0.0.0.0:22") or ss ("0.0.0.0:22", "*" peer kept).
fn any_addr(endpoint: &str) -> String {
    match endpoint.strip_prefix("*:") {
        Some("*") => "0.0.0.0:*".to_string(),
        Some(port) => format!("0.0.0.0:{port}"),
        None => endpoint.to_string(),
    }
}

fn netstat_state(sock: &Sock) -> String {
    if sock.proto == "udp" {
        return String::new();
    }
    match sock.state.as_str() {
        "SYN-RECEIVED" => "SYN_RECV".to_string(),
        "FIN-WAIT-1" => "FIN_WAIT1".to_string(),
        "FIN-WAIT-2" => "FIN_WAIT2".to_string(),
        other => other.replace('-', "_"),
    }
}

fn ss_state(sock: &Sock) -> String {
    if sock.proto == "udp" {
        return if sock.remote.starts_with('*') {
            "UNCONN"
        } else {
            "ESTAB"
        }
        .to_string();
    }
    match sock.state.as_str() {
        "ESTABLISHED" => "ESTAB".to_string(),
        "SYN-RECEIVED" => "SYN-RECV".to_string(),
        other => other.to_string(),
    }
}

fn usage(ss: bool) -> ExitCode {
    if ss {
        eprintln!("Usage: ss [-t] [-u] [-l|-a] [-n] [-H]");
    } else {
        eprintln!("Usage: netstat [-t] [-u] [-l|-a] [-n] [-e] [-W]");
    }
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    let ss = argv0.rsplit('/').next() == Some("ss");
    let name = if ss { "ss" } else { "netstat" };

    let (mut tcp, mut udp, mut listening, mut all, mut no_header) =
        (false, false, false, false, false);
    for arg in args {
        let flags: Vec<char> = match arg.as_str() {
            "--tcp" => vec!['t'],
            "--udp" => vec!['u'],
            "--listening" => vec!['l'],
            "--all" => vec!['a'],
            "--numeric" => vec!['n'],
            "--no-header" if ss => vec!['H'],
            "--wide" => vec!['W'],
            "--extend" => vec!['e'],
            "--program" | "--processes" => vec!['p'],
            "-h" | "--help" => {
                usage(ss);
                return ExitCode::SUCCESS;
            }
            a if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 => {
                a[1..].chars().collect()
            }
            _ => return usage(ss),
        };
        for c in flags {
            match c {
                't' => tcp = true,
                'u' => udp = true,
                'l' => listening = true,
                'a' => all = true,
                'H' if ss => no_header = true,
                'n' | 'W' | 'e' | '4' => {}
                'p' => {
                    eprintln!("{name}: -p: netstack does not record socket owners");
                    return ExitCode::from(1);
                }
                _ => return usage(ss),
            }
        }
    }
    if !tcp && !udp {
        tcp = true;
        udp = true;
    }

    let text = match fs::read_to_string(SOCKETS) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{name}: {SOCKETS}: {e}");
            return ExitCode::from(1);
        }
    };
    let socks: Vec<Sock> = text
        .lines()
        .filter_map(Sock::parse)
        .filter(|s| (s.proto == "tcp" && tcp) || (s.proto == "udp" && udp))
        .filter(|s| s.state != "CLOSED")
        .filter(|s| all || s.is_server() == listening)
        .collect();

    if ss {
        let rows: Vec<[String; 6]> = socks
            .iter()
            .map(|s| {
                [
                    s.proto.clone(),
                    ss_state(s),
                    s.recv_q.to_string(),
                    s.send_q.to_string(),
                    any_addr(&s.local),
                    any_addr(&s.remote),
                ]
            })
            .collect();
        let header = [
            "Netid",
            "State",
            "Recv-Q",
            "Send-Q",
            "Local Address:Port",
            "Peer Address:Port",
        ];
        let mut width = header.map(str::len);
        for row in &rows {
            for (w, cell) in width.iter_mut().zip(row) {
                *w = (*w).max(cell.len());
            }
        }
        let line = |cells: [&str; 6]| {
            format!(
                "{:<w0$} {:<w1$} {:>w2$} {:>w3$} {:>w4$} {:<w5$}",
                cells[0],
                cells[1],
                cells[2],
                cells[3],
                cells[4],
                cells[5],
                w0 = width[0],
                w1 = width[1],
                w2 = width[2],
                w3 = width[3],
                w4 = width[4],
                w5 = width[5],
            )
            .trim_end()
            .to_string()
        };
        if !no_header {
            println!("{}", line(header));
        }
        for row in &rows {
            println!("{}", line(row.each_ref().map(String::as_str)));
        }
    } else {
        println!(
            "Active Internet connections ({})",
            if all {
                "servers and established"
            } else if listening {
                "only servers"
            } else {
                "w/o servers"
            }
        );
        println!("Proto Recv-Q Send-Q Local Address           Foreign Address         State      ");
        for s in &socks {
            println!(
                "{:<5} {:>6} {:>6} {:<23} {:<23} {:<11}",
                s.proto,
                s.recv_q,
                s.send_q,
                any_addr(&s.local),
                any_addr(&s.remote),
                netstat_state(s)
            );
        }
    }
    ExitCode::SUCCESS
}
