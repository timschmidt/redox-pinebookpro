//! Persistent kernel log: a copy of the kernel log kept in a fixed RAM region
//! that survives a warm reset (watchdog, PSCI reset), so the next boot can
//! show what the previous one printed last, as `/scheme/sys/prevlog`.
//!
//! The region is mapped as device memory: stores bypass the caches, so
//! nothing is lost in dirty cache lines when the board resets. Writers only
//! reserve their bytes with an atomic, so the lock-free hang report can use
//! it too. DRAM goes unrefreshed for a moment during the reset, so a few
//! bits of the previous log may be wrong.

use alloc::vec::Vec;
use core::{
    ptr::{read_volatile, write_volatile},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use spin::Mutex;

/// Physical base of the region. It is used only where the bootloader's
/// memory map says this range is free RAM.
#[cfg(target_arch = "aarch64")]
pub const PHYS: usize = 0x2000_0000;
#[cfg(not(target_arch = "aarch64"))]
pub const PHYS: usize = 0;
/// The whole region; 2 MiB aligned so huge-page mappings of the RAM next to
/// it never cover it.
pub const REGION: usize = 2 * 1024 * 1024;
const HEADER: usize = 4096;
/// Where in the header page the magic and position words live. The
/// firmware writes a 32-bit value at the very start of the region on every
/// reset, so they stay clear of it.
const HEADER_WORDS: usize = 0x800;
const DATA: usize = 1024 * 1024;
const MAGIC: u64 = u64::from_le_bytes(*b"RDXPLOG1");

static RESERVED: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static POS: AtomicU64 = AtomicU64::new(0);
static PREVIOUS: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// Called while the early memory map is built: whether to take the region.
pub fn want_region() -> bool {
    cfg!(target_arch = "aarch64") && PHYS != 0
}

/// The region was registered as reserved memory.
pub fn reserved() {
    RESERVED.store(true, Ordering::Release);
}

/// Maps the region, saves the previous boot's log and starts this one's
/// with `early` (what was logged before the heap existed).
pub fn init(early: (&[u8], &[u8])) {
    if !RESERVED.load(Ordering::Acquire) {
        return;
    }
    let base = unsafe {
        crate::memory::map_device_memory(rmm::PhysicalAddress::new(PHYS), REGION)
    }
    .data();
    let header = (base + HEADER_WORDS) as *mut u64;
    let data = base + HEADER;
    unsafe {
        if read_volatile(header) == MAGIC {
            let pos = read_volatile(header.add(1));
            let mut raw = Vec::with_capacity(DATA);
            for i in 0..DATA / 8 {
                let word = read_volatile((data as *const u64).add(i));
                raw.extend_from_slice(&word.to_le_bytes());
            }
            let prev = if pos as usize <= DATA {
                raw.truncate(pos as usize);
                raw
            } else {
                let split = (pos % DATA as u64) as usize;
                let mut prev = Vec::with_capacity(DATA);
                prev.extend_from_slice(&raw[split..]);
                prev.extend_from_slice(&raw[..split]);
                prev
            };
            *PREVIOUS.lock() = Some(prev);
        }
        write_volatile(header.add(1), 0);
        write_volatile(header, MAGIC);
    }
    BASE.store(base, Ordering::Release);
    write(early.0);
    write(early.1);
    match &*PREVIOUS.lock() {
        Some(prev) => {
            info!("plog: kept {} bytes of the previous boot's log", prev.len());
        }
        None => {
            info!("plog: no previous log");
        }
    }
}

/// Appends `buf`. Lock-free; concurrent writers get separate byte ranges.
pub fn write(buf: &[u8]) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || buf.is_empty() {
        return;
    }
    let start = POS.fetch_add(buf.len() as u64, Ordering::Relaxed);
    let data = (base + HEADER) as *mut u8;
    for (i, &b) in buf.iter().enumerate() {
        let at = ((start + i as u64) % DATA as u64) as usize;
        unsafe { write_volatile(data.add(at), b) };
    }
    let end = start + buf.len() as u64;
    unsafe {
        let pos = ((base + HEADER_WORDS) as *mut u64).add(1);
        if read_volatile(pos) < end {
            write_volatile(pos, end);
        }
    }
}

/// `/scheme/sys/prevlog`.
pub fn previous(_token: &mut crate::sync::CleanLockToken) -> crate::syscall::error::Result<Vec<u8>> {
    Ok(PREVIOUS.lock().clone().unwrap_or_default())
}
