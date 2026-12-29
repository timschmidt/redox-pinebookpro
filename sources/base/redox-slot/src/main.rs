//! A/B system slots.
//!
//! A disk with two system slots has the boot partition (GPT partition 1),
//! slot A (2) and slot B (3), each slot a complete RedoxFS system. The
//! bootloader boots the slot named in `redox/slot` on the boot partition
//! (see state.rs and the bootloader's slot.rs). Updates go into the slot
//! that is not running and are booted as a trial; the new system confirms
//! itself with `mark-good` (run by init late in boot), otherwise the
//! bootloader goes back to the old slot once the trial boots are used up.

/// `println!` without the panic when stdout is gone (`redox-slot status |
/// head`): the panic aborted the process and left the pipeline hanging, and
/// an install must not stop halfway because nobody reads its progress.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod copy;
mod esp;
mod gpt;
mod identity;
mod part;
mod state;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

use redoxfs::{BLOCK_SIZE, BlockAddr, BlockMeta, FileSystem, HEADER_RING, Header};

use crate::esp::Esp;
use crate::gpt::{Gpt, MIB_SECTORS, Migration, SECTOR};
use crate::part::Part;
use crate::state::{Slot, SlotState};

const USAGE: &str = "\
usage: redox-slot [--disk DISK] COMMAND

commands:
  status                      show the slots and the boot state
  try SLOT [--tries N]        boot SLOT (a or b) for the next N boots (default 3)
                              until it is confirmed with mark-good
  set-default SLOT            boot SLOT from now on
  mark-good                   confirm the running trial slot as the default
  stage IMAGE [--no-keep] [--keep-from DIR]
                              replace and verify the inactive slot as below,
                              leaving the boot partition unchanged
  install IMAGE [--tries N] [--no-keep] [--keep-from DIR]
                              put the system in IMAGE (a RedoxFS image or a
                              disk image with one) into the slot that is not
                              running, keep user data and settings (/home,
                              users, Wi-Fi networks) unless --no-keep, then
                              try it on the next boot; --keep-from: take
                              them from below DIR instead of /
  put SLOT FILE PATH          copy FILE of the running system to PATH in SLOT,
                              which must not be the running slot (to test a
                              kernel: put b kernel /usr/lib/boot/kernel, then
                              try b --tries 1). Read back regular files.
  compare SLOT FILE PATH      check that regular FILE has the same contents
                              as PATH in the unmounted slot (read-only)
  boot-ls [DIR]               list DIR on the boot partition (default: its root)
  boot-get PATH FILE          copy PATH on the boot partition to FILE
  boot-put FILE PATH          write FILE to PATH on the boot partition (shared
                              by both slots: keep a copy of what it replaces),
                              then read it back and compare
  migrate [--dry-run] [--if-requested] [--uuid UUID]
                              convert a disk with one RedoxFS system (boot
                              partition + root) into A/B slots: shrink the
                              root to slot A and copy it into a new slot B;
                              only while the root is not mounted (initfs).
                              --if-requested: only when REDOX_AB_MIGRATE is
                              set (to 1, or to dry-run)

DISK: the whole disk, e.g. /scheme/disk.emmc/0 (default: match the boot ESP).
      stage, install, put and mark-good require the running system's disk.";

/// Paths of the running system that `install` copies into the new slot.
const KEEP: &[&str] = &[
    "/home",
    "/etc/passwd",
    "/etc/shadow",
    "/etc/group",
    "/etc/hostname",
    "/etc/net/wifi.conf",
    // Bluetooth bonds (rk3399-btd)
    "/var/lib/bluetooth",
    // PCIe/NVMe probe state (pcid, nvmed): it describes the hardware, and a
    // new slot must not probe a device that hung the last boot again.
    "/var/lib/pcid",
    // OpenSSH: the host keys (clients would see a new host key after every
    // update otherwise) and whether sshd starts at boot.
    "/etc/ssh/ssh_host_ed25519_key",
    "/etc/ssh/ssh_host_ed25519_key.pub",
    "/etc/ssh/ssh_host_ecdsa_key",
    "/etc/ssh/ssh_host_ecdsa_key.pub",
    "/etc/ssh/ssh_host_rsa_key",
    "/etc/ssh/ssh_host_rsa_key.pub",
    "/etc/ssh/ssh_host_mldsa44_ed25519_key",
    "/etc/ssh/ssh_host_mldsa44_ed25519_key.pub",
    "/etc/ssh/sshd_enabled",
];

type Result<T> = std::result::Result<T, String>;

/// getrandom's custom backend (selected with `--cfg
/// getrandom_backend="custom"`, see the Makefile): its default on Redox
/// reads /dev/urandom, which the initfs does not have, and redoxfs needs
/// random bytes for new file systems (UUID).
#[cfg(target_os = "redox")]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(dest: *mut u8, len: usize) -> std::result::Result<(), getrandom::Error> {
    use std::io::Read;
    let buf = unsafe { std::slice::from_raw_parts_mut(dest, len) };
    fs::File::open("/scheme/rand")
        .and_then(|mut f| f.read_exact(buf))
        .map_err(|_| getrandom::Error::UNSUPPORTED)
}

fn main() {
    // redoxfs's async state machines are large and copying directory
    // trees nests them per directory level: more than the main thread's
    // stack holds on Redox.
    let worker = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(run)
        .unwrap_or_else(|e| die(&format!("cannot start: {e}")));
    if worker.join().is_err() {
        process::exit(1);
    }
}

fn run() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut disk = None;
    if let Some(i) = args.iter().position(|a| a == "--disk") {
        if args.get(i + 1).is_none_or(|v| v.is_empty() || v.starts_with('-')) {
            die("--disk needs a path");
        }
        disk = Some(PathBuf::from(args.remove(i + 1)));
        args.remove(i);
        if args.iter().any(|a| a == "--disk") {
            die("duplicate option --disk");
        }
    }
    let Some(cmd) = args.first().cloned() else {
        say!("{USAGE}");
        process::exit(1);
    };
    let rest = &args[1..];
    let result = match cmd.as_str() {
        "status" if rest.is_empty() => status(disk),
        "try" => try_slot(disk, rest),
        "set-default" => set_default(disk, rest),
        "mark-good" if rest.is_empty() => mark_good(disk),
        "status" | "mark-good" => Err(format!("{cmd} takes no arguments")),
        "stage" | "install" => install(disk, rest, cmd == "install"),
        "migrate" => migrate(disk, rest),
        "put" => put(disk, rest),
        "compare" => compare(disk, rest),
        "boot-ls" => boot_ls(disk, rest),
        "boot-get" => boot_get(disk, rest),
        "boot-put" => boot_put(disk, rest),
        "-h" | "--help" | "help" => {
            say!("{USAGE}");
            Ok(())
        }
        _ => Err(format!("unknown command {cmd:?}\n{USAGE}")),
    };
    if let Err(err) = result {
        die(&err);
    }
}

fn die(msg: &str) -> ! {
    eprintln!("redox-slot: {msg}");
    process::exit(1);
}

/// Parse all operands before opening a writable device. In particular, a
/// misspelt --dry-run must never turn a migration into a real one.
fn operands<'a>(
    args: &'a [String],
    options: &[&str],
    flags: &[&str],
) -> Result<Vec<&'a str>> {
    let mut seen = Vec::new();
    let mut positional = Vec::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if !arg.starts_with('-') {
            positional.push(arg);
            continue;
        }
        if seen.contains(&arg) {
            return Err(format!("duplicate option {arg}"));
        }
        seen.push(arg);
        if options.contains(&arg) {
            if iter.next().is_none_or(|v| v.is_empty() || v.starts_with('-')) {
                return Err(format!("{arg} needs a value"));
            }
        } else if !flags.contains(&arg) {
            return Err(format!("unknown option {arg}"));
        }
    }
    Ok(positional)
}

/// `--name VALUE` from `args`.
fn opt_value<'a>(args: &'a [String], name: &str) -> Result<Option<&'a str>> {
    match args.iter().position(|a| a == name) {
        Some(i) => args
            .get(i + 1)
            .map(|v| Some(v.as_str()))
            .ok_or_else(|| format!("{name} needs a value")),
        None => Ok(None),
    }
}

fn tries_arg(args: &[String]) -> Result<u32> {
    match opt_value(args, "--tries")? {
        Some(v) => match v.parse() {
            Ok(n) if n > 0 && n < 100 => Ok(n),
            _ => Err(format!("bad --tries {v:?}")),
        },
        None => Ok(3),
    }
}

fn slot_arg(args: &[String]) -> Result<Slot> {
    args.first()
        .and_then(|a| Slot::parse(a))
        .ok_or_else(|| "expected a slot: a or b".to_string())
}

/// A variable of the boot environment: the process environment, else the
/// kernel's (which has everything the bootloader passed).
fn boot_env(key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        return Some(v);
    }
    let text = fs::read_to_string("/scheme/sys/env").ok()?;
    text.lines().find_map(|l| {
        l.strip_prefix(key)
            .and_then(|r| r.strip_prefix('='))
            .map(|v| v.trim().to_string())
    })
}

fn running_slot() -> Option<Slot> {
    boot_env("REDOX_SLOT").and_then(|s| Slot::parse(&s))
}

fn boot_target() -> Result<identity::Target> {
    if running_slot().is_none() {
        return Ok(identity::Target::Any);
    }
    let id = boot_env(identity::KEY).as_deref().map(identity::parse).transpose()?;
    Ok(identity::Target::Boot(id))
}

fn trial_boot() -> bool {
    boot_env("REDOX_SLOT_TRIAL").as_deref() == Some("1")
}

fn random_guid() -> Result<[u8; 16]> {
    use std::io::Read;
    let mut g = [0u8; 16];
    let mut f = fs::File::open("/scheme/rand")
        .or_else(|_| fs::File::open("/dev/urandom"))
        .map_err(|e| format!("no random source: {e}"))?;
    f.read_exact(&mut g).map_err(|e| e.to_string())?;
    g[7] = (g[7] & 0x0f) | 0x40; // version 4 (mixed-endian GUID layout)
    g[8] = (g[8] & 0x3f) | 0x80;
    Ok(g)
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

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

/// The RedoxFS header at the start of `part`, if there is one.
fn redoxfs_header(part: &Part) -> Option<Header> {
    let mut best: Option<Header> = None;
    for block in 0..HEADER_RING {
        let mut header = Header::default();
        if part.read_exact_at(&mut header, block * BLOCK_SIZE).is_err() {
            return best;
        }
        if header.valid() && best.as_ref().is_none_or(|b| header.generation() > b.generation()) {
            best = Some(header);
        }
    }
    best
}

/// Whole disks of all disk schemes (`/scheme/disk.*/N`).
fn whole_disks() -> Vec<PathBuf> {
    let mut disks = Vec::new();
    let Ok(schemes) = fs::read_dir("/scheme") else {
        return disks;
    };
    let mut schemes: Vec<_> = schemes.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    schemes.sort();
    for scheme in schemes {
        let Some(name) = scheme.to_str() else { continue };
        if !name.starts_with("disk.") {
            continue;
        }
        let dir = Path::new("/scheme").join(name);
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        names.sort();
        disks.extend(names.into_iter().map(|n| dir.join(n)));
    }
    disks
}

/// A disk with A/B slots, reached through the driver's partition files
/// (`DISKpN`, usable while another partition is mounted) or, for disk
/// image files, through the partition table.
struct SlotDisk {
    disk: PathBuf,
}

impl SlotDisk {
    fn part_path(&self, index: usize) -> PathBuf {
        PathBuf::from(format!("{}p{index}", self.disk.display()))
    }

    /// GPT partition `number` (1-based).
    fn open_part(&self, number: usize, write: bool) -> io::Result<Part> {
        let path = self.part_path(number - 1);
        if path.exists() {
            return Part::open(&path, 0, None, write);
        }
        let mut whole = Part::open(&self.disk, 0, None, write)?;
        let gpt = Gpt::read(&mut whole)?;
        let entry = gpt
            .entries
            .get(number - 1)
            .filter(|e| e.is_used())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no partition {number}")))?;
        whole.slice(entry.start_bytes(), entry.len_bytes())
    }

    fn esp(&self, write: bool) -> Result<Esp> {
        let part = self
            .open_part(1, write)
            .map_err(|e| format!("{}: boot partition: {e}", self.disk.display()))?;
        Esp::open(part).map_err(|e| format!("{}: {e}", self.disk.display()))
    }

    fn state(&self) -> Result<SlotState> {
        self.esp(false)?
            .slot_state()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("{}: no A/B slots (no {})", self.disk.display(), esp::SLOT_PATH))
    }

    fn store(&self, state: &SlotState) -> Result<()> {
        let esp = self.esp(true)?;
        esp.store_slot_state(state).map_err(|e| e.to_string())?;
        esp.unmount().map_err(|e| e.to_string())
    }
}

/// An SD card and the internal disk can both have slots. Enumeration order
/// has no relationship to the firmware's boot order.
fn slot_disk(disk: Option<PathBuf>) -> Result<SlotDisk> {
    if let Some(disk) = disk {
        return Ok(SlotDisk { disk });
    }
    let mut candidates = Vec::new();
    for disk in whole_disks() {
        let sd = SlotDisk { disk };
        let Ok(esp) = sd.esp(false) else { continue };
        if matches!(esp.slot_state(), Ok(Some(_))) {
            let id = esp.disk_id().map_err(|e| format!("{}: {e}", sd.disk.display()))?;
            candidates.push((sd, id));
        }
    }
    boot_target()?.select(candidates).map_err(str::to_string)
}

fn matches_boot(sd: &SlotDisk) -> Result<bool> {
    Ok(boot_target()?.matches(sd.esp(false)?.disk_id().map_err(|e| e.to_string())?))
}

/// Even with --disk, the running slot only identifies a partition on
/// the boot disk. On another disk the same letter can mean anything.
fn running_disk(disk: Option<PathBuf>) -> Result<SlotDisk> {
    let sd = slot_disk(disk)?;
    if !matches_boot(&sd)? {
        return Err(format!("{}: not the boot disk", sd.disk.display()));
    }
    Ok(sd)
}

fn status(disk: Option<PathBuf>) -> Result<()> {
    let sd = slot_disk(disk)?;
    let state = sd.state()?;
    let running = if matches_boot(&sd)? { running_slot() } else { None };
    let trial = trial_boot();
    say!("disk: {}", sd.disk.display());
    match running {
        Some(s) => say!(
            "running: slot {s}{}",
            match (trial, state.try_slot == Some(s)) {
                (true, true) => " (trial boot, not confirmed yet)",
                (true, false) => " (trial boot, confirmed)",
                (false, _) => "",
            }
        ),
        None => say!("running: not booted from a slot on this disk"),
    }
    say!("default: slot {}", state.default);
    if let Some(t) = state.try_slot {
        say!("next boot: trial of slot {t} ({} boots left)", state.tries);
    }
    if let Some(f) = state.failed {
        say!("last trial that did not confirm: slot {f}");
    }
    for slot in [Slot::A, Slot::B] {
        let desc = if running == Some(slot) {
            "in use".to_string()
        } else {
            match sd.open_part(slot.partition(), false) {
                Ok(part) => match redoxfs_header(&part) {
                    Some(h) => format!(
                        "RedoxFS {} ({}, partition {})",
                        uuid_string(&h.uuid()),
                        gib(h.size()),
                        gib(part.len())
                    ),
                    None => format!("no system ({} partition)", gib(part.len())),
                },
                // The disk driver gives each partition to one user.
                Err(e) if e.raw_os_error() == Some(syscall::ENOLCK) => "in use (mounted)".to_string(),
                Err(e) => format!("cannot open: {e}"),
            }
        };
        say!("slot {slot} (partition {}): {desc}", slot.partition());
    }
    Ok(())
}

fn try_slot(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let paths = operands(args, &["--tries"], &[])?;
    let &[name] = paths.as_slice() else {
        return Err("try needs one SLOT".into());
    };
    let slot = Slot::parse(name).ok_or("expected a slot: a or b")?;
    let tries = tries_arg(args)?;
    let sd = slot_disk(disk)?;
    let mut state = sd.state()?;
    if state.default == slot {
        return Err(format!("slot {slot} is already the default"));
    }
    state.try_slot = Some(slot);
    state.tries = tries;
    if state.failed == Some(slot) {
        state.failed = None;
    }
    sd.store(&state)?;
    say!("redox-slot: the next {tries} boots try slot {slot}; it becomes the default once it runs mark-good");
    Ok(())
}

fn set_default(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    if args.len() != 1 {
        return Err("set-default needs one SLOT".into());
    }
    let slot = slot_arg(args)?;
    let sd = slot_disk(disk)?;
    let mut state = sd.state()?;
    state.default = slot;
    // Explicitly choosing a default also cancels an outstanding trial.
    state.try_slot = None;
    state.tries = 0;
    if state.failed == Some(slot) {
        state.failed = None;
    }
    sd.store(&state)?;
    say!("redox-slot: slot {slot} is the default");
    Ok(())
}

fn mark_good(disk: Option<PathBuf>) -> Result<()> {
    let Some(running) = running_slot() else {
        say!("redox-slot: not booted from a slot");
        return Ok(());
    };
    let sd = running_disk(disk)?;
    if !trial_boot() {
        return Ok(());
    }
    let mut state = sd.state()?;
    if state.try_slot != Some(running) {
        if state.default != running {
            return Err("trial no longer matches the boot partition".into());
        }
        confirm_to_kernel();
        return Ok(());
    }
    state.default = running;
    state.try_slot = None;
    state.tries = 0;
    state.failed = None;
    sd.store(&state)?;
    confirm_to_kernel();
    say!("redox-slot: slot {running} confirmed, it is the default now");
    Ok(())
}

/// A trial boot resets the board (watchdog) unless it is confirmed in
/// time: tell the kernel this one made it. Kernels without the deadline
/// have no such file.
fn confirm_to_kernel() {
    let _ = fs::write("/scheme/sys/trial_ok", b"1");
}

/// The RedoxFS in an image file: a file system image, or a disk image with
/// a partition that holds one.
fn open_image(path: &Path) -> Result<Part> {
    let err = |e: io::Error| format!("{}: {e}", path.display());
    let mut whole = Part::open(path, 0, None, false).map_err(err)?;
    if redoxfs_header(&whole).is_some() {
        return Ok(whole);
    }
    let gpt = Gpt::read(&mut whole).map_err(|_| format!("{}: no RedoxFS found", path.display()))?;
    for e in gpt.entries.iter().filter(|e| e.is_used()) {
        let part = whole.slice(e.start_bytes(), e.len_bytes()).map_err(err)?;
        if redoxfs_header(&part).is_some() {
            return Ok(part);
        }
    }
    Err(format!("{}: no RedoxFS partition", path.display()))
}

fn format_slot(dst: Part, what: &str) -> Result<FileSystem<Part>> {
    // The standalone Cargo.lock pins RedoxFS 581378a4, before the mkfs
    // header ring fix. New generations start at zero and can lose to a
    // stale header even after the whole clone has completed. Invalidate
    // the other generations until we can depend on a fixed create().
    if dst.len() < (HEADER_RING + 4) * BLOCK_SIZE {
        return Err(format!("{what}: partition too small for RedoxFS"));
    }
    let blank = [0; BLOCK_SIZE as usize];
    for i in 1..HEADER_RING {
        dst.write_all_at(&blank, i * BLOCK_SIZE)
            .map_err(|e| format!("{what}: clearing header {i}: {e}"))?;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    pollster::block_on(FileSystem::create(dst, None, now.as_secs(), now.subsec_nanos()))
        .map_err(|e| format!("{what}: cannot create file system: {e}"))
}

/// Check the files loaded from the root by the EFI loader before touching
/// the inactive slot, and again from the newly opened copy.
fn check_boot_files(fs: &mut FileSystem<Part>, what: &str) -> Result<()> {
    pollster::block_on(fs.tx(async |tx| {
        let mut dir = redoxfs::TreePtr::root();
        for name in ["usr", "lib", "boot"] {
            dir = tx.find_node(dir, name).await?.ptr();
        }
        for name in ["kernel", "initfs"] {
            let file = tx.find_node(dir, name).await?;
            if !file.data().is_file() || file.data().size() == 0 {
                return Err(syscall::Error::new(syscall::EINVAL));
            }
        }
        Ok(())
    }))
    .map_err(|e| format!("{what}: missing or invalid kernel or initfs: {e}"))
}

fn reopen_slot(fs: FileSystem<Part>, what: &str) -> Result<FileSystem<Part>> {
    let id = fs.header.uuid();
    let generation = fs.header.generation();
    fs.disk.sync().map_err(|e| format!("{what}: sync: {e}"))?;
    let disk = fs.disk;
    let reopened = pollster::block_on(FileSystem::open(disk, None, Some(0), false))
        .map_err(|e| format!("{what}: cannot reopen the copy: {e}"))?;
    if reopened.header.uuid() != id || reopened.header.generation() != generation {
        return Err(format!("{what}: different filesystem or generation on readback"));
    }
    Ok(reopened)
}

fn verify_slot(fs: FileSystem<Part>, what: &str) -> Result<()> {
    let mut reopened = reopen_slot(fs, what)?;
    check_boot_files(&mut reopened, what)?;
    say!("redox-slot: verified {what} {}", uuid_string(&reopened.header.uuid()));
    Ok(())
}

/// Copy `src` into a new file system on `dst`, with progress output.
fn clone_into<D: redoxfs::Disk>(src: &mut FileSystem<D>, dst: Part, what: &str) -> Result<FileSystem<Part>> {
    let used = src.header.size() - src.allocator().free() * BLOCK_SIZE;
    let mut fs = format_slot(dst, what)?;
    say!("redox-slot: copying {} into {what}", gib(used));
    let start = Instant::now();
    let mut shown = 0;
    pollster::block_on(redoxfs::clone(src, &mut fs, |done| {
        let pct = (done * 100).checked_div(used).unwrap_or(100).min(100);
        if pct >= shown + 5 {
            shown = pct - pct % 5;
            say!("redox-slot: {shown}% ({:.0} s)", start.elapsed().as_secs_f64());
        }
    }))
    .map_err(|e| format!("{what}: copy failed: {e}"))?;
    say!(
        "redox-slot: copied in {:.0} s, new file system {}",
        start.elapsed().as_secs_f64(),
        uuid_string(&fs.header.uuid())
    );
    Ok(fs)
}

/// Only replace a slot that is neither running nor selected for boot.
/// In particular, a menu switch is not permission to erase the default.
fn inactive(state: &SlotState, running: Slot) -> Result<Slot> {
    if state.default != running {
        return Err(format!("boot slot {} or make {running} the default before updating", state.default));
    }
    if state.try_slot.is_some() {
        return Err(format!("pending trial: use set-default {running} to cancel it first"));
    }
    Ok(running.other())
}

fn install(disk: Option<PathBuf>, args: &[String], schedule: bool) -> Result<()> {
    let options: &[&str] = if schedule { &["--keep-from", "--tries"] } else { &["--keep-from"] };
    let paths = operands(args, options, &["--no-keep"])?;
    let &[image] = paths.as_slice() else {
        return Err("expected one image".into());
    };
    let keep_from = opt_value(args, "--keep-from")?;
    let tries = tries_arg(args)?;
    let keep = !args.iter().any(|a| a == "--no-keep");
    if !keep && keep_from.is_some() {
        return Err("--keep-from conflicts with --no-keep".into());
    }
    let running = running_slot().ok_or("not booted from a slot: cannot tell which one is free")?;
    let sd = running_disk(disk)?;
    let mut state = sd.state()?;
    let target = inactive(&state, running)?;

    let src = open_image(Path::new(image))?;
    let mut src_fs = pollster::block_on(FileSystem::open(src, None, None, false))
        .map_err(|e| format!("{image}: cannot open RedoxFS: {e}"))?;
    check_boot_files(&mut src_fs, image)?;
    let dst = sd
        .open_part(target.partition(), true)
        .map_err(|e| format!("slot {target}: {e}"))?;

    let mut fs = clone_into(&mut src_fs, dst, &format!("slot {target}"))?;
    drop(src_fs);
    if keep {
        let copied = copy::carry_over(&mut fs, Path::new(keep_from.unwrap_or("/")), KEEP, &[Path::new(image)]).map_err(|e| format!("keeping user data: {e}"))?;
        say!("redox-slot: kept {:.1} MiB of user data and settings", copied as f64 / 1048576.0);
    }
    verify_slot(fs, &format!("slot {target}"))?;

    if sd.state()? != state {
        return Err("boot selection changed during the update".into());
    }
    if !schedule {
        say!("redox-slot: slot {target} staged, boot selection unchanged");
        return Ok(());
    }
    state.try_slot = Some(target);
    state.tries = tries;
    state.failed = None;
    sd.store(&state)?;
    say!("redox-slot: slot {target} installed; reboot to try it (slot {running} stays the default until slot {target} confirms itself)");
    Ok(())
}

fn check_copy(fs: &mut FileSystem<Part>, slot: Slot, file: &Path, dest: &str) -> Result<()> {
    if !copy::compare(fs, file, dest).map_err(|e| format!("slot {slot}: {dest}: {e}"))? {
        return Err(format!("slot {slot}: {dest} differs from {}", file.display()));
    }
    say!("redox-slot: verified {dest} in slot {slot}");
    Ok(())
}

fn compare(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let [_, file, dest] = args else {
        return Err("compare needs SLOT FILE PATH".into());
    };
    let slot = slot_arg(args)?;
    let sd = slot_disk(disk)?;
    let part = sd
        .open_part(slot.partition(), false)
        .map_err(|e| format!("slot {slot}: {e}"))?;
    let mut fs = pollster::block_on(FileSystem::open(part, None, Some(0), false))
        .map_err(|e| format!("slot {slot}: cannot open RedoxFS: {e}"))?;
    check_copy(&mut fs, slot, Path::new(file), dest)
}

fn put(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let [_, file, dest] = args else {
        return Err("put needs SLOT FILE PATH".into());
    };
    let slot = slot_arg(args)?;
    if !dest.starts_with('/') {
        return Err(format!("{dest}: PATH must be absolute"));
    }
    let running = running_slot().ok_or("not booted from a slot")?;
    let sd = running_disk(disk)?;
    if inactive(&sd.state()?, running)? != slot {
        return Err(format!("slot {slot} is running: put only changes the other slot"));
    }
    let part = sd
        .open_part(slot.partition(), true)
        .map_err(|e| format!("slot {slot}: {e}"))?;
    let mut fs = pollster::block_on(FileSystem::open(part, None, Some(0), false))
        .map_err(|e| format!("slot {slot}: cannot open RedoxFS: {e}"))?;
    let src = Path::new(file);
    let meta = fs::symlink_metadata(src).map_err(|e| format!("{file}: {e}"))?;
    if !meta.is_file() && !meta.is_dir() && !meta.is_symlink() {
        return Err(format!("{file}: expected a regular file, link or directory"));
    }
    let copied = copy::put(&mut fs, src, dest).map_err(|e| format!("slot {slot}: {dest}: {e}"))?;
    let mut reopened = reopen_slot(fs, &format!("slot {slot}"))?;
    if meta.is_file() {
        check_copy(&mut reopened, slot, src, dest)?;
    }
    say!("redox-slot: copied {copied} bytes to {dest} in slot {slot}");
    Ok(())
}

fn boot_ls(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let dir = match args {
        [] => "",
        [dir] => dir.trim_matches('/'),
        _ => return Err("boot-ls takes at most one DIR".into()),
    };
    let esp = slot_disk(disk)?.esp(false)?;
    for (name, is_dir, len) in esp.list(dir).map_err(|e| format!("{dir}: {e}"))? {
        if is_dir {
            println!("{name}/");
        } else {
            println!("{name} {len}");
        }
    }
    Ok(())
}

fn boot_get(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let [path, file] = args else {
        return Err("boot-get needs PATH FILE".into());
    };
    let esp = slot_disk(disk)?.esp(false)?;
    let data = esp
        .read(path.trim_start_matches('/'))
        .map_err(|e| format!("{path}: {e}"))?
        .ok_or_else(|| format!("{path}: not on the boot partition"))?;
    fs::write(file, &data).map_err(|e| format!("{file}: {e}"))?;
    say!("redox-slot: copied {} bytes from {path}", data.len());
    Ok(())
}

fn boot_put(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    let [file, path] = args else {
        return Err("boot-put needs FILE PATH".into());
    };
    let path = path.trim_start_matches('/');
    let data = fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let sd = slot_disk(disk)?;
    let esp = sd.esp(true)?;
    esp.write(path, &data).map_err(|e| format!("{path}: {e}"))?;
    esp.unmount().map_err(|e| format!("{path}: {e}"))?;
    // Read it back through a fresh mount: what the firmware will see.
    let back = sd
        .esp(false)?
        .read(path)
        .map_err(|e| format!("{path}: reading back: {e}"))?;
    if back.as_deref() != Some(&data[..]) {
        return Err(format!("{path}: read back differs from {file}"));
    }
    say!("redox-slot: wrote {} bytes to {path} (read back ok)", data.len());
    Ok(())
}

/// Smallest size (in blocks) the file system can shrink to: the start of
/// the free run that reaches its end.
fn min_blocks<D: redoxfs::Disk>(fs: &FileSystem<D>) -> u64 {
    let total = fs.header.size() / BLOCK_SIZE;
    let mut runs: Vec<(u64, u64)> = fs
        .allocator()
        .levels()
        .iter()
        .enumerate()
        .flat_map(|(level, set)| set.iter().map(move |&i| (i, i + (1u64 << level))))
        .collect();
    runs.sort_unstable();
    let mut tail = total;
    for &(start, end) in runs.iter().rev() {
        if end >= tail && start < tail {
            tail = start;
        }
    }
    tail
}

fn shrink<D: redoxfs::Disk>(fs: &mut FileSystem<D>, new_blocks: u64) -> Result<()> {
    let old_blocks = fs.header.size() / BLOCK_SIZE;
    if new_blocks >= old_blocks {
        return Ok(());
    }
    unsafe {
        let allocator = fs.allocator_mut();
        for index in new_blocks..old_blocks {
            let addr = BlockAddr::new(index, BlockMeta::default());
            if allocator.allocate_exact(addr) != Some(addr) {
                return Err(format!("block {index} is in use: cannot shrink"));
            }
        }
    }
    pollster::block_on(fs.tx(async |tx| {
        tx.header.size = (new_blocks * BLOCK_SIZE).into();
        tx.header_changed = true;
        tx.sync(true).await?;
        Ok(())
    }))
    .map_err(|e| format!("shrinking failed: {e}"))
}

fn part_at(whole: &Part, e: &gpt::Entry) -> Result<Part> {
    whole
        .slice(e.start_bytes(), e.len_bytes())
        .map_err(|e| e.to_string())
}

fn migrate(disk: Option<PathBuf>, args: &[String]) -> Result<()> {
    if !operands(args, &["--uuid"], &["--dry-run", "--if-requested"])?.is_empty() {
        return Err("migrate takes no positional arguments".into());
    }
    let mut dry = args.iter().any(|a| a == "--dry-run");
    if args.iter().any(|a| a == "--if-requested") {
        match std::env::var("REDOX_AB_MIGRATE").as_deref() {
            Ok("dry-run") => dry = true,
            Ok("1") | Ok("yes") => {}
            _ => return Ok(()),
        }
    }
    let uuid = match opt_value(args, "--uuid")? {
        Some(u) => u.to_string(),
        None => std::env::var("REDOXFS_UUID").map_err(|_| "no --uuid and no REDOXFS_UUID")?,
    };

    // Find the disk and partition of the root file system.
    let candidates = match disk {
        Some(d) => vec![d],
        None => whole_disks(),
    };
    let mut found = None;
    for d in candidates {
        let Ok(mut whole) = Part::open(&d, 0, None, !dry) else { continue };
        let Ok(gpt) = Gpt::read(&mut whole) else { continue };
        let mut root = None;
        for (i, e) in gpt.entries.iter().enumerate().filter(|(_, e)| e.is_used()) {
            let Ok(part) = whole.slice(e.start_bytes(), e.len_bytes()) else { continue };
            if redoxfs_header(&part).is_some_and(|h| uuid_string(&h.uuid()) == uuid) {
                if found.is_some() || root.is_some() {
                    return Err(format!("more than one partition matches RedoxFS {uuid}"));
                }
                root = Some(i);
            }
        }
        if let Some(i) = root {
            found = Some((d, whole, gpt, i));
        }
    }
    let (disk, mut whole, mut gpt, root_i) = found.ok_or_else(|| format!("RedoxFS {uuid} not found"))?;
    say!("redox-slot: root file system {uuid} is partition {} of {}", root_i + 1, disk.display());
    if root_i != 1 || gpt.entries[0].type_guid != gpt::ESP_TYPE {
        return Err("unsupported layout: expected the boot partition first and the root second".into());
    }
    let esp = Esp::open(part_at(&whole, &gpt.entries[0])?).map_err(|e| e.to_string())?;
    // Validate the old environment before changing either filesystem.
    let id = u128::from_be_bytes(gpt.entries[0].unique_guid);
    let old_env = esp.read(esp::ENV_PATH).map_err(|e| e.to_string())?.unwrap_or_default();
    let new_env = identity::migrated_env(&old_env, id)?;
    let finish = || -> Result<()> {
        if new_env != old_env {
            esp.write(esp::ENV_PATH, &new_env).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    if let Some(record) = esp.read(esp::SLOT_PATH).map_err(|e| e.to_string())? {
        SlotState::parse(&record).ok_or("invalid slot record, refusing migration")?;
        say!("redox-slot: the disk has A/B slots already");
        if !dry {
            finish()?;
            esp.unmount().map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    let migration = gpt.migration().map_err(|e| e.to_string())?;
    let mut fs_a = pollster::block_on(FileSystem::open(part_at(&whole, &gpt.entries[1])?, None, None, false))
        .map_err(|e| format!("cannot open the root file system: {e}"))?;
    check_boot_files(&mut fs_a, "slot A")?;
    let fs_offset = fs_a.block * BLOCK_SIZE;
    let used = fs_a.header.size() - fs_a.allocator().free() * BLOCK_SIZE;

    if migration == Migration::Split {
        // Split the root partition's space between A and B.
        let root = gpt.entries[1].clone();
        let space_end = (gpt.last_usable + 1) / MIB_SECTORS * MIB_SECTORS; // exclusive
        let space = space_end.saturating_sub(root.first_lba);
        let min_a_bytes = fs_offset + min_blocks(&fs_a) * BLOCK_SIZE;
        // Room for the copy in B: the data plus metadata and a margin.
        let need_b_bytes = used + used / 8 + (512 << 20);
        let half = space / 2 / MIB_SECTORS * MIB_SECTORS;
        let min_a = min_a_bytes.div_ceil(SECTOR).div_ceil(MIB_SECTORS) * MIB_SECTORS;
        let a_sectors = half.max(min_a);
        let b_first = root.first_lba + a_sectors;
        let b_sectors = space_end.saturating_sub(b_first);
        say!(
            "redox-slot: root {} with {} used; can shrink to {}",
            gib(fs_a.header.size()),
            gib(used),
            gib(min_a_bytes)
        );
        say!(
            "redox-slot: plan: slot A {} (partition 2), slot B {} (partition 3)",
            gib(a_sectors * SECTOR),
            gib(b_sectors * SECTOR)
        );
        if b_sectors * SECTOR < need_b_bytes {
            return Err(format!(
                "not enough room: slot B would get {} but needs {}",
                gib(b_sectors * SECTOR),
                gib(need_b_bytes)
            ));
        }
        if dry {
            say!("redox-slot: dry run, nothing changed");
            return Ok(());
        }
        let start = Instant::now();
        let fs_blocks = (a_sectors * SECTOR - fs_offset) / BLOCK_SIZE;
        shrink(&mut fs_a, fs_blocks)?;
        say!("redox-slot: slot A shrunk in {:.1} s", start.elapsed().as_secs_f64());

        gpt.entries[1].last_lba = root.first_lba + a_sectors - 1;
        gpt.entries[1].name = "REDOX_A".into();
        gpt.entries[2] = gpt::Entry {
            type_guid: root.type_guid,
            unique_guid: random_guid()?,
            first_lba: b_first,
            last_lba: space_end - 1,
            attributes: 0,
            name: "REDOX_B".into(),
        };
        gpt.write(&mut whole).map_err(|e| format!("writing the partition table: {e}"))?;
        say!("redox-slot: partition table rewritten");
    } else {
        // An earlier run stopped before slot B was complete.
        say!("redox-slot: continuing an earlier migration");
        if dry {
            say!("redox-slot: dry run, nothing changed");
            return Ok(());
        }
    }

    let b = gpt.entries[2].clone();
    let fs_b = clone_into(&mut fs_a, part_at(&whole, &b)?, "slot B")?;
    verify_slot(fs_b, "slot B")?;
    drop(fs_a);

    esp.store_slot_state(&SlotState::new(Slot::A)).map_err(|e| e.to_string())?;
    finish()?;
    esp.unmount().map_err(|e| e.to_string())?;
    whole.sync().map_err(|e| e.to_string())?;
    say!("redox-slot: done: slot A is the default, slot B holds a copy");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unknown_duplicate_and_incomplete_options_before_writing() {
        let parse = |line: &str| {
            let args = line.split_whitespace().map(String::from).collect::<Vec<_>>();
            operands(&args, &["--tries", "--keep-from"], &["--no-keep"])
                .map(|v| v.into_iter().map(String::from).collect::<Vec<_>>())
        };
        assert_eq!(parse("--tries 1 disk.img --keep-from /").unwrap(), ["disk.img"]);
        assert_eq!(parse("disk.img --no-keep").unwrap(), ["disk.img"]);
        for bad in ["--trise 1", "--tries", "--tries 1 --tries 2", "--no-keep --no-keep",
                    "--keep-from --no-keep", "-n"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let error = migrate(None, &["--dru-run".into()]).unwrap_err();
        assert!(error.contains("unknown option"));
        assert!(install(None, &["first".into(), "second".into()], true).unwrap_err().contains("one image"));
        assert!(install(None, &["disk".into(), "--tries".into(), "1".into()], false)
            .unwrap_err().contains("unknown option"));
    }

    #[test]
    fn only_the_unscheduled_inactive_slot_can_be_overwritten() {
        for default in [Slot::A, Slot::B] {
            let mut state = SlotState::new(default);
            let other = default.other();
            assert_eq!(inactive(&state, default).unwrap(), other);
            assert!(inactive(&state, other).is_err());
            state.try_slot = Some(other);
            for tries in [0, 1, 3] {
                state.tries = tries;
                assert!(inactive(&state, default).is_err());
                assert!(inactive(&state, other).is_err());
            }
        }
    }

    #[test]
    fn reused_slot_opens_as_the_new_filesystem() {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let path = std::env::temp_dir().join(format!("slot-format-{}", process::id()));
                let file = fs::File::create_new(&path).unwrap();
                file.set_len(8 << 20).unwrap();
                let part = Part::open(&path, 0, None, true).unwrap();
                fs::remove_file(path).unwrap();
                let mut old = format_slot(part, "old").unwrap();
                pollster::block_on(old.tx(async |tx| {
                    tx.create_node(redoxfs::TreePtr::root(), "old", redoxfs::Node::MODE_FILE, 1, 0)
                        .await?;
                    Ok(())
                })).unwrap();
                let old_id = old.header.uuid();
                let old_generation = old.header.generation();
                let new = format_slot(old.disk, "new").unwrap();
                assert!(old_generation > new.header.generation());
                let mut verified = reopen_slot(new, "new").unwrap();
                assert_ne!(verified.header.uuid(), old_id);
                assert!(check_boot_files(&mut verified, "empty filesystem").is_err());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
