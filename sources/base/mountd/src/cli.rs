//! The familiar command names, for which mountd is also installed:
//!
//!   mount                      list mounted file systems
//!   mount [-r|-o ro] VOLUME    mount a volume (at /scheme/media.ID)
//!   umount VOLUME|MOUNTPOINT   unmount it
//!   lsblk                      disks, partitions, file systems, mounts
//!
//! VOLUME is a mountd id (sdmmc-0p0) or a device (/scheme/disk.sdmmc/0p0,
//! or disk.sdmmc/0p0 as lsblk names it). Mount points are not chosen:
//! mountd serves each volume at /scheme/media.ID.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::process;

use super::{is_removable, list_dir, probe};

/// Exit status of mount/umount when the operation fails (util-linux).
const EXIT_FAIL: i32 = 32;

struct Entry {
    id: String,
    device: String,
    fstype: String,
    label: String,
    mountpoint: Option<String>,
}

fn volumes() -> Vec<Entry> {
    let text = std::fs::read_to_string("/scheme/mount/list").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            (f.len() >= 6).then(|| Entry {
                id: f[0].to_string(),
                device: f[1].to_string(),
                fstype: f[2].to_string(),
                label: f[4].to_string(),
                mountpoint: (f[5] != "-").then(|| f[5].to_string()),
            })
        })
        .collect()
}

fn find<'a>(volumes: &'a [Entry], name: &str) -> Option<&'a Entry> {
    let name = name.trim_end_matches('/');
    let device = if name.starts_with("disk.") {
        format!("/scheme/{name}")
    } else {
        name.to_string()
    };
    volumes.iter().find(|v| {
        v.id == name || v.device == device || v.mountpoint.as_deref() == Some(name)
    })
}

fn ctl(line: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/scheme/mount/ctl")?
        .write_all(line.as_bytes())
}

fn boot_env(key: &str) -> Option<String> {
    let text = std::fs::read_to_string("/scheme/sys/env").ok()?;
    text.lines().find_map(|l| {
        l.strip_prefix(key)
            .and_then(|r| r.strip_prefix('='))
            .map(|v| v.trim().to_string())
    })
}

/// What a partition of a system (not removable) disk holds.
enum Probe {
    Fs(&'static str, String, Option<[u8; 16]>),
    /// Opened by someone else (the disk driver locks a partition in use).
    Busy,
    Unknown,
}

fn probe_device(path: &str) -> Probe {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(libc::ENOLCK) => return Probe::Busy,
        Err(_) => return Probe::Unknown,
    };
    let mut head = [0u8; 4096];
    if file.read_exact(&mut head).is_err() {
        return Probe::Unknown;
    }
    let (fstype, label) = probe(&head);
    let uuid = (fstype == "redoxfs").then(|| head[16..32].try_into().unwrap());
    Probe::Fs(fstype, label, uuid)
}

fn uuid_string(u: &[u8; 16]) -> String {
    let mut s = String::new();
    for (i, b) in u.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s += &format!("{b:02x}");
    }
    s
}

struct Row {
    name: String,
    device: String,
    size: Option<u64>,
    kind: &'static str,
    fstype: String,
    label: String,
    mountpoint: String,
    busy: bool,
    last: bool,
}

/// All disks and partitions. The root file system's device is the system
/// partition with the boot's RedoxFS UUID, or else the one busy system
/// partition (it can't be read while the root file system has it open).
fn block_devices() -> Vec<Row> {
    let mounted = volumes();
    let root_uuid = boot_env("REDOXFS_UUID");
    let mut rows = Vec::new();
    for scheme in list_dir("/scheme") {
        if !scheme.starts_with("disk.") {
            continue;
        }
        let names = list_dir(&format!("/scheme/{scheme}"));
        let disks: Vec<&String> = names.iter().filter(|n| !n.contains('p')).collect();
        for disk in disks {
            let parts: Vec<&String> = names
                .iter()
                .filter(|n| {
                    n.strip_prefix(disk.as_str())
                        .and_then(|r| r.strip_prefix('p'))
                        .is_some_and(|r| r.parse::<u32>().is_ok())
                })
                .collect();
            let mut devices = vec![(format!("{scheme}/{disk}"), "disk", false)];
            for (i, p) in parts.iter().enumerate() {
                devices.push((format!("{scheme}/{p}"), "part", i + 1 == parts.len()));
            }
            for (name, kind, last) in devices {
                let device = format!("/scheme/{name}");
                let size = std::fs::metadata(&device).ok().map(|m| m.len());
                let mut row = Row {
                    name,
                    device,
                    size,
                    kind,
                    fstype: String::new(),
                    label: String::new(),
                    mountpoint: String::new(),
                    busy: false,
                    last,
                };
                if let Some(v) = mounted.iter().find(|v| v.device == row.device) {
                    row.fstype = v.fstype.clone();
                    row.label = v.label.clone();
                    row.mountpoint = v.mountpoint.clone().unwrap_or_default();
                } else if !is_removable(&scheme) && (kind == "part" || parts.is_empty()) {
                    match probe_device(&row.device) {
                        Probe::Fs(fstype, label, uuid) => {
                            row.fstype = fstype.to_string();
                            row.label = label;
                            if uuid.is_some_and(|u| Some(uuid_string(&u)) == root_uuid) {
                                row.mountpoint = "/".to_string();
                            }
                        }
                        Probe::Busy => row.busy = true,
                        Probe::Unknown => {}
                    }
                }
                rows.push(row);
            }
        }
    }
    if root_uuid.is_some() && !rows.iter().any(|r| r.mountpoint == "/") {
        let mut busy = rows.iter_mut().filter(|r| r.busy);
        if let (Some(root), None) = (busy.next(), busy.next()) {
            root.fstype = "redoxfs".to_string();
            root.mountpoint = "/".to_string();
        }
    }
    rows
}

fn human(size: Option<u64>) -> String {
    let Some(size) = size else {
        return "?".to_string();
    };
    let units = ["B", "K", "M", "G", "T", "P"];
    let mut value = size as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 10.0 && value.fract() < 0.05 {
        format!("{value:.0}{}", units[unit])
    } else {
        format!("{value:.1}{}", units[unit])
    }
}

pub fn lsblk(args: &[String]) -> ! {
    if let Some(arg) = args.first() {
        if arg == "-h" || arg == "--help" {
            println!("Usage: lsblk\n\nList disks and partitions: size, file system, label and mount point.");
            process::exit(0);
        }
        eprintln!("lsblk: unrecognized argument '{arg}'");
        process::exit(1);
    }
    let rows = block_devices();
    let names: Vec<String> = rows
        .iter()
        .map(|r| match r.kind {
            "disk" => r.name.clone(),
            _ => {
                let short = r.name.rsplit('/').next().unwrap_or(&r.name);
                format!("{}{short}", if r.last { "└─" } else { "├─" })
            }
        })
        .collect();
    let sizes: Vec<String> = rows.iter().map(|r| human(r.size)).collect();
    let w_name = names.iter().map(|n| n.chars().count()).max().unwrap_or(0).max(4);
    let w_size = sizes.iter().map(String::len).max().unwrap_or(0).max(4);
    let w_fs = rows.iter().map(|r| r.fstype.len()).max().unwrap_or(0).max(6);
    let w_label = rows.iter().map(|r| r.label.chars().count()).max().unwrap_or(0).max(5);
    println!(
        "{:<w_name$} {:>w_size$} TYPE {:<w_fs$} {:<w_label$} MOUNTPOINT",
        "NAME", "SIZE", "FSTYPE", "LABEL"
    );
    for ((r, name), size) in rows.iter().zip(&names).zip(&sizes) {
        let pad = w_name - name.chars().count();
        let line = format!(
            "{name}{:pad$} {size:>w_size$} {:<4} {:<w_fs$} {:<w_label$} {}",
            "", r.kind, r.fstype, r.label, r.mountpoint
        );
        println!("{}", line.trim_end());
    }
    process::exit(0);
}

const MOUNT_HELP: &str = "Usage:
 mount                      list mounted file systems
 mount [-r | -o ro] VOLUME  mount VOLUME at /scheme/media.ID

VOLUME is a mountd id (see `mountd list`) or a device such as
/scheme/disk.sdmmc/0p0 (`lsblk` lists them). The file system type is
detected; mount points are chosen by mountd.";

pub fn mount(args: &[String]) -> ! {
    let mut read_only = false;
    let mut operands = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-r" | "--read-only" => read_only = true,
            "-w" | "--rw" | "--read-write" => read_only = false,
            "-o" | "--options" | "-t" | "--types" => {
                i += 1;
                let Some(value) = args.get(i) else {
                    eprintln!("mount: option '{arg}' requires an argument");
                    process::exit(1);
                };
                if arg == "-o" || arg == "--options" {
                    for opt in value.split(',') {
                        match opt {
                            "ro" => read_only = true,
                            "rw" => read_only = false,
                            "defaults" | "" => {}
                            other => {
                                eprintln!("mount: option '{other}' is not supported");
                                process::exit(1);
                            }
                        }
                    }
                }
            }
            "-h" | "--help" => {
                println!("{MOUNT_HELP}");
                process::exit(0);
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                eprintln!("mount: unrecognized option '{arg}'\n{MOUNT_HELP}");
                process::exit(1);
            }
            _ => operands.push(arg),
        }
        i += 1;
    }
    let volumes = volumes();
    match operands.as_slice() {
        [] => {
            let root = block_devices()
                .into_iter()
                .find(|r| r.mountpoint == "/")
                .map(|r| r.device);
            println!("{} on / type redoxfs", root.as_deref().unwrap_or("redoxfs"));
            for v in &volumes {
                if let Some(mp) = &v.mountpoint {
                    println!("{} on {mp} type {}", v.device, v.fstype);
                }
            }
        }
        [name] => {
            let Some(v) = find(&volumes, name) else {
                eprintln!("mount: {name}: no such volume (`lsblk` lists the disks)");
                process::exit(EXIT_FAIL);
            };
            if let Some(mp) = &v.mountpoint {
                eprintln!("mount: {name}: already mounted at {mp}");
                process::exit(EXIT_FAIL);
            }
            let line = format!("mount {}{}", v.id, if read_only { " ro" } else { "" });
            if let Err(err) = ctl(&line) {
                eprintln!("mount: {name}: {err}");
                process::exit(EXIT_FAIL);
            }
            if let Some(mp) = find(&self::volumes(), &v.id).and_then(|v| v.mountpoint.clone()) {
                println!("mounted at {mp}");
            }
        }
        _ => {
            eprintln!(
                "mount: a mount point can't be chosen: mountd serves VOLUME at /scheme/media.ID"
            );
            process::exit(1);
        }
    }
    process::exit(0);
}

pub fn umount(args: &[String]) -> ! {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("Usage: umount VOLUME|MOUNTPOINT...");
        process::exit(if args.is_empty() { 1 } else { 0 });
    }
    let volumes = volumes();
    let mut status = 0;
    for name in args {
        if name.starts_with('-') {
            eprintln!("umount: unrecognized option '{name}'");
            process::exit(1);
        }
        if name.trim_end_matches('/').is_empty() {
            eprintln!("umount: /: the root file system can't be unmounted");
            status = EXIT_FAIL;
            continue;
        }
        let Some(v) = find(&volumes, name) else {
            eprintln!("umount: {name}: not mounted");
            status = EXIT_FAIL;
            continue;
        };
        if v.mountpoint.is_none() {
            eprintln!("umount: {name}: not mounted");
            status = EXIT_FAIL;
            continue;
        }
        if let Err(err) = ctl(&format!("unmount {}", v.id)) {
            let err = if err.kind() == ErrorKind::PermissionDenied {
                "only the user who mounted it or root may unmount it".to_string()
            } else {
                err.to_string()
            };
            eprintln!("umount: {name}: {err}");
            status = EXIT_FAIL;
        }
    }
    process::exit(status);
}
