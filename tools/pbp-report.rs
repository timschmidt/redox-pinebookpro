//! One fixed read-only diagnostic report for the board's serial operator.
//! The endpoint and marker come from UART. No TCP data is read.
use std::env;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::process::{self, Command};
use std::thread;
use std::time::Duration;

fn cpu_lines(data: &str) -> String {
    let mut result = String::new();
    for line in data.lines().take(65) {
        let mut fields = line.split_ascii_whitespace();
        let Some(cpu) = fields.next().and_then(|s| s.strip_prefix("cpu")) else {
            continue;
        };
        if cpu.parse::<u32>().is_ok()
            && fields.clone().count() >= 4
            && fields.all(|s| s.parse::<u64>().is_ok())
        {
            writeln!(result, "{line}").unwrap();
        }
    }
    result
}

// The kernel log also contains boot settings and arbitrary user output.
// Emit only counters and validated fields from known kernel messages.
fn sleep_summary(log: &[u8]) -> String {
    let (mut freezes, mut parks) = (0, 0);
    let mut last = String::new();
    let mut last_park = String::new();
    for line in log.split(|&b| b == b'\n') {
        let Some(message) = std::str::from_utf8(line)
            .ok()
            .and_then(|s| s.strip_prefix("kernel::arch::aarch64::suspend:INFO -- suspend: "))
        else {
            continue;
        };
        let fields: Vec<_> = message.split_ascii_whitespace().take(15).collect();
        match fields.as_slice() {
            [
                "freeze",
                "ended",
                "by",
                cause,
                "after",
                ms,
                "ms,",
                waits,
                "waits,",
                n,
                "of",
                total,
                "CPUs",
                "restarted",
            ] if matches!(*cause, "interrupt" | "timer") => {
                if let (Ok(ms), Ok(waits), Ok(n), Ok(total)) = (
                    ms.parse::<u64>(),
                    waits.parse::<u64>(),
                    n.parse::<u32>(),
                    total.parse::<u32>(),
                ) {
                    freezes += 1;
                    last = format!(
                        "last_freeze={cause} elapsed_ms={ms} waits={waits} restarted={n} total={total}\n"
                    );
                }
            }
            ["park-test:", n, "of", total, "CPUs", "restarted"] => {
                if let (Ok(n), Ok(total)) = (n.parse::<u32>(), total.parse::<u32>()) {
                    parks += 1;
                    last_park = format!("last_park={n} total={total}\n");
                }
            }
            _ => {}
        }
    }
    format!("freezes={freezes} parks={parks}\n{last}{last_park}")
}

fn report() -> io::Result<String> {
    let mut text = String::new();
    for (bin, arg) in [("/usr/bin/uname", "-a"), ("/usr/bin/redox-slot", "status")] {
        let output = Command::new(bin).arg(arg).output()?;
        if !output.status.success() || output.stdout.is_empty() {
            return Err(io::Error::other(format!("{bin} failed")));
        }
        text.push_str(&String::from_utf8_lossy(&output.stdout));
    }
    for name in [
        "sys/resume_count",
        "power/ac",
        "power/backlight",
        "power/battery",
        "power/thermal",
        "power/typec",
        "power/lid",
        "power/wake",
        "camera/info",
        "spinor/info",
    ] {
        let mut data = String::new();
        let result = File::open(format!("/scheme/{name}"))
            .and_then(|f| f.take(4096).read_to_string(&mut data));
        match result {
            Ok(_) => writeln!(text, "[{name}]\n{}", data.trim_end()).unwrap(),
            Err(err) => writeln!(text, "[{name}] unavailable ({err})").unwrap(),
        }
    }
    let mut stats = String::new();
    File::open("/scheme/sys/stat")?
        .take(8192)
        .read_to_string(&mut stats)?;
    writeln!(text, "[sys/stat]\n{}", cpu_lines(&stats).trim_end()).unwrap();
    let mut log = Vec::new();
    File::open("/scheme/sys/log")?
        .take(1 << 20)
        .read_to_end(&mut log)?;
    write!(text, "[sys/log]\n{}", sleep_summary(&log)).unwrap();
    Ok(text)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args == ["--local"] {
        print!("{}", report()?);
        return Ok(());
    }
    let [local, peer, marker] = args.as_slice() else {
        return Err("usage: pbp-report --local | BOARD:PORT HOST MARKER".into());
    };
    let local = local.parse::<SocketAddrV4>()?;
    let peer = peer.parse::<Ipv4Addr>()?;
    if local.ip().is_unspecified()
        || local.port() < 1024
        || peer.is_unspecified()
        || marker.len() != 24
        || !marker.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("invalid endpoint or marker".into());
    }
    // A lost Wi-Fi link must not strand the foreground console in accept
    // or write. Do not depend on socket timeout support on the target.
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(25));
        process::exit(1);
    });
    let listener = TcpListener::bind(local)?;
    let (mut conn, remote) = listener.accept()?;
    drop(listener);
    if remote.ip() != peer {
        return Err("unexpected report peer".into());
    }
    let report = report()?;
    if report.len() >= 65536 {
        return Err("report too large".into());
    }
    conn.write_all(marker.as_bytes())?;
    conn.write_all(&(report.len() as u32).to_be_bytes())?;
    conn.write_all(report.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_cpu_counters_only() {
        let raw = "cpu  11 2 13 25 11\ncpu0 2 0 2 15 1 3\ncpu1 9 2 11 10 10 5\n\
                   cpu2 1 2\ncpu3 1 2 3 4 other\nirq 1 2 3 4\n";
        assert_eq!(cpu_lines(raw), "cpu0 2 0 2 15 1 3\ncpu1 9 2 11 10 10 5\n");
    }

    #[test]
    fn wake_report_counts_completions_and_keeps_the_latest() {
        let events = concat!(
            "kernel::arch::aarch64::suspend:INFO -- suspend: freeze ended by timer after 3000 ms, 299 waits, 5 of 5 CPUs restarted\n",
            "kernel::arch::aarch64::suspend:INFO -- suspend: park-test: 5 of 5 CPUs restarted\n",
            "kernel::arch::aarch64::suspend:INFO -- suspend: freeze ended by interrupt after 721 ms, 36 waits, 4 of 5 CPUs restarted\n",
        );
        assert_eq!(
            sleep_summary(events.as_bytes()),
            "freezes=2 parks=1\nlast_freeze=interrupt elapsed_ms=721 waits=36 restarted=4 total=5\nlast_park=5 total=5\n"
        );
    }

    #[test]
    fn no_raw_log_data_in_report() {
        let log = b"\xffunrelated\nprivate: park-test: 5 of 5 CPUs restarted\n\
                    kernel::arch::aarch64::suspend:INFO -- suspend: park-test: 5 of 5 CPUs restarted extra\n\
                    kernel::arch::aarch64::suspend:INFO -- suspend: freeze ended by timer after private ms, 299 waits, 5 of 5 CPUs restarted\n";
        assert_eq!(sleep_summary(log), "freezes=0 parks=0\n");
    }
}
