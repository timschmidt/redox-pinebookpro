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
        "power/battery",
        "power/thermal",
        "power/typec",
        "power/lid",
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
    Ok(text)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let [local, peer, marker] = args.as_slice() else {
        return Err("usage: pbp-report BOARD:PORT HOST MARKER".into());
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
