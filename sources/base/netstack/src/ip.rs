//! ip: show and change network configuration through netstack's netcfg
//! scheme (/scheme/netcfg), with iproute2's commands and output formats.
//!
//!   ip [-br] [-4] addr|a [show [dev] NAME]
//!   ip addr add|replace ADDR/LEN dev NAME
//!   ip [-br] link|l [show [dev] NAME]
//!   ip link set dev NAME address MAC
//!   ip route|r [show|list]
//!   ip route add|del default|ADDR/LEN via GATEWAY
//!
//! netstack keeps one IPv4 address per interface, so `addr add` replaces
//! it. Changes need root.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::ExitCode;

const NETCFG: &str = "/scheme/netcfg";

struct Iface {
    index: usize,
    name: String,
    mac: Option<String>,
    addr: Option<String>,
    loopback: bool,
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(format!("{}/{}", NETCFG, path))
        .ok()
        .map(|s| s.trim().to_string())
}

fn write(path: &str, line: &str) -> Result<(), String> {
    let full = format!("{}/{}", NETCFG, path);
    let mut file = OpenOptions::new()
        .write(true)
        .open(&full)
        .map_err(|e| format!("{}: {}", full, e))?;
    file.write_all(format!("{}\n", line).as_bytes())
        .map_err(|e| format!("{}: {}", full, e))?;
    // netstack applies the change when the file is closed.
    Ok(())
}

fn ifaces() -> Vec<Iface> {
    let mut names: Vec<String> = fs::read_dir(format!("{}/ifaces", NETCFG))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let mut list = vec![Iface {
        index: 1,
        name: "lo".into(),
        mac: None,
        addr: Some("127.0.0.1/8".into()),
        loopback: true,
    }];
    for name in names {
        // Every possible adapter has a node; absent ones read this.
        let mac = read(&format!("ifaces/{}/mac", name));
        if mac.as_deref().map_or(true, |m| m == "Device not found") {
            continue;
        }
        let addr = read(&format!("ifaces/{}/addr/list", name))
            .filter(|a| a.contains('/') && a != "Not configured");
        list.push(Iface {
            index: list.len() + 1,
            name,
            // smoltcp writes aa-bb-cc-dd-ee-ff.
            mac: mac.filter(|m| m.len() == 17).map(|m| m.replace('-', ":")),
            addr,
            loopback: false,
        });
    }
    list
}

fn flags(iface: &Iface) -> &'static str {
    if iface.loopback {
        "<LOOPBACK,UP,LOWER_UP>"
    } else {
        "<BROADCAST,MULTICAST,UP,LOWER_UP>"
    }
}

fn broadcast(cidr: &str) -> Option<String> {
    let (addr, len) = cidr.split_once('/')?;
    let len: u32 = len.parse().ok()?;
    if len >= 31 {
        return None;
    }
    let octets: Vec<u8> = addr.split('.').filter_map(|o| o.parse().ok()).collect();
    if octets.len() != 4 {
        return None;
    }
    let ip = u32::from_be_bytes([octets[0], octets[1], octets[2], octets[3]]);
    let bcast = ip | (u32::MAX >> len);
    let b = bcast.to_be_bytes();
    Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]))
}

fn show(addresses: bool, brief: bool, dev: Option<&str>) -> Result<(), String> {
    let list = ifaces();
    let mut found = false;
    for iface in list.iter().filter(|i| dev.map_or(true, |d| d == i.name)) {
        found = true;
        let state = if iface.loopback { "UNKNOWN" } else { "UP" };
        if brief {
            if addresses {
                println!(
                    "{:<16} {:<14} {}",
                    iface.name,
                    state,
                    iface.addr.as_deref().unwrap_or("")
                );
            } else {
                println!(
                    "{:<16} {:<14} {:<17} {}",
                    iface.name,
                    state,
                    iface.mac.as_deref().unwrap_or("00:00:00:00:00:00"),
                    flags(iface)
                );
            }
            continue;
        }
        println!(
            "{}: {}: {} mtu {} state {}",
            iface.index,
            iface.name,
            flags(iface),
            if iface.loopback { 65536 } else { 1500 },
            state
        );
        if iface.loopback {
            println!("    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00");
        } else if let Some(mac) = &iface.mac {
            println!("    link/ether {} brd ff:ff:ff:ff:ff:ff", mac);
        }
        if addresses {
            if let Some(addr) = &iface.addr {
                match broadcast(addr) {
                    Some(b) => println!(
                        "    inet {} brd {} scope {} {}",
                        addr,
                        b,
                        if iface.loopback { "host" } else { "global" },
                        iface.name
                    ),
                    None => println!("    inet {} scope global {}", addr, iface.name),
                }
            }
        }
    }
    match (found, dev) {
        (false, Some(d)) => Err(format!("Device \"{}\" does not exist.", d)),
        _ => Ok(()),
    }
}

fn routes() -> Result<(), String> {
    let list = read("route/list").ok_or("cannot read /scheme/netcfg/route/list")?;
    for line in list.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if !words.is_empty() {
            println!("{}", words.join(" "));
        }
    }
    Ok(())
}

/// Removes an optional "dev" keyword: `show eth0` and `show dev eth0`.
fn dev_arg(args: &[String]) -> Result<Option<&str>, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => Ok(None),
        ["show"] | ["list"] => Ok(None),
        ["show" | "list", "dev", name] | ["show" | "list", name] | ["dev", name] => Ok(Some(name)),
        _ => Err(format!("unknown arguments: {}", args.join(" "))),
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let mut brief = false;
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-br" | "-brief" | "--brief" => brief = true,
            "-4" => {}
            "-6" => return Ok(()),
            "-V" | "-Version" => {
                println!("ip utility (Redox netcfg) {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "-help" | "--help" => {
                println!("Usage: ip [-br] {{ addr | link | route }} ...");
                return Ok(());
            }
            other => return Err(format!("Option \"{}\" is unknown", other)),
        }
        i += 1;
    }
    let object = args.get(i).map(String::as_str).unwrap_or("");
    let rest = &args[(i + 1).min(args.len())..];
    let is = |full: &str| !object.is_empty() && full.starts_with(object);

    if is("address") {
        match rest.first().map(String::as_str) {
            Some("add" | "replace" | "change") => {
                let words: Vec<&str> = rest[1..].iter().map(String::as_str).collect();
                let (cidr, dev) = match words.as_slice() {
                    [cidr, "dev", dev] | ["dev", dev, cidr] => (*cidr, *dev),
                    _ => return Err("usage: ip addr add ADDR/LEN dev NAME".into()),
                };
                if !cidr.contains('/') {
                    return Err("give the prefix length: ADDR/LEN".into());
                }
                write(&format!("ifaces/{}/addr/set", dev), cidr)
            }
            _ => show(true, brief, dev_arg(rest)?),
        }
    } else if is("link") {
        match rest.first().map(String::as_str) {
            Some("set") => {
                let words: Vec<&str> = rest[1..].iter().map(String::as_str).collect();
                match words.as_slice() {
                    ["dev", dev, "address", mac] | [dev, "address", mac] => {
                        write(&format!("ifaces/{}/mac", dev), mac)
                    }
                    [_, .., "up"] | [_, .., "down"] => {
                        Err("netstack cannot bring interfaces up or down".into())
                    }
                    _ => Err("usage: ip link set dev NAME address MAC".into()),
                }
            }
            _ => show(false, brief, dev_arg(rest)?),
        }
    } else if is("route") {
        match rest.first().map(String::as_str) {
            None | Some("show" | "list") => routes(),
            Some("add" | "replace") => {
                let words: Vec<&str> = rest[1..].iter().map(String::as_str).collect();
                match words.as_slice() {
                    [dest, "via", gw, ..] => write("route/add", &format!("{} via {}", dest, gw)),
                    _ => Err("usage: ip route add default|ADDR/LEN via GATEWAY".into()),
                }
            }
            Some("del" | "delete") => {
                let dest = match rest.get(1).map(String::as_str) {
                    Some("default") => "0.0.0.0/0",
                    Some(d) => d,
                    None => return Err("usage: ip route del default|ADDR/LEN".into()),
                };
                write("route/rm", dest)
            }
            Some(other) => Err(format!("Command \"{}\" is unknown", other)),
        }
    } else if object.is_empty() {
        Err("Usage: ip [-br] { addr | link | route } ...".into())
    } else {
        Err(format!(
            "Object \"{}\" is unknown, try \"ip help\".",
            object
        ))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("{}", msg);
            ExitCode::from(if msg.starts_with("Usage") { 255 } else { 2 })
        }
    }
}
