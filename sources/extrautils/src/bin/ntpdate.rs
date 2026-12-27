//! ntpdate: set the clock from NTP servers (SNTP, RFC 4330).
//!
//! `ntpdate [-46bBq] [-t SECS] HOST...` asks each HOST, prints one line per
//! answer in ntpdig's format, and steps the clock (clock_settime) by the
//! offset of the answer with the smallest synchronization distance, unless
//! -q is given. There is no adjtime() on Redox, so the clock is always
//! stepped (-B is accepted and steps too).

extern crate libc;

use std::env;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::exit;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USAGE: &str = "Usage: ntpdate [OPTIONS] HOST...

Options:
\t-4\tForce IPv4 DNS name resolution
\t-6\tForce IPv6 DNS name resolution
\t-b\tForce time step
\t-B\tForce time slew (Redox has no adjtime: steps)
\t-q\tQuery only
\t-t N.N\tSpecify timeout (default 5)
\t-h \tPrint help";

/// Seconds from 1900-01-01 (NTP era 0) to 1970-01-01.
const NTP_UNIX_OFFSET: f64 = 2_208_988_800.0;
const NTP_PORT: u16 = 123;
/// Addresses of one name to try.
const MAX_ADDRS: usize = 4;

struct Answer {
    host: String,
    addr: SocketAddr,
    offset: f64,
    distance: f64,
    stratum: u8,
    leap: u8,
}

fn now() -> f64 {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::from_secs(0));
    d.as_secs() as f64 + f64::from(d.subsec_nanos()) / 1e9
}

/// Unix seconds -> 64-bit NTP timestamp.
fn to_ntp(t: f64) -> u64 {
    let t = t + NTP_UNIX_OFFSET;
    let secs = t.floor();
    ((secs as u64) << 32) | (((t - secs) * 4_294_967_296.0) as u64 & 0xffff_ffff)
}

/// 64-bit NTP timestamp -> Unix seconds. Era 1 (from 2036) when the
/// seconds have wrapped, as RFC 4330 section 3 suggests.
fn from_ntp(ts: u64) -> f64 {
    let secs = (ts >> 32) as f64;
    let frac = (ts & 0xffff_ffff) as f64 / 4_294_967_296.0;
    let era = if ts >> 63 == 0 { 4_294_967_296.0 } else { 0.0 };
    secs + era + frac - NTP_UNIX_OFFSET
}

/// 32-bit NTP short format (16.16) -> seconds.
fn short(v: u32) -> f64 {
    f64::from(v) / 65536.0
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    (u64::from(be32(b)) << 32) | u64::from(be32(&b[4..]))
}

fn query(host: &str, addr: SocketAddr, timeout: Duration) -> Result<Answer, String> {
    let bind: SocketAddr = if addr.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let sock = UdpSocket::bind(bind).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    sock.connect(addr).map_err(|e| e.to_string())?;

    let mut req = [0u8; 48];
    req[0] = 4 << 3 | 3; // LI 0, version 4, mode 3 (client)
    let t1 = now();
    let t1_ntp = to_ntp(t1);
    req[40..48].copy_from_slice(&t1_ntp.to_be_bytes());
    sock.send(&req).map_err(|e| e.to_string())?;

    let mut buf = [0u8; 512];
    loop {
        let n = match sock.recv(&mut buf) {
            Ok(n) => n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err("timed out".to_string())
            }
            Err(e) => return Err(e.to_string()),
        };
        let t4 = now();
        if n < 48 {
            continue;
        }
        let p = &buf[..n];
        // An answer to another request (or a forged one): ignore it.
        if be64(&p[24..]) != t1_ntp {
            continue;
        }
        let leap = p[0] >> 6;
        let mode = p[0] & 7;
        let stratum = p[1];
        if mode != 4 {
            continue;
        }
        if stratum == 0 {
            let code = String::from_utf8_lossy(&p[12..16]).into_owned();
            return Err(format!("kiss-o'-death {}", code.trim_end_matches('\0')));
        }
        if leap == 3 {
            return Err("server is not synchronized".to_string());
        }
        let t2 = from_ntp(be64(&p[32..]));
        let t3 = from_ntp(be64(&p[40..]));
        if be64(&p[40..]) == 0 {
            continue;
        }
        let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
        let delay = ((t4 - t1) - (t3 - t2)).max(0.0);
        let root_delay = short(be32(&p[4..]));
        let root_disp = short(be32(&p[8..]));
        return Ok(Answer {
            host: host.to_string(),
            addr,
            offset,
            distance: (delay + root_delay) / 2.0 + root_disp,
            stratum,
            leap,
        });
    }
}

/// Local time as "YYYY-MM-DD HH:MM:SS.ffffff (+zzzz)".
fn local_time(t: f64) -> String {
    let secs = t.floor();
    let micros = ((t - secs) * 1e6) as u32;
    let time = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return format!("{secs}.{micros:06}");
    }
    let off = tm.tm_gmtoff as i64;
    let sign = if off < 0 { '-' } else { '+' };
    let off = off.abs();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06} ({}{:02}{:02})",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        micros,
        sign,
        off / 3600,
        off % 3600 / 60
    )
}

fn leap_text(leap: u8) -> &'static str {
    match leap {
        1 => "add-leap",
        2 => "del-leap",
        _ => "no-leap",
    }
}

/// Steps CLOCK_REALTIME by `offset` seconds.
fn step(offset: f64) -> Result<(), std::io::Error> {
    let t = now() + offset;
    let secs = t.floor();
    let ts = libc::timespec {
        tv_sec: secs as libc::time_t,
        tv_nsec: ((t - secs) * 1e9) as _,
    };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn usage_error(msg: &str) -> ! {
    eprintln!("ntpdate: {msg}");
    eprintln!("{USAGE}");
    exit(2);
}

fn main() {
    let mut ipv4 = false;
    let mut ipv6 = false;
    let mut query_only = false;
    let mut timeout = 5.0f64;
    let mut hosts = Vec::new();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--" {
            hosts.extend(args.by_ref());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            hosts.push(arg);
            continue;
        }
        let mut flags = arg[1..].chars();
        while let Some(f) = flags.next() {
            match f {
                '4' => ipv4 = true,
                '6' => ipv6 = true,
                'b' | 'B' => {}
                'q' => query_only = true,
                'h' => {
                    println!("{USAGE}");
                    return;
                }
                't' => {
                    let rest: String = flags.by_ref().collect();
                    let val = if rest.is_empty() {
                        args.next().unwrap_or_else(|| usage_error("-t needs a value"))
                    } else {
                        rest
                    };
                    timeout = match val.parse::<f64>() {
                        Ok(t) if t > 0.0 && t.is_finite() => t,
                        _ => usage_error(&format!("invalid timeout '{val}'")),
                    };
                }
                _ => usage_error(&format!("illegal option -- {f}")),
            }
        }
    }
    if hosts.is_empty() {
        usage_error("no host given");
    }
    if ipv4 && ipv6 {
        usage_error("-4 and -6 exclude each other");
    }
    let timeout = Duration::from_secs_f64(timeout);

    let mut best: Option<Answer> = None;
    for host in &hosts {
        let addrs: Vec<SocketAddr> = match (host.as_str(), NTP_PORT).to_socket_addrs() {
            Ok(a) => a
                .filter(|a| !(ipv4 && a.is_ipv6()) && !(ipv6 && a.is_ipv4()))
                .take(MAX_ADDRS)
                .collect(),
            Err(e) => {
                eprintln!("ntpdate: lookup of {host} failed: {e}");
                continue;
            }
        };
        if addrs.is_empty() {
            eprintln!("ntpdate: no usable address for {host}");
        }
        for addr in addrs {
            match query(host, addr, timeout) {
                Ok(a) => {
                    println!(
                        "{} {:+.6} +/- {:.6} {} {} s{} {}",
                        local_time(now() + a.offset),
                        a.offset,
                        a.distance,
                        a.host,
                        a.addr.ip(),
                        a.stratum,
                        leap_text(a.leap)
                    );
                    if best.as_ref().map_or(true, |b| a.distance < b.distance) {
                        best = Some(a);
                    }
                    // One answer per name, as ntpdig.
                    break;
                }
                Err(e) => eprintln!("ntpdate: {host} ({}): {e}", addr.ip()),
            }
        }
    }

    let Some(best) = best else {
        eprintln!("ntpdate: no server answered");
        exit(1);
    };
    if !query_only {
        if let Err(e) = step(best.offset) {
            eprintln!("ntpdate: cannot set the clock: {e}");
            exit(1);
        }
    }
}
