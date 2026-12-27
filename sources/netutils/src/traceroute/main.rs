//! traceroute: the routers on the way to a host, found by sending UDP
//! datagrams with growing TTLs and reading the ICMP errors that come back
//! (netstack gives them through /scheme/icmp/udp/ADDR/PORT for the local
//! UDP port). Output and options follow Linux traceroute:
//!
//!   traceroute [-n] [-f FIRST] [-m MAX] [-q QUERIES] [-w WAIT] [-p PORT] HOST [LENGTH]

#[path = "../host/dns.rs"]
#[allow(dead_code)]
mod dns;

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use libredox::{flag, Fd};

const ICMP_TIME_EXCEEDED: u8 = 11;
const ICMP_DEST_UNREACHABLE: u8 = 3;
const IP_UDP_HEADERS: usize = 28;

struct Options {
    numeric: bool,
    first_ttl: u8,
    max_ttl: u8,
    queries: u32,
    wait: Duration,
    port: u16,
    host: String,
    length: usize,
}

fn usage() -> ExitCode {
    eprintln!(
        "Usage: traceroute [-n] [-f FIRST] [-m MAX] [-q QUERIES] [-w WAIT] [-p PORT] HOST [LENGTH]"
    );
    ExitCode::from(2)
}

fn parse_args() -> Result<Options, ExitCode> {
    let mut opts = Options {
        numeric: false,
        first_ttl: 1,
        max_ttl: 30,
        queries: 3,
        wait: Duration::from_secs(5),
        port: 33434,
        host: String::new(),
        length: 60,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = || -> Result<&str, ExitCode> {
            i += 1;
            args.get(i).map(String::as_str).ok_or_else(usage)
        };
        match arg {
            "-n" => opts.numeric = true,
            "-f" => opts.first_ttl = value()?.parse().map_err(|_| usage())?,
            "-m" => opts.max_ttl = value()?.parse().map_err(|_| usage())?,
            "-q" => opts.queries = value()?.parse().map_err(|_| usage())?,
            "-w" => {
                let secs: f64 = value()?.parse().map_err(|_| usage())?;
                if !(0.0..=3600.0).contains(&secs) {
                    return Err(usage());
                }
                opts.wait = Duration::from_secs_f64(secs);
            }
            "-p" => opts.port = value()?.parse().map_err(|_| usage())?,
            "-4" | "-U" => {}
            "-h" | "--help" => {
                usage();
                return Err(ExitCode::SUCCESS);
            }
            a if a.starts_with('-') && a.len() > 1 => return Err(usage()),
            _ => positional.push(arg.to_string()),
        }
        i += 1;
    }
    match positional.as_slice() {
        [host] => opts.host = host.clone(),
        [host, length] => {
            opts.host = host.clone();
            opts.length = length.parse().map_err(|_| usage())?;
        }
        _ => return Err(usage()),
    }
    if opts.first_ttl == 0 || opts.first_ttl > opts.max_ttl || !(1..=10).contains(&opts.queries) {
        return Err(usage());
    }
    opts.length = opts.length.clamp(IP_UDP_HEADERS, 65000);
    Ok(opts)
}

/// The name of an address from its PTR record, if the name server has one.
fn reverse_name(ip: Ipv4Addr, server: Option<IpAddr>) -> Option<String> {
    let server = SocketAddr::new(server?, 53);
    let o = ip.octets();
    let name = format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0]);
    let response = dns::query(server, &name, dns::TYPE_PTR, Duration::from_secs(2), 1).ok()?;
    response.answers.into_iter().find_map(|r| match r.data {
        dns::RecordData::Ptr(host) => Some(host),
        _ => None,
    })
}

fn name_server() -> Option<IpAddr> {
    std::fs::read_to_string("/etc/net/dns")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// One probe's answer: who sent the ICMP error, its type and code.
struct Reply {
    from: Ipv4Addr,
    icmp_type: u8,
    icmp_code: u8,
}

/// Waits for the ICMP error about the datagram sent to `port`.
fn wait_reply(icmp: &Fd, port: u16, deadline: Instant) -> Option<Reply> {
    let mut buf = [0u8; 8];
    while Instant::now() < deadline {
        match icmp.read(&mut buf) {
            Ok(8) if u16::from_be_bytes([buf[6], buf[7]]) == port => {
                return Some(Reply {
                    from: Ipv4Addr::new(buf[2], buf[3], buf[4], buf[5]),
                    icmp_type: buf[0],
                    icmp_code: buf[1],
                });
            }
            // An answer to an earlier probe, late.
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    None
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    let target = match (opts.host.as_str(), 0).to_socket_addrs().map(|addrs| {
        addrs
            .filter_map(|a| match a.ip() {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            })
            .next()
    }) {
        Ok(Some(ip)) => ip,
        _ => {
            eprintln!("{}: Name or service not known", opts.host);
            eprintln!(
                "Cannot handle \"host\" cmdline arg `{}' on position 1 (argc 1)",
                opts.host
            );
            return ExitCode::from(2);
        }
    };

    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(socket) => socket,
        Err(e) => {
            eprintln!("traceroute: socket: {e}");
            return ExitCode::from(1);
        }
    };
    let local_port = match socket.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            eprintln!("traceroute: getsockname: {e}");
            return ExitCode::from(1);
        }
    };
    let icmp_path = format!("/scheme/icmp/udp/{target}/{local_port}");
    let icmp = match Fd::open(&icmp_path, flag::O_RDWR | flag::O_NONBLOCK, 0) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("traceroute: {icmp_path}: {e}");
            return ExitCode::from(1);
        }
    };

    println!(
        "traceroute to {} ({}), {} hops max, {} byte packets",
        opts.host, target, opts.max_ttl, opts.length
    );
    let dns_server = if opts.numeric { None } else { name_server() };
    let payload = vec![0u8; opts.length - IP_UDP_HEADERS];
    let mut port = opts.port;
    for ttl in opts.first_ttl..=opts.max_ttl {
        if let Err(e) = socket.set_ttl(u32::from(ttl)) {
            eprintln!("traceroute: setting the TTL: {e}");
            return ExitCode::from(1);
        }
        let mut line = format!("{ttl:2} ");
        let mut last_from = None;
        let mut reached = false;
        for _ in 0..opts.queries {
            let sent = Instant::now();
            if let Err(e) = socket.send_to(&payload, (target, port)) {
                let _ = write!(line, " send: {e}");
                port = port.wrapping_add(1);
                continue;
            }
            match wait_reply(&icmp, port, sent + opts.wait) {
                Some(reply) => {
                    let rtt = sent.elapsed();
                    if last_from != Some(reply.from) {
                        if opts.numeric {
                            let _ = write!(line, " {}", reply.from);
                        } else {
                            let name = reverse_name(reply.from, dns_server)
                                .unwrap_or_else(|| reply.from.to_string());
                            let _ = write!(line, " {} ({})", name, reply.from);
                        }
                        last_from = Some(reply.from);
                    }
                    let _ = write!(line, "  {:.3} ms", rtt.as_secs_f64() * 1000.0);
                    if reply.icmp_type == ICMP_DEST_UNREACHABLE {
                        reached = true;
                        // Port unreachable is the destination's answer;
                        // other codes say why it can't be reached.
                        let note = match reply.icmp_code {
                            3 => "",
                            0 => " !N",
                            1 => " !H",
                            2 => " !P",
                            4 => " !F",
                            9 | 10 | 13 => " !X",
                            _ => " !<?>",
                        };
                        line += note;
                    } else if reply.icmp_type != ICMP_TIME_EXCEEDED {
                        let _ = write!(line, " !<{}>", reply.icmp_type);
                    }
                }
                None => line += " *",
            }
            port = port.wrapping_add(1);
        }
        println!("{line}");
        if reached {
            break;
        }
    }
    ExitCode::SUCCESS
}
