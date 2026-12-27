//! mountd: removable media and data disks, mounted only when a user asks.
//!
//! The daemon watches the removable disk schemes (SD cards, USB storage) and
//! NVMe disks (never the system disk, which is eMMC or SATA/virtio),
//! works out which volumes they hold and what is on them, and serves
//! /scheme/mount:
//!
//!   /scheme/mount/list   one line per volume, tab separated:
//!                        id, device, type, size in bytes, label, mount point
//!                        ("-" when not mounted)
//!   /scheme/mount/ctl    write "mount ID", "mount ID ro" or "unmount ID"
//!
//! Any user may mount a volume; files then appear at /scheme/media.ID,
//! owned by that user where the file system has no owners of its own. Only
//! that user or root may unmount it. A volume whose card or stick is pulled
//! out is unmounted at once. FAT and ext2/3/4 are served by fsd, RedoxFS by
//! redoxfs.
//!
//! Run with arguments it is the command line client:
//!   mountd list | mountd mount ID [ro] | mountd unmount ID
//! and, installed under those names, as mount, umount and lsblk (cli.rs).

mod cli;

use std::fs::File;
use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::process::{self, Child, Command};
use std::time::{Duration, Instant};

use event::{EventFlags, RawEventQueue};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult, Socket};
use scheme_utils::{Blocking, FpathWriter, HandleMap};
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::error::*;
use syscall::flag::{MODE_DIR, MODE_FILE};
use syscall::schemev2::NewFdFlags;
use syscall::Stat;

const POLL_MS: i64 = 1000;
const MOUNT_TIMEOUT: Duration = Duration::from_secs(20);
const UNMOUNT_TIMEOUT: Duration = Duration::from_secs(10);

struct Mount {
    child: Child,
    scheme: String,
    uid: u32,
    read_only: bool,
}

struct Volume {
    id: String,
    device: String,
    /// A metadata-only handle, kept open to notice when the medium goes
    /// away: the disk driver makes handles to a removed disk fail even if
    /// another one shows up under the same name. Unlike a normal open it
    /// does not lock the volume against the file system daemon.
    watch: libredox::Fd,
    fstype: &'static str,
    label: String,
    size: u64,
    mount: Option<Mount>,
}

impl Volume {
    fn mountable(&self) -> bool {
        matches!(
            self.fstype,
            "fat12" | "fat16" | "fat32" | "exfat" | "ext2" | "ext3" | "ext4" | "redoxfs"
        )
    }
}

fn is_removable(scheme: &str) -> bool {
    scheme == "disk.sdmmc" || scheme.starts_with("disk.usb-") || is_nvme(scheme)
}

/// NVMe disks: disk.pci-0000-01-00.0-nvme.
fn is_nvme(scheme: &str) -> bool {
    scheme.starts_with("disk.pci-") && scheme.ends_with("-nvme")
}

/// A short name for a disk scheme, usable in ids and scheme names:
/// disk.sdmmc -> "sdmmc", disk.usb-usb.fe900000_xhci+2-scsi -> "usb2",
/// disk.pci-0000-01-00.0-nvme -> "nvme1" (the PCI bus number).
fn short_name(scheme: &str) -> String {
    let name = scheme.trim_start_matches("disk.");
    if is_nvme(scheme) {
        if let Some(bus) = name.split('-').nth(2).and_then(|b| u8::from_str_radix(b, 16).ok()) {
            return format!("nvme{bus}");
        }
    }
    if let Some(rest) = name.strip_prefix("usb-") {
        if let Some(port) = rest.rsplit('+').next().and_then(|p| p.split('-').next()) {
            if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
                return format!("usb{port}");
            }
        }
    }
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn list_dir(path: &str) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = dir
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Devices that may hold a file system: partitions, or a whole disk that
/// has no partition table.
fn candidate_devices() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for scheme in list_dir("/scheme") {
        if !is_removable(&scheme) {
            continue;
        }
        let short = short_name(&scheme);
        let entries = list_dir(&format!("/scheme/{scheme}"));
        for disk in entries.iter().filter(|e| !e.contains('p')) {
            let parts: Vec<&String> = entries
                .iter()
                .filter(|e| e.strip_prefix(disk.as_str()).map_or(false, |r| r.starts_with('p')))
                .collect();
            if parts.is_empty() {
                out.push((format!("{short}-{disk}"), format!("/scheme/{scheme}/{disk}")));
            } else {
                for part in parts {
                    out.push((format!("{short}-{part}"), format!("/scheme/{scheme}/{part}")));
                }
            }
        }
    }
    out
}

fn trim_label(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// Recognizes the file system from the first 4 KiB of a volume.
fn probe(head: &[u8; 4096]) -> (&'static str, String) {
    let le16 = |o: usize| u16::from_le_bytes([head[o], head[o + 1]]);
    let le32 = |o: usize| u32::from_le_bytes(head[o..o + 4].try_into().unwrap());
    if &head[0..8] == b"RedoxFS\0" {
        return ("redoxfs", String::new());
    }
    if le16(1024 + 0x38) == 0xEF53 {
        let compat = le32(1024 + 0x5c);
        let incompat = le32(1024 + 0x60);
        let kind = if incompat & (0x40 | 0x80 | 0x200) != 0 {
            "ext4"
        } else if compat & 0x4 != 0 {
            "ext3"
        } else {
            "ext2"
        };
        return (kind, trim_label(&head[1024 + 0x78..1024 + 0x88]));
    }
    if &head[3..11] == b"EXFAT   " {
        return ("exfat", String::new());
    }
    if &head[3..11] == b"NTFS    " {
        return ("ntfs", String::new());
    }
    let bps = le16(11);
    let spc = head[13];
    if head[510] == 0x55
        && head[511] == 0xAA
        && matches!(bps, 512 | 1024 | 2048 | 4096)
        && spc.is_power_of_two()
        && le16(14) != 0
        && matches!(head[16], 1 | 2)
    {
        let root_entries = le16(17) as u32;
        let total = if le16(19) != 0 { le16(19) as u32 } else { le32(32) };
        let fat_size = if le16(22) != 0 { le16(22) as u32 } else { le32(36) };
        let root_sectors = (root_entries * 32).div_ceil(bps as u32);
        let data = total.saturating_sub(le16(14) as u32 + head[16] as u32 * fat_size + root_sectors);
        let clusters = data / spc as u32;
        let (kind, label) = if root_entries == 0 && le16(22) == 0 {
            ("fat32", &head[71..82])
        } else if clusters < 4085 {
            ("fat12", &head[43..54])
        } else {
            ("fat16", &head[43..54])
        };
        let label = trim_label(label);
        let label = if label == "NO NAME" { String::new() } else { label };
        return (kind, label);
    }
    ("unknown", String::new())
}

/// exFAT keeps its label in a Volume Label entry (type 0x83) of the root
/// directory; this looks for it in the root's first cluster.
fn exfat_label(f: &mut File, boot: &[u8]) -> std::io::Result<String> {
    use std::io::{Seek, SeekFrom};
    let le32 = |o: usize| u32::from_le_bytes(boot[o..o + 4].try_into().unwrap()) as u64;
    let sector_shift = boot[108] as u64;
    let cluster_shift = sector_shift + boot[109] as u64;
    let root = le32(96);
    if !(9..=12).contains(&sector_shift) || cluster_shift > 25 || root < 2 {
        return Ok(String::new());
    }
    let offset = (le32(88) << sector_shift) + ((root - 2) << cluster_shift);
    let mut dir = vec![0u8; (1usize << cluster_shift).min(64 * 1024)];
    f.seek(SeekFrom::Start(offset))?;
    f.read_exact(&mut dir)?;
    for entry in dir.chunks_exact(32) {
        match entry[0] {
            0x00 => break,
            0x83 => {
                let len = (entry[1] as usize).min(11);
                let chars: Vec<u16> = entry[2..2 + len * 2]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                return Ok(String::from_utf16_lossy(&chars));
            }
            _ => {}
        }
    }
    Ok(String::new())
}

fn stat_size(fd: &libredox::Fd) -> Option<u64> {
    fd.stat().ok().map(|st| st.st_size as u64)
}

fn open_volume(id: String, device: String) -> Option<Volume> {
    let watch = libredox::Fd::open(
        &device,
        syscall::flag::O_STAT as i32 | libredox::flag::O_CLOEXEC,
        0,
    )
    .ok()?;
    let size = stat_size(&watch)?;
    let mut head = [0u8; 4096];
    // Opened only for the moment it takes to look at the start: a mounted
    // volume is held by its file system.
    let probed = File::open(&device).and_then(|mut f| {
        f.read_exact(&mut head)?;
        let (fstype, mut label) = probe(&head);
        if fstype == "exfat" {
            label = exfat_label(&mut f, &head).unwrap_or_default();
        }
        Ok((fstype, label))
    });
    let (fstype, label) = match probed {
        Ok(found) if size >= head.len() as u64 => found,
        // The disk driver gives a partition to one user at a time: this one
        // is already served by a file system mountd did not start (the
        // system's own, on an NVMe system disk).
        Err(e) if e.raw_os_error() == Some(syscall::ENOLCK) => {
            log::info!("mountd: {id} ({device}) is in use by another file system, not offered");
            return None;
        }
        _ => ("unknown", String::new()),
    };
    log::info!("mountd: found {id} ({device}): {fstype} {label:?}");
    Some(Volume {
        id,
        device,
        watch,
        fstype,
        label,
        size,
        mount: None,
    })
}

fn signal(child: &Child, sig: i32) {
    unsafe {
        libc::kill(child.id() as libc::pid_t, sig);
    }
}

/// Removes a scheme name from the namespace. A scheme whose daemon has
/// exited stays registered (and unusable) until this is done, and its name
/// could not be registered again by the next mount.
fn unregister(scheme: &str) {
    // A daemon that exits cleanly usually takes its name with it.
    if !list_dir("/scheme").iter().any(|name| name == scheme) {
        return;
    }
    let Ok(ns) = libredox::call::getns() else {
        return;
    };
    let path = format!("/scheme/{scheme}");
    let meta = [syscall::flag::StdFsCallKind::Unlinkat as u64, 0, 0];
    let _ = libredox::call::call_wo(
        ns,
        path.as_bytes(),
        syscall::CallFlags::STD_FS | syscall::CallFlags::WRITE,
        &meta,
    );
}

/// Asks the file system daemon to write everything back and exit, then
/// takes its name out of the namespace.
fn stop(mount: &mut Mount) {
    stop_daemon(mount);
    unregister(&mount.scheme);
}

fn stop_daemon(mount: &mut Mount) {
    let start = Instant::now();
    signal(&mount.child, libc::SIGTERM);
    loop {
        match mount.child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {}
        }
        if start.elapsed() > UNMOUNT_TIMEOUT {
            log::warn!("mountd: {} did not stop, killing it", mount.scheme);
            signal(&mount.child, libc::SIGKILL);
            let _ = mount.child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct MountScheme {
    volumes: Vec<Volume>,
    handles: HandleMap<Handle>,
}

enum Handle {
    Root,
    List(Vec<u8>),
    Ctl { uid: u32, gid: u32 },
}

impl MountScheme {
    fn listing(&self) -> Vec<u8> {
        let mut out = String::new();
        for v in &self.volumes {
            let mp = match &v.mount {
                Some(m) => format!("/scheme/{}{}", m.scheme, if m.read_only { " ro" } else { "" }),
                None => "-".to_string(),
            };
            let label = v.label.replace(['\t', '\n'], " ");
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                v.id, v.device, v.fstype, v.size, label, mp
            ));
        }
        out.into_bytes()
    }

    fn scan(&mut self) {
        // Media that went away, or daemons that died on their own.
        let mut i = 0;
        while i < self.volumes.len() {
            let v = &mut self.volumes[i];
            if let Some(m) = &mut v.mount {
                if let Ok(Some(status)) = m.child.try_wait() {
                    log::warn!("mountd: {} exited ({status})", m.scheme);
                    unregister(&m.scheme);
                    v.mount = None;
                }
            }
            if stat_size(&v.watch).is_none() {
                log::info!("mountd: {} removed", v.id);
                if let Some(mut m) = v.mount.take() {
                    log::warn!("mountd: {} was still mounted at /scheme/{}", v.id, m.scheme);
                    stop(&mut m);
                }
                self.volumes.remove(i);
                continue;
            }
            i += 1;
        }
        for (id, device) in candidate_devices() {
            if self.volumes.iter().any(|v| v.device == device) {
                continue;
            }
            if let Some(v) = open_volume(id, device) {
                self.volumes.push(v);
            }
        }
    }

    fn find(&mut self, id: &str) -> Result<&mut Volume> {
        self.volumes
            .iter_mut()
            .find(|v| v.id == id || v.device == id)
            .ok_or(Error::new(ENOENT))
    }

    fn mount(&mut self, id: &str, uid: u32, gid: u32, read_only: bool) -> Result<()> {
        // Pick up media inserted since the last poll.
        self.scan();
        let v = self.find(id)?;
        if v.mount.is_some() {
            return Err(Error::new(EBUSY));
        }
        if !v.mountable() {
            return Err(Error::new(EOPNOTSUPP));
        }
        // redoxfs has no read-only mode: refuse rather than mount it writable.
        if read_only && v.fstype == "redoxfs" {
            return Err(Error::new(EOPNOTSUPP));
        }
        // fsd only reads ext2/3/4.
        let read_only = read_only || v.fstype.starts_with("ext");
        let scheme = format!("media.{}", v.id);
        // Left over if a daemon died on its own.
        unregister(&scheme);
        let mut cmd = if v.fstype == "redoxfs" {
            let mut cmd = Command::new("/usr/bin/redoxfs");
            cmd.arg("--no-daemon");
            cmd
        } else {
            let mut cmd = Command::new("/usr/bin/fsd");
            if read_only {
                cmd.arg("--ro");
            }
            cmd.args(["--uid", &uid.to_string(), "--gid", &gid.to_string()]);
            cmd
        };
        cmd.arg(&v.device).arg(&scheme);
        let mut child = cmd.spawn().map_err(|err| {
            log::error!("mountd: cannot start file system for {}: {err}", v.id);
            Error::new(EIO)
        })?;
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                log::error!("mountd: mounting {} failed ({status})", v.id);
                return Err(Error::new(EIO));
            }
            if std::fs::metadata(format!("/scheme/{scheme}")).is_ok() {
                break;
            }
            if start.elapsed() > MOUNT_TIMEOUT {
                log::error!("mountd: {} did not come up", v.id);
                signal(&child, libc::SIGKILL);
                let _ = child.wait();
                return Err(Error::new(ETIMEDOUT));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        log::info!("mountd: mounted {} ({}) at /scheme/{scheme} for uid {uid}", v.id, v.fstype);
        v.mount = Some(Mount {
            child,
            scheme,
            uid,
            read_only,
        });
        Ok(())
    }

    fn unmount(&mut self, id: &str, uid: u32) -> Result<()> {
        let v = self.find(id)?;
        let Some(m) = &mut v.mount else {
            return Err(Error::new(EINVAL));
        };
        if uid != 0 && uid != m.uid {
            return Err(Error::new(EPERM));
        }
        stop(m);
        log::info!("mountd: unmounted {}", v.id);
        v.mount = None;
        Ok(())
    }

    fn command(&mut self, line: &str, uid: u32, gid: u32) -> Result<()> {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["mount", id] => self.mount(id, uid, gid, false),
            ["mount", id, "ro"] => self.mount(id, uid, gid, true),
            ["unmount" | "umount", id] => self.unmount(id, uid),
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn shutdown(&mut self) {
        for v in &mut self.volumes {
            if let Some(mut m) = v.mount.take() {
                stop(&mut m);
            }
        }
    }
}

impl SchemeSync for MountScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.handles.insert(Handle::Root))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.handles.get(dirfd)?, Handle::Root) {
            return Err(Error::new(EACCES));
        }
        let handle = match path.trim_matches('/') {
            "" => Handle::Root,
            "list" => Handle::List(self.listing()),
            "ctl" => Handle::Ctl {
                uid: ctx.uid,
                gid: ctx.gid,
            },
            _ => return Err(Error::new(ENOENT)),
        };
        Ok(OpenResult::ThisScheme {
            number: self.handles.insert(handle),
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match self.handles.get(id)? {
            Handle::List(data) => {
                let start = (offset as usize).min(data.len());
                let n = (data.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&data[start..start + n]);
                Ok(n)
            }
            Handle::Root => Err(Error::new(EISDIR)),
            Handle::Ctl { .. } => Err(Error::new(EBADF)),
        }
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let Handle::Ctl { uid, gid } = *self.handles.get(id)? else {
            return Err(Error::new(EBADF));
        };
        let line = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
        self.command(line, uid, gid)?;
        Ok(buf.len())
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        match self.handles.get(id)? {
            Handle::List(data) => Ok(data.len() as u64),
            _ => Ok(0),
        }
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let (mode, size) = match self.handles.get(id)? {
            Handle::Root => (MODE_DIR | 0o555, 0),
            Handle::List(data) => (MODE_FILE | 0o444, data.len() as u64),
            Handle::Ctl { .. } => (MODE_FILE | 0o222, 0),
        };
        *stat = Stat {
            st_mode: mode,
            st_size: size,
            ..Default::default()
        };
        Ok(())
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let name = match self.handles.get(id)? {
            Handle::Root => "",
            Handle::List(_) => "list",
            Handle::Ctl { .. } => "ctl",
        };
        FpathWriter::with(buf, "mount", |w| {
            w.push_str(name);
            Ok(())
        })
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        if !matches!(self.handles.get(id)?, Handle::Root) {
            return Err(Error::new(ENOTDIR));
        }
        for (i, name) in ["list", "ctl"].iter().enumerate().skip(opaque_offset as usize) {
            buf.entry(DirEntry {
                inode: i as u64 + 1,
                next_opaque_id: i as u64 + 1,
                name,
                kind: DirentKind::Regular,
            })?;
        }
        Ok(buf)
    }

    fn on_close(&mut self, id: usize) {
        self.handles.remove(id);
    }
}

fn daemon(daemon: daemon::SchemeDaemon) -> ! {
    let socket = Socket::nonblock().expect("mountd: failed to create socket");
    let mut scheme = MountScheme {
        volumes: Vec::new(),
        handles: HandleMap::new(),
    };
    scheme.scan();
    let mut handler = Blocking::new(&socket, 16);
    daemon
        .ready_sync_scheme(&socket, &mut scheme)
        .expect("mountd: failed to register scheme");

    let timer = libredox::Fd::open(
        &format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC),
        libredox::flag::O_CLOEXEC | libredox::flag::O_RDWR | libredox::flag::O_NONBLOCK,
        0,
    )
    .expect("mountd: no timer");
    let arm = |fd: &libredox::Fd| {
        let mut t = syscall::data::TimeSpec::default();
        if fd.read(&mut t).is_ok() {
            let ns = i64::from(t.tv_nsec) + POLL_MS * 1_000_000;
            t.tv_sec += ns / 1_000_000_000;
            t.tv_nsec = (ns % 1_000_000_000) as i32;
            let _ = fd.write(&t);
        }
    };
    let queue = RawEventQueue::new().expect("mountd: no event queue");
    queue
        .subscribe(socket.inner().raw(), 0, EventFlags::READ)
        .expect("mountd: cannot watch scheme");
    queue
        .subscribe(timer.raw(), 1, EventFlags::READ)
        .expect("mountd: cannot watch timer");
    arm(&timer);

    loop {
        let event = queue.next_event().expect("mountd: event queue failed");
        if event.user_data == 1 {
            arm(&timer);
            scheme.scan();
            continue;
        }
        loop {
            match handler.process_requests_nonblocking(&mut scheme) {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => break,
                Err(err) => {
                    log::error!("mountd: scheme error: {err}");
                    scheme.shutdown();
                    process::exit(1);
                }
            }
        }
    }
}

fn client(args: &[String]) -> ! {
    let fail = |msg: String| -> ! {
        eprintln!("mountd: {msg}");
        process::exit(1);
    };
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => {
            let text = std::fs::read_to_string("/scheme/mount/list")
                .unwrap_or_else(|err| fail(format!("cannot read the volume list: {err}")));
            println!("{:<20} {:<8} {:>9}  {:<16} MOUNTED AT", "ID", "TYPE", "SIZE", "LABEL");
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 6 {
                    continue;
                }
                let size = f[3].parse::<u64>().unwrap_or(0);
                let size = if size >= 1 << 30 {
                    format!("{:.1} GiB", size as f64 / (1u64 << 30) as f64)
                } else {
                    format!("{} MiB", size >> 20)
                };
                println!("{:<20} {:<8} {:>9}  {:<16} {}", f[0], f[2], size, f[4], f[5]);
            }
        }
        ["mount", id] | ["mount", id, "ro"] | ["unmount" | "umount", id] => {
            let mut ctl = std::fs::OpenOptions::new()
                .write(true)
                .open("/scheme/mount/ctl")
                .unwrap_or_else(|err| fail(format!("cannot reach mountd: {err}")));
            let line = args.join(" ");
            if let Err(err) = ctl.write_all(line.as_bytes()) {
                fail(format!("{line}: {err}"));
            }
            if args[0] == "mount" {
                let list = std::fs::read_to_string("/scheme/mount/list").unwrap_or_default();
                for line in list.lines() {
                    let f: Vec<&str> = line.split('\t').collect();
                    if f.len() >= 6 && (f[0] == *id || f[1] == *id) {
                        println!("mounted at {}", f[5]);
                    }
                }
            }
        }
        _ => {
            eprintln!("usage: mountd list | mountd mount ID [ro] | mountd unmount ID");
            process::exit(2);
        }
    }
    process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let argv0 = std::env::args().next().unwrap_or_default();
    match argv0.rsplit('/').next() {
        Some("mount") => cli::mount(&args),
        Some("umount") => cli::umount(&args),
        Some("lsblk") => cli::lsblk(&args),
        _ => {}
    }
    if !args.is_empty() {
        client(&args);
    }
    env_logger::init();
    daemon::SchemeDaemon::new(daemon);
}

#[cfg(test)]
mod exfat_tests {
    use super::*;

    #[test]
    fn exfat_label_from_root_directory() {
        let path = std::env::temp_dir().join(format!("mountd-exfat-{}.img", std::process::id()));
        File::create(&path).unwrap().set_len(32 << 20).unwrap();
        let made = std::process::Command::new("mkfs.exfat")
            .args(["-q", "-L", "Ünï Label"])
            .arg(&path)
            .status();
        if !matches!(made, Ok(s) if s.success()) {
            eprintln!("mkfs.exfat not available, skipping");
            let _ = std::fs::remove_file(&path);
            return;
        }
        let mut f = File::open(&path).unwrap();
        let mut head = [0u8; 4096];
        f.read_exact(&mut head).unwrap();
        assert_eq!(probe(&head).0, "exfat");
        assert_eq!(exfat_label(&mut f, &head).unwrap(), "Ünï Label");
        std::fs::remove_file(&path).unwrap();
    }
}
