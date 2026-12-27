#![no_std]
#![cfg_attr(any(target_arch = "riscv64", target_os = "uefi"), no_main)]

extern crate alloc;

#[cfg(any(target_arch = "riscv64", target_os = "uefi"))]
#[macro_use]
extern crate uefi_std as std;

use alloc::{format, string::String, vec::Vec};
use core::{
    cmp,
    fmt::{self, Write},
    mem, ptr, slice, str,
};
use redoxfs::{Disk, Node, TreeData};

use self::arch::{paging_create, paging_framebuffer};
use self::os::{Os, OsHwDesc, OsKey, OsMemoryEntry, OsMemoryKind, OsVideoMode};

#[macro_use]
mod os;

mod arch;
mod editor;
mod logger;
mod serial_16550;
mod slot;

const KIBI: usize = 1024;
const MIBI: usize = KIBI * KIBI;

//TODO: allocate this in a more reasonable manner
static mut AREAS: [OsMemoryEntry; 1024] = [OsMemoryEntry {
    base: 0,
    size: 0,
    kind: OsMemoryKind::Null,
}; 1024];
static mut AREAS_LEN: usize = 0;

pub fn area_add(area: OsMemoryEntry) {
    #[allow(static_mut_refs)]
    unsafe {
        for existing_area in &mut AREAS[0..AREAS_LEN] {
            if existing_area.kind == area.kind {
                if existing_area.base.unchecked_add(existing_area.size) == area.base {
                    existing_area.size += area.size;
                    return;
                }
                if area.base.unchecked_add(area.size) == existing_area.base {
                    existing_area.size += area.size;
                    existing_area.base = area.base;
                    return;
                }
            }
        }
        *AREAS.get_mut(AREAS_LEN).expect("AREAS overflowed!") = area;
        AREAS_LEN += 1;
    }
}

// Wipe the table. The kernel walks every slot and treats `Null` as empty.
pub fn areas_clear() {
    #[allow(static_mut_refs)]
    unsafe {
        AREAS_LEN = 0;
        for area in &mut AREAS[..] {
            *area = OsMemoryEntry {
                base: 0,
                size: 0,
                kind: OsMemoryKind::Null,
            };
        }
    }
}

pub static mut KERNEL_64BIT: bool = false;

pub static mut LIVE_OPT: Option<(u64, &'static [u8])> = None;

/// A/B slot requested for this boot (set before opening the filesystem).
pub static mut SLOT_WANTED: Option<slot::Slot> = None;
/// A/B slot actually booted (set by `Os::filesystem`).
pub static mut SLOT_BOOTED: Option<slot::Slot> = None;

/// Disk reads so far: calls, bytes, timer ticks spent in them (for
/// BOOT_READS in the kernel's environment).
pub static mut DISK_READS: [u64; 3] = [0; 3];

/// Milliseconds since reset when the disks were listed and RedoxFS opened.
pub static mut FS_MARKS: [u64; 2] = [0; 2];

struct SliceWriter<'a> {
    slice: &'a mut [u8],
    i: usize,
}

impl<'a> Write for SliceWriter<'a> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if let Some(slice_b) = self.slice.get_mut(self.i) {
                *slice_b = b;
                self.i += 1;
            } else {
                return Err(fmt::Error);
            }
        }
        Ok(())
    }
}

#[allow(dead_code)]
#[derive(Debug)]
#[repr(C, packed(8))]
pub struct KernelArgs {
    kernel_base: u64,
    kernel_size: u64,
    stack_base: u64,
    stack_size: u64,
    env_base: u64,
    env_size: u64,

    /// The base pointer to the saved RSDP.
    ///
    /// This field can be NULL, and if so, the system has not booted with UEFI or in some other way
    /// retrieved the RSDPs. The kernel or a userspace driver will thus try searching the BIOS
    /// memory instead. On UEFI systems, searching is not guaranteed to actually work though.
    acpi_rsdp_base: u64,
    /// The size of the RSDP region.
    acpi_rsdp_size: u64,

    areas_base: u64,
    areas_size: u64,

    bootstrap_base: u64,
    bootstrap_size: u64,
}

fn select_mode(
    os: &impl Os,
    output_i: usize,
    live: &mut bool,
    edit_env: &mut bool,
    slot_switch: Option<(&mut bool, slot::Slot)>,
) -> Option<OsVideoMode> {
    let mut slot_switch = slot_switch;
    let mut modes = Vec::new();
    for mode in os.video_modes(output_i) {
        let mut aspect_w = mode.width;
        let mut aspect_h = mode.height;
        for i in 2..cmp::min(aspect_w / 2, aspect_h / 2) {
            while aspect_w % i == 0 && aspect_h % i == 0 {
                aspect_w /= i;
                aspect_h /= i;
            }
        }

        modes.push((
            mode,
            format!(
                "{:>4}x{:<4} {:>3}:{:<3}",
                mode.width, mode.height, aspect_w, aspect_h
            ),
        ));
    }

    if modes.is_empty() {
        return None;
    }

    // Sort modes by pixel area, reversed
    modes.sort_by(|a, b| (b.0.width * b.0.height).cmp(&(a.0.width * a.0.height)));

    // Set selected based on best resolution
    print!("Output {}", output_i);
    let mut selected = modes.first().map_or(0, |x| x.0.id);
    if let Some((best_width, best_height)) = os.best_resolution(output_i) {
        print!(", best resolution: {}x{}", best_width, best_height);
        for (mode, _text) in modes.iter() {
            if mode.width == best_width && mode.height == best_height {
                selected = mode.id;
                break;
            }
        }
    }
    println!();

    println!("Arrow keys and enter select mode");
    let live_mode = os.get_text_position();
    if *live {
        println!("Press l to disable live mode");
    } else {
        println!("Press l to  enable live mode");
    }
    println!("Press e to edit boot environment");
    let slot_line = os.get_text_position();
    let print_slot = |switch: bool, slot: slot::Slot| {
        let shown = if switch { slot.other() } else { slot };
        println!(
            "Press s to boot the other system slot (this boot: slot {}{})",
            shown.letter().to_ascii_uppercase(),
            if switch { ", once" } else { "         " }
        );
    };
    if let Some((switch, slot)) = slot_switch.as_ref() {
        print_slot(**switch, *slot);
    }
    println!();
    print!(" ");

    let (off_x, off_y) = os.get_text_position();
    let rows = 12;
    let mut mode_opt = None;
    // Continue with the default mode unless a key arrives soon, so that
    // unattended boots (and remote hardware testing) do not stall here.
    let mut timeout_armed = true;
    while !modes.is_empty() {
        let mut row = 0;
        let mut col = 0;
        for (mode, text) in modes.iter() {
            if row >= rows {
                col += 1;
                row = 0;
            }

            os.set_text_position(off_x + col * 20, off_y + row);
            os.set_text_highlight(mode.id == selected);

            print!("{}", text);

            row += 1;
        }

        // Read keypress
        let key = if timeout_armed {
            timeout_armed = false;
            os.get_key_timeout(BOOT_MENU_TIMEOUT_MS)
                .unwrap_or(OsKey::Enter)
        } else {
            os.get_key()
        };
        match key {
            OsKey::Left => {
                if let Some(mut mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    if mode_i < rows {
                        while mode_i < modes.len() {
                            mode_i += rows;
                        }
                    }
                    mode_i -= rows;
                    if let Some(new) = modes.get(mode_i) {
                        selected = new.0.id;
                    }
                }
            }
            OsKey::Right => {
                if let Some(mut mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    mode_i += rows;
                    if mode_i >= modes.len() {
                        mode_i %= rows;
                    }
                    if let Some(new) = modes.get(mode_i) {
                        selected = new.0.id;
                    }
                }
            }
            OsKey::Up => {
                if let Some(mut mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    if mode_i % rows == 0 {
                        mode_i += rows;
                        if mode_i > modes.len() {
                            mode_i = modes.len();
                        }
                    }
                    mode_i -= 1;
                    if let Some(new) = modes.get(mode_i) {
                        selected = new.0.id;
                    }
                }
            }
            OsKey::Down => {
                if let Some(mut mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    mode_i += 1;
                    if mode_i % rows == 0 {
                        mode_i -= rows;
                    }
                    if mode_i >= modes.len() {
                        mode_i = mode_i - mode_i % rows;
                    }
                    if let Some(new) = modes.get(mode_i) {
                        selected = new.0.id;
                    }
                }
            }
            OsKey::Enter => {
                if let Some(mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    if let Some((mode, _text)) = modes.get(mode_i) {
                        mode_opt = Some(*mode);
                    }
                }
                break;
            }
            OsKey::Char('l') => {
                *live = !*live;
                os.set_text_position(live_mode.0, live_mode.1);
                if *live {
                    println!("Press l to disable live mode");
                } else {
                    println!("Press l to  enable live mode");
                }
            }
            OsKey::Char('s') if slot_switch.is_some() => {
                if let Some((switch, slot)) = slot_switch.as_mut() {
                    **switch = !**switch;
                    os.set_text_position(slot_line.0, slot_line.1);
                    print_slot(**switch, *slot);
                }
            }
            OsKey::Char('e') => {
                if let Some(mode_i) = modes.iter().position(|x| x.0.id == selected) {
                    if let Some((mode, _text)) = modes.get(mode_i) {
                        *edit_env = true;
                        mode_opt = Some(*mode);
                    }
                }
                break;
            }
            _ => (),
        }
    }

    os.set_text_position(0, off_y + rows);
    os.set_text_highlight(false);
    println!();

    mode_opt
}

fn redoxfs<O: Os>(os: &O) -> (redoxfs::FileSystem<O::D>, Option<&'static [u8]>) {
    let attempts = 10;
    for attempt in 0..=attempts {
        let mut password_opt = None;
        if attempt > 0 {
            print!("\rRedoxFS password ({}/{}): ", attempt, attempts);

            let mut password = String::new();

            loop {
                match os.get_key() {
                    OsKey::Backspace | OsKey::Delete => {
                        if !password.is_empty() {
                            print!("\x08 \x08");
                            password.pop();
                        }
                    }
                    OsKey::Char(c) => {
                        print!("*");
                        password.push(c)
                    }
                    OsKey::Enter => break,
                    _ => (),
                }
            }

            // Erase password information
            while os.get_text_position().0 > 0 {
                print!("\x08 \x08");
            }

            if !password.is_empty() {
                password_opt = Some(password);
            }
        }
        match os.filesystem(password_opt.as_ref().map(|x| x.as_bytes())) {
            Ok(fs) => {
                return (
                    fs,
                    password_opt.map(|password| {
                        // Copy password to page aligned memory
                        let password_size = password.len();
                        let password_base = os.alloc_zeroed_page_aligned(password_size);

                        area_add(OsMemoryEntry {
                            base: password_base as u64,
                            size: password_size as u64,
                            kind: OsMemoryKind::Reserved,
                        });

                        unsafe {
                            ptr::copy(password.as_ptr(), password_base, password_size);
                            slice::from_raw_parts(password_base, password_size)
                        }
                    }),
                );
            }
            Err(err) => match err.errno {
                // Incorrect password, try again
                syscall::ENOKEY => (),
                _ => {
                    panic!("Failed to open RedoxFS: {}", err);
                }
            },
        }
    }
    panic!("RedoxFS out of unlock attempts");
}

#[derive(PartialEq)]
enum Filetype {
    Elf,
    Initfs,
}
fn load_to_memory<O: Os>(
    os: &O,
    fs: &mut redoxfs::FileSystem<O::D>,
    path: &str,
    filetype: Filetype,
) -> &'static mut [u8] {
    fs.tx(|tx| {
        let mut node = None;
        for component in path.split('/') {
            node = Some(
                tx.find_node(
                    node.map_or(redoxfs::TreePtr::root(), |node: TreeData<Node>| node.ptr()),
                    component,
                )
                .unwrap_or_else(|err| panic!("Failed to find {component}: {err}")),
            );
        }
        let node = node.unwrap();

        let size = node.data().size();

        print!("{}: 0/{} MiB", path, size / MIBI as u64);

        let ptr = os.alloc_zeroed_page_aligned(size as usize);
        if ptr.is_null() {
            panic!("Failed to allocate memory for {}", path);
        }

        let slice = unsafe { slice::from_raw_parts_mut(ptr, size as usize) };

        let mut i = 0;
        // No progress line per MiB: each console write goes through the
        // firmware's text console (serial and framebuffer) and costs time.
        for chunk in slice.chunks_mut(MIBI) {
            i += tx
                .read_node_inner(&node, i, chunk)
                .unwrap_or_else(|err| panic!("Failed to read `{}` file: {}", path, err))
                as u64;
        }
        println!("\r{}: {}/{} MiB", path, i / MIBI as u64, size / MIBI as u64);

        if filetype == Filetype::Elf {
            let magic = &slice[..4];
            if magic != b"\x7FELF" {
                panic!("{} has invalid magic number {:#X?}", path, magic);
            }
        } else if filetype == Filetype::Initfs {
            let magic = &slice[..8];
            if magic != b"RedoxFtw" {
                panic!("{} has invalid magic number {:#X?}", path, magic);
            }
        }

        Ok(slice)
    })
    .unwrap_or_else(|err| {
        panic!(
            "RedoxFS transaction failed while loading `{}`: {}",
            path, err
        )
    })
}

fn elf_entry(data: &[u8]) -> (u64, bool) {
    match (data[4], data[5]) {
        // 32-bit, little endian
        (1, 1) => (
            u32::from_le_bytes(
                <[u8; 4]>::try_from(&data[0x18..0x18 + 4]).expect("conversion cannot fail"),
            ) as u64,
            false,
        ),
        // 32-bit, big endian
        (1, 2) => (
            u32::from_be_bytes(
                <[u8; 4]>::try_from(&data[0x18..0x18 + 4]).expect("conversion cannot fail"),
            ) as u64,
            false,
        ),
        // 64-bit, little endian
        (2, 1) => (
            u64::from_le_bytes(
                <[u8; 8]>::try_from(&data[0x18..0x18 + 8]).expect("conversion cannot fail"),
            ),
            true,
        ),
        // 64-bit, big endian
        (2, 2) => (
            u64::from_be_bytes(
                <[u8; 8]>::try_from(&data[0x18..0x18 + 8]).expect("conversion cannot fail"),
            ),
            true,
        ),
        (ei_class, ei_data) => {
            panic!("Unsupported ELF EI_CLASS {} EI_DATA {}", ei_class, ei_data);
        }
    }
}

const BOOT_MENU_TIMEOUT_MS: u32 = 3000;

/// Generic timer count and frequency (aarch64; (0, 1) elsewhere).
pub fn timer_ticks() -> (u64, u64) {
    #[cfg(target_arch = "aarch64")]
    {
        let (ticks, freq): (u64, u64);
        unsafe {
            core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) ticks);
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
        }
        (ticks, freq.max(1))
    }
    #[cfg(not(target_arch = "aarch64"))]
    (0, 1)
}

fn disk_reads() -> [u64; 3] {
    unsafe { DISK_READS }
}

/// Milliseconds since reset (the generic timer counts from reset), to show
/// where boot time goes; 0 where unknown.
pub fn ms_since_reset() -> u64 {
    let (ticks, freq) = timer_ticks();
    ticks / (freq / 1000).max(1)
}

fn main(os: &impl Os) -> (usize, u64, KernelArgs) {
    let t_entry = ms_since_reset();
    println!(
        "Redox OS Bootloader {} on {}",
        env!("CARGO_PKG_VERSION"),
        os.name()
    );

    let hwdesc = os.hwdesc();
    println!("Hardware descriptor: {:x?}", hwdesc);
    let (acpi_rsdp_base, acpi_rsdp_size) = match hwdesc {
        OsHwDesc::Acpi(base, size) => (base, size),
        OsHwDesc::DeviceTree(base, size) => (base, size),
        OsHwDesc::NotFound => (0, 0),
    };

    // A/B system slots: the slot this boot would use (the menu can switch
    // to the other one once).
    let slot_state = os.slot_state();
    let slot_plan = slot_state.as_ref().map(|s| slot::choose(s, false).0);
    let mut slot_switch = false;
    let mut slot_trial = false;

    let mut mode_opts = Vec::new();
    let mut live = cfg!(feature = "live");
    let mut edit_env = false;
    for output_i in 0..os.video_outputs() {
        if output_i > 0 {
            os.clear_text();
        }
        let switch = slot_plan.map(|slot| (&mut slot_switch, slot));
        mode_opts.push(select_mode(os, output_i, &mut live, &mut edit_env, switch));
    }

    if let Some(state) = slot_state.as_ref() {
        let (slot, trial, update) = slot::choose(state, slot_switch);
        if let Some(update) = update.as_ref() {
            if !os.store_slot_state(update) {
                println!("Warning: could not update {}", slot::SLOT_FILE);
            }
        }
        println!(
            "System slot {}{}",
            slot.letter().to_ascii_uppercase(),
            if trial {
                format!(" (trial boot, {} more after this)", state.tries - 1)
            } else if slot_switch {
                String::from(" (chosen in the boot menu)")
            } else if update.is_some() {
                String::from(" (trial of the other slot ran out of tries)")
            } else {
                String::new()
            }
        );
        slot_trial = trial;
        unsafe {
            SLOT_WANTED = Some(slot);
        }
    }

    let t_menu = ms_since_reset();
    let r_menu = disk_reads();
    let (mut fs, password_opt) = redoxfs(os);
    let t_fs = ms_since_reset();
    let r_fs = disk_reads();

    print!("RedoxFS ");
    for i in 0..fs.header.uuid().len() {
        if i == 4 || i == 6 || i == 8 || i == 10 {
            print!("-");
        }

        print!("{:>02x}", fs.header.uuid()[i]);
    }
    println!(": {} MiB", fs.header.size() / MIBI as u64);
    println!();

    let stack_size = 128 * KIBI;
    let stack_base = os.alloc_zeroed_page_aligned(stack_size);
    if stack_base.is_null() {
        panic!("Failed to allocate memory for stack");
    }

    let live_opt = if live {
        let size = fs.header.size();

        print!("live: 0/{} MiB", size / MIBI as u64);

        let ptr = os.alloc_zeroed_page_aligned(size as usize);
        if ptr.is_null() {
            panic!("Failed to allocate memory for live");
        }

        let live = unsafe { slice::from_raw_parts_mut(ptr, size as usize) };

        let mut i = 0;
        for chunk in live.chunks_mut(MIBI) {
            let mut failed = true;
            let mut num_attempts = 0;

            while failed {
                print!("\rlive: {}/{} MiB", i / MIBI as u64, size / MIBI as u64);
                i += unsafe {
                    let increment = fs
                        .disk
                        .read_at(fs.block + i / redoxfs::BLOCK_SIZE, chunk)
                        .map(|e| {
                            failed = false;
                            e
                        })
                        .unwrap_or_else(|e| {
                            if num_attempts > 25 {
                                panic!("Failed to read load live image due to {:?}", e);
                            }
                            0
                        }) as u64;
                    num_attempts += 1;
                    increment
                };
            }
        }
        println!("\rlive: {}/{} MiB", i / MIBI as u64, size / MIBI as u64);

        println!("Switching to live disk");
        unsafe {
            LIVE_OPT = Some((fs.block, slice::from_raw_parts_mut(ptr, size as usize)));
        }

        area_add(OsMemoryEntry {
            base: live.as_ptr() as u64,
            size: live.len() as u64,
            kind: OsMemoryKind::Reserved,
        });

        Some(live)
    } else {
        None
    };

    // Extra KEY=VALUE lines for the kernel/userspace environment, read from
    // the boot partition (development convenience, e.g. SMP_MAX_CPUS=1).
    let env_override = os.boot_file_override("redox\\env");

    let (kernel, kernel_entry) = {
        let kernel = os
            .boot_file_override("redox\\kernel")
            .unwrap_or_else(|| load_to_memory(os, &mut fs, "usr/lib/boot/kernel", Filetype::Elf));
        let (kernel_entry, kernel_64bit) = elf_entry(kernel);
        unsafe {
            KERNEL_64BIT = kernel_64bit;
        }
        (kernel, kernel_entry)
    };
    let t_kernel = ms_since_reset();
    let r_kernel = disk_reads();

    let (bootstrap_size, bootstrap_base) = {
        let initfs_slice = os
            .boot_file_override("redox\\initfs")
            .unwrap_or_else(|| {
                load_to_memory(os, &mut fs, "usr/lib/boot/initfs", Filetype::Initfs)
            });

        let memory = unsafe {
            let total_size = initfs_slice.len().next_multiple_of(4096);
            let ptr = os.alloc_zeroed_page_aligned(total_size);
            assert!(!ptr.is_null(), "failed to allocate bootstrap+initfs memory");
            core::slice::from_raw_parts_mut(ptr, total_size)
        };
        memory[..initfs_slice.len()].copy_from_slice(initfs_slice);

        (memory.len() as u64, memory.as_mut_ptr() as u64)
    };
    let t_initfs = ms_since_reset();
    let r_initfs = disk_reads();

    let max_env_size = 64 * KIBI;
    let mut env_size = max_env_size;
    let env_base = os.alloc_zeroed_page_aligned(env_size);
    if env_base.is_null() {
        panic!("Failed to allocate memory for stack");
    }

    // Select the final video modes before taking the UEFI memory-map snapshot
    // used to build the AArch64 page tables. SetMode may change the framebuffer
    // address and its cacheability descriptors.
    for (output_i, mode_opt) in mode_opts.iter_mut().enumerate() {
        if let Some(mode) = mode_opt {
            os.set_video_mode(output_i, mode);
        }
    }

    let page_phys = unsafe { paging_create(os, kernel.as_ptr() as u64, kernel.len() as u64) }
        .expect("Failed to set up paging");

    {
        let mut w = SliceWriter {
            slice: unsafe { slice::from_raw_parts_mut(env_base, max_env_size) },
            i: 0,
        };

        match hwdesc {
            OsHwDesc::Acpi(addr, size) => {
                writeln!(w, "RSDP_ADDR={addr:016x}").unwrap();
                writeln!(w, "RSDP_SIZE={size:016x}").unwrap();
            }
            OsHwDesc::DeviceTree(addr, size) => {
                writeln!(w, "DTB_ADDR={addr:016x}").unwrap();
                writeln!(w, "DTB_SIZE={size:016x}").unwrap();
            }
            OsHwDesc::NotFound => {}
        }

        if let Some(live) = live_opt {
            writeln!(w, "DISK_LIVE_ADDR={:016x}", live.as_ptr() as usize).unwrap();
            writeln!(w, "DISK_LIVE_SIZE={:016x}", live.len()).unwrap();
            writeln!(w, "REDOXFS_BLOCK={:016x}", 0).unwrap();
        } else {
            writeln!(w, "REDOXFS_BLOCK={:016x}", fs.block).unwrap();
        }
        write!(w, "REDOXFS_UUID=").unwrap();
        for i in 0..fs.header.uuid().len() {
            if i == 4 || i == 6 || i == 8 || i == 10 {
                write!(w, "-").unwrap();
            }

            write!(w, "{:>02x}", fs.header.uuid()[i]).unwrap();
        }
        writeln!(w).unwrap();
        // Milliseconds since reset: bootloader entered, menu done, file
        // system opened, kernel and initfs loaded.
        writeln!(
            w,
            "BOOT_TIMES_MS={t_entry},{t_menu},{t_fs},{t_kernel},{t_initfs}"
        )
        .unwrap();
        let marks = unsafe { FS_MARKS };
        writeln!(w, "BOOT_FS_MS={},{}", marks[0], marks[1]).unwrap();
        // Disk reads of the same stages: calls/KiB/ms for opening the file
        // system, loading the kernel and loading the initfs.
        let freq = timer_ticks().1;
        let stage = |a: [u64; 3], b: [u64; 3]| {
            (b[0] - a[0], (b[1] - a[1]) / 1024, (b[2] - a[2]) * 1000 / freq)
        };
        let (f, k, i) = (
            stage(r_menu, r_fs),
            stage(r_fs, r_kernel),
            stage(r_kernel, r_initfs),
        );
        writeln!(
            w,
            "BOOT_READS={}/{}/{},{}/{}/{},{}/{}/{}",
            f.0, f.1, f.2, k.0, k.1, k.2, i.0, i.1, i.2
        )
        .unwrap();
        if let Some(slot) = unsafe { SLOT_BOOTED } {
            writeln!(w, "REDOX_SLOT={}", slot.letter()).unwrap();
            // A trial only counts if the trial slot is what booted (not
            // the other slot after it failed to open).
            if slot_trial && unsafe { SLOT_WANTED } == Some(slot) {
                writeln!(w, "REDOX_SLOT_TRIAL=1").unwrap();
            }
        }
        if let Some(password) = password_opt {
            writeln!(
                w,
                "REDOXFS_PASSWORD_ADDR={:016x}",
                password.as_ptr() as usize
            )
            .unwrap();
            writeln!(w, "REDOXFS_PASSWORD_SIZE={:016x}", password.len()).unwrap();
        }

        #[cfg(target_arch = "riscv64")]
        {
            let boot_hartid = os::efi_get_boot_hartid()
                .expect("Could not retrieve boot hart id from EFI implementation!");
            writeln!(w, "BOOT_HART_ID={:016x}", boot_hartid).unwrap();
        }
        if let Some(extra) = env_override.as_ref() {
            for line in extra.split(|&b| b == b'\n') {
                let line = core::str::from_utf8(line).unwrap_or("").trim();
                if line.contains('=') && !line.starts_with('#') {
                    writeln!(w, "{}", line).unwrap();
                }
            }
        }
        if edit_env {
            editor::edit_env(os, env_base, &mut w.i, max_env_size);
        }

        for output_i in 0..os.video_outputs() {
            if let Some(mode) = mode_opts[output_i] {
                if output_i == 0 {
                    let virt = unsafe {
                        paging_framebuffer(
                            os,
                            page_phys,
                            mode.base,
                            (mode.stride * mode.height * 4) as u64,
                        )
                    }
                    .expect("Failed to map framebuffer");

                    writeln!(w, "FRAMEBUFFER_ADDR={:016x}", mode.base).unwrap();
                    writeln!(w, "FRAMEBUFFER_VIRT={virt:016x}").unwrap();
                    writeln!(w, "FRAMEBUFFER_WIDTH={:016x}", mode.width).unwrap();
                    writeln!(w, "FRAMEBUFFER_HEIGHT={:016x}", mode.height).unwrap();
                    writeln!(w, "FRAMEBUFFER_STRIDE={:016x}", mode.stride).unwrap();
                } else {
                    writeln!(
                        w,
                        "FRAMEBUFFER{}={:#x},{},{},{}",
                        output_i, mode.base, mode.width, mode.height, mode.stride,
                    )
                    .unwrap();
                }
            }
        }
        env_size = w.i;
    }

    #[allow(static_mut_refs)]
    (
        page_phys,
        kernel_entry,
        KernelArgs {
            kernel_base: kernel.as_ptr() as u64,
            kernel_size: kernel.len() as u64,
            stack_base: stack_base as u64,
            stack_size: stack_size as u64,
            env_base: env_base as u64,
            env_size: env_size as u64,
            acpi_rsdp_base,
            acpi_rsdp_size,
            areas_base: unsafe { AREAS.as_ptr() as u64 },
            areas_size: unsafe { (AREAS.len() * mem::size_of::<OsMemoryEntry>()) as u64 },
            bootstrap_base,
            bootstrap_size,
        },
    )
}
