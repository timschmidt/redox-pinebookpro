//! Mali Midgard (T860) register interface: identification, reset, power
//! and the job manager.
//!
//! Register offsets and bits follow Linux drivers/gpu/drm/panfrost
//! (panfrost_regs.h, panfrost_gpu.c, panfrost_job.c, panfrost_mmu.c); the job
//! descriptor layout follows Mesa src/panfrost/genxml/v5.xml.

use std::thread;
use std::time::{Duration, Instant};

use crate::hw::Mmio;

pub const GPU_ID: usize = 0x000;
const GPU_L2_FEATURES: usize = 0x004;
const GPU_CORE_FEATURES: usize = 0x008;
const GPU_TILER_FEATURES: usize = 0x00c;
const GPU_MEM_FEATURES: usize = 0x010;
const GPU_MMU_FEATURES: usize = 0x014;
const GPU_AS_PRESENT: usize = 0x018;
const GPU_JS_PRESENT: usize = 0x01c;
const GPU_INT_RAWSTAT: usize = 0x020;
const GPU_INT_CLEAR: usize = 0x024;
const GPU_INT_MASK: usize = 0x028;
const GPU_CMD: usize = 0x030;
const GPU_FAULT_STATUS: usize = 0x03c;
const GPU_FAULT_ADDRESS_LO: usize = 0x040;
const GPU_SHADER_PRESENT_LO: usize = 0x100;
const GPU_TILER_PRESENT_LO: usize = 0x110;
const GPU_L2_PRESENT_LO: usize = 0x120;
const SHADER_READY_LO: usize = 0x140;
const TILER_READY_LO: usize = 0x150;
const L2_READY_LO: usize = 0x160;
const SHADER_PWRON_LO: usize = 0x180;
const TILER_PWRON_LO: usize = 0x190;
const L2_PWRON_LO: usize = 0x1a0;
const SHADER_PWROFF_LO: usize = 0x1c0;
const TILER_PWROFF_LO: usize = 0x1d0;
const L2_PWROFF_LO: usize = 0x1e0;
const SHADER_PWRTRANS_LO: usize = 0x200;
const TILER_PWRTRANS_LO: usize = 0x210;
const L2_PWRTRANS_LO: usize = 0x220;

/// Implementation-specific configuration (Linux panfrost_gpu_init_quirks).
const GPU_JM_CONFIG: usize = 0xf00;
const GPU_SHADER_CONFIG: usize = 0xf04;
const GPU_TILER_CONFIG: usize = 0xf08;
const SC_LS_ALLOW_ATTR_TYPES: u32 = 1 << 16;
const TC_CLOCK_GATE_OVERRIDE: u32 = 1 << 0;
const JM_JOB_THROTTLE_LIMIT_SHIFT: u32 = 3;
const JM_MAX_JOB_THROTTLE_LIMIT: u32 = 0x3f;

const GPU_IRQ_RESET_COMPLETED: u32 = 1 << 8;
const GPU_CMD_SOFT_RESET: u32 = 0x01;
const GPU_CMD_HARD_RESET: u32 = 0x02;
const GPU_CMD_CYCLE_COUNT_START: u32 = 0x05;

const JOB_INT_RAWSTAT: usize = 0x1000;
const JOB_INT_CLEAR: usize = 0x1004;
const JOB_INT_MASK: usize = 0x1008;
const JS_BASE: usize = 0x1800;
const JS_STRIDE: usize = 0x80;
const JS_HEAD_LO: usize = 0x00;
const JS_STATUS: usize = 0x24;
const JS_HEAD_NEXT_LO: usize = 0x40;
const JS_HEAD_NEXT_HI: usize = 0x44;
const JS_AFFINITY_NEXT_LO: usize = 0x50;
const JS_AFFINITY_NEXT_HI: usize = 0x54;
const JS_CONFIG_NEXT: usize = 0x58;
const JS_COMMAND: usize = 0x20;
const JS_COMMAND_NEXT: usize = 0x60;
const JS_COMMAND_START: u32 = 0x01;
const JS_COMMAND_HARD_STOP: u32 = 0x03;
const JS_CONFIG_START_FLUSH_CLEAN_INVALIDATE: u32 = 3 << 8;
const JS_CONFIG_START_MMU: u32 = 1 << 10;
const JS_CONFIG_END_FLUSH_CLEAN_INVALIDATE: u32 = 3 << 12;
const fn js_config_thread_pri(n: u32) -> u32 {
    n << 16
}

const MMU_INT_RAWSTAT: usize = 0x2000;
const MMU_INT_CLEAR: usize = 0x2004;
const MMU_INT_MASK: usize = 0x2008;
const MMU_BASE: usize = 0x2400;
const AS_STRIDE: usize = 0x40;
const AS_TRANSTAB_LO: usize = 0x00;
const AS_TRANSTAB_HI: usize = 0x04;
const AS_MEMATTR_LO: usize = 0x08;
const AS_MEMATTR_HI: usize = 0x0c;
const AS_COMMAND: usize = 0x18;
const AS_FAULTSTATUS: usize = 0x1c;
const AS_FAULTADDRESS_LO: usize = 0x20;
const AS_FAULTADDRESS_HI: usize = 0x24;
const AS_STATUS: usize = 0x28;
const AS_LOCKADDR_LO: usize = 0x10;
const AS_LOCKADDR_HI: usize = 0x14;
const AS_COMMAND_UPDATE: u32 = 0x01;
const AS_COMMAND_LOCK: u32 = 0x02;
const AS_COMMAND_FLUSH_MEM: u32 = 0x05;
const AS_STATUS_ACTIVE: u32 = 0x01;
/// Legacy (LPAE) address modes of `AS_TRANSTAB`.
#[allow(dead_code)]
pub const AS_TRANSTAB_LPAE_ADRMODE_IDENTITY: u64 = 0x2;
pub const AS_TRANSTAB_LPAE_ADRMODE_TABLE: u64 = 0x3;
pub const AS_TRANSTAB_LPAE_READ_INNER: u64 = 1 << 2;
/// Memory attributes for the three LPAE attribute indexes Linux uses with
/// Mali (io-pgtable-arm, ARM_MALI_LPAE): 0 non-cacheable ("implementation
/// defined" 0x88), 1 write-allocate cacheable (0x8d), 2 device (0x88).
pub const MALI_LPAE_MEMATTR: u64 = 0x88 | (0x8d << 8) | (0x88 << 16);

/// Job types (Mesa genxml "Job Type").
pub const JOB_TYPE_WRITE_VALUE: u32 = 2;
/// "Write Value Type" values.
pub const WRITE_VALUE_CYCLE_COUNTER: u32 = 1;
pub const WRITE_VALUE_SYSTEM_TIMESTAMP: u32 = 2;
pub const WRITE_VALUE_ZERO: u32 = 3;
/// Job exception status: done.
pub const EXCEPTION_DONE: u32 = 0x01;

/// Fixed identification read once after reset.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Features {
    pub id: u32,
    pub l2: u32,
    pub core: u32,
    pub tiler: u32,
    pub mem: u32,
    pub mmu: u32,
    pub as_present: u32,
    pub js_present: u32,
    pub shader_present: u64,
    pub tiler_present: u64,
    pub l2_present: u64,
}

impl Features {
    /// Product name from the GPU ID (Midgard IDs only).
    pub fn name(&self) -> String {
        let product = self.id >> 16;
        let name = match product {
            0x0750 => "Mali-T760",
            0x0860 => "Mali-T860",
            0x0880 => "Mali-T880",
            0x0720 => "Mali-T720",
            0x0820 => "Mali-T820",
            0x0830 => "Mali-T830",
            _ => "Mali (unknown)",
        };
        format!(
            "{name} r{}p{} (id {:#010x}), {} shader cores, {} L2 slice(s), {} address spaces, job slots {:#x}, VA {} bits, PA {} bits",
            (self.id >> 12) & 0xf,
            (self.id >> 4) & 0xff,
            self.id,
            self.shader_present.count_ones(),
            self.l2_present.count_ones(),
            self.as_present.count_ones(),
            self.js_present,
            self.mmu & 0xff,
            (self.mmu >> 8) & 0xff
        )
    }
}

pub struct Mali {
    regs: Mmio,
    pub features: Features,
}

/// Polls `done` until it returns true or `timeout` passes. Spins for the
/// first 2 ms: most GPU work and register handshakes finish in
/// microseconds, and a sleep costs at least a scheduler tick.
fn poll(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    const SPIN: Duration = Duration::from_millis(2);
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return false;
        }
        if elapsed < SPIN {
            std::hint::spin_loop();
        } else {
            thread::sleep(Duration::from_micros(50));
        }
    }
}

impl Mali {
    pub fn new(regs: Mmio) -> Self {
        Self { regs, features: Features::default() }
    }

    fn r64(&self, lo: usize) -> u64 {
        u64::from(self.regs.r32(lo)) | (u64::from(self.regs.r32(lo + 4)) << 32)
    }

    pub fn r32(&self, off: usize) -> u32 {
        self.regs.r32(off)
    }

    pub fn read_features(&mut self) {
        let r = &self.regs;
        self.features = Features {
            id: r.r32(GPU_ID),
            l2: r.r32(GPU_L2_FEATURES),
            core: r.r32(GPU_CORE_FEATURES),
            tiler: r.r32(GPU_TILER_FEATURES),
            mem: r.r32(GPU_MEM_FEATURES),
            mmu: r.r32(GPU_MMU_FEATURES),
            as_present: r.r32(GPU_AS_PRESENT),
            js_present: r.r32(GPU_JS_PRESENT),
            shader_present: self.r64(GPU_SHADER_PRESENT_LO),
            tiler_present: self.r64(GPU_TILER_PRESENT_LO),
            l2_present: self.r64(GPU_L2_PRESENT_LO),
        };
    }

    /// Soft reset (hard reset if that times out), all interrupts masked:
    /// this driver polls.
    pub fn reset(&mut self) -> Result<(), String> {
        let r = &self.regs;
        r.w32(GPU_INT_MASK, 0);
        r.w32(GPU_INT_CLEAR, GPU_IRQ_RESET_COMPLETED);
        r.w32(GPU_CMD, GPU_CMD_SOFT_RESET);
        let done = |r: &Mmio| r.r32(GPU_INT_RAWSTAT) & GPU_IRQ_RESET_COMPLETED != 0;
        if !poll(Duration::from_millis(10), || done(r)) {
            r.w32(GPU_CMD, GPU_CMD_HARD_RESET);
            if !poll(Duration::from_millis(100), || done(r)) {
                return Err(format!("reset timed out (rawstat {:#x})", r.r32(GPU_INT_RAWSTAT)));
            }
        }
        r.w32(GPU_INT_CLEAR, u32::MAX);
        r.w32(JOB_INT_MASK, 0);
        r.w32(JOB_INT_CLEAR, u32::MAX);
        r.w32(MMU_INT_MASK, 0);
        r.w32(MMU_INT_CLEAR, u32::MAX);
        self.read_features();
        self.apply_quirks();
        Ok(())
    }

    /// The configuration Linux applies after every reset, for the T76x/T8xx
    /// family (hw_issues_t860: T76X_3953; T860/T880 from r2p0 also get the
    /// maximum job throttle limit).
    fn apply_quirks(&self) {
        let r = &self.regs;
        let product = self.features.id >> 16;
        if !(0x750..=0x880).contains(&product) {
            return;
        }
        r.w32(GPU_SHADER_CONFIG, SC_LS_ALLOW_ATTR_TYPES);
        r.w32(GPU_TILER_CONFIG, r.r32(GPU_TILER_CONFIG) | TC_CLOCK_GATE_OVERRIDE);
        if (product == 0x860 || product == 0x880) && self.features.id & 0xffff >= 0x2000 {
            r.w32(GPU_JM_CONFIG, JM_MAX_JOB_THROTTLE_LIMIT << JM_JOB_THROTTLE_LIMIT_SHIFT);
        }
    }

    fn power(&self, on: usize, ready: usize, mask: u64, what: &str) -> Result<(), String> {
        let r = &self.regs;
        r.w32(on, mask as u32);
        r.w32(on + 4, (mask >> 32) as u32);
        if !poll(Duration::from_millis(20), || self.r64(ready) & mask == mask) {
            return Err(format!("{what} did not power up (ready {:#x} of {mask:#x})", self.r64(ready)));
        }
        Ok(())
    }

    /// Powers the L2 cache, then the tiler and all shader cores.
    pub fn power_on(&self) -> Result<(), String> {
        let f = &self.features;
        self.power(L2_PWRON_LO, L2_READY_LO, f.l2_present, "L2 cache")?;
        self.power(SHADER_PWRON_LO, SHADER_READY_LO, f.shader_present, "shader cores")?;
        self.power(TILER_PWRON_LO, TILER_READY_LO, f.tiler_present, "tiler")?;
        Ok(())
    }

    /// Powers everything down again (shader cores and tiler before L2).
    pub fn power_off(&self) {
        let r = &self.regs;
        let f = &self.features;
        for (off, trans, mask) in [
            (SHADER_PWROFF_LO, SHADER_PWRTRANS_LO, f.shader_present),
            (TILER_PWROFF_LO, TILER_PWRTRANS_LO, f.tiler_present),
            (L2_PWROFF_LO, L2_PWRTRANS_LO, f.l2_present),
        ] {
            r.w32(off, mask as u32);
            r.w32(off + 4, (mask >> 32) as u32);
            poll(Duration::from_millis(20), || self.r64(trans) == 0);
        }
    }

    pub fn start_cycle_counter(&self) {
        self.regs.w32(GPU_CMD, GPU_CMD_CYCLE_COUNT_START);
    }

    /// Programs address space `n` and waits for the update to finish.
    pub fn set_address_space(&self, n: usize, transtab: u64, memattr: u64) -> Result<(), String> {
        let r = &self.regs;
        let base = MMU_BASE + n * AS_STRIDE;
        let idle = || r.r32(base + AS_STATUS) & AS_STATUS_ACTIVE == 0;
        if !poll(Duration::from_millis(10), idle) {
            return Err(format!("address space {n} busy"));
        }
        r.w32(base + AS_TRANSTAB_LO, transtab as u32);
        r.w32(base + AS_TRANSTAB_HI, (transtab >> 32) as u32);
        r.w32(base + AS_MEMATTR_LO, memattr as u32);
        r.w32(base + AS_MEMATTR_HI, (memattr >> 32) as u32);
        r.w32(base + AS_COMMAND, AS_COMMAND_UPDATE);
        if !poll(Duration::from_millis(10), idle) {
            return Err(format!("address space {n} update timed out"));
        }
        Ok(())
    }

    /// Drops the GPU's cached translations and flushes its caches for all
    /// of address space `n` (Linux panfrost: lock the region, FLUSH_MEM,
    /// which also unlocks). Needed after page-table entries change.
    pub fn flush_address_space(&self, n: usize) {
        let r = &self.regs;
        let base = MMU_BASE + n * AS_STRIDE;
        let idle = || r.r32(base + AS_STATUS) & AS_STATUS_ACTIVE == 0;
        poll(Duration::from_millis(10), idle);
        // Region 0 with width log2(2^48) - 1: the whole 48-bit space.
        r.w32(base + AS_LOCKADDR_LO, 47);
        r.w32(base + AS_LOCKADDR_HI, 0);
        r.w32(base + AS_COMMAND, AS_COMMAND_LOCK);
        poll(Duration::from_millis(10), idle);
        r.w32(base + AS_COMMAND, AS_COMMAND_FLUSH_MEM);
        poll(Duration::from_millis(10), idle);
    }

    /// Runs the job chain at GPU address `head` on job slot `js` with
    /// address space `as_nr`, polling for completion.
    pub fn run_chain(&self, js: usize, as_nr: u32, head: u64, timeout: Duration) -> Result<(), String> {
        let r = &self.regs;
        let s = JS_BASE + js * JS_STRIDE;
        let done_bit = 1u32 << js;
        let err_bit = 1u32 << (js + 16);
        r.w32(JOB_INT_CLEAR, done_bit | err_bit);
        r.w32(s + JS_HEAD_NEXT_LO, head as u32);
        r.w32(s + JS_HEAD_NEXT_HI, (head >> 32) as u32);
        let aff = self.features.shader_present;
        r.w32(s + JS_AFFINITY_NEXT_LO, aff as u32);
        r.w32(s + JS_AFFINITY_NEXT_HI, (aff >> 32) as u32);
        r.w32(
            s + JS_CONFIG_NEXT,
            as_nr
                | js_config_thread_pri(8)
                | JS_CONFIG_START_FLUSH_CLEAN_INVALIDATE
                | JS_CONFIG_END_FLUSH_CLEAN_INVALIDATE
                | JS_CONFIG_START_MMU,
        );
        r.w32(s + JS_COMMAND_NEXT, JS_COMMAND_START);
        let finished = poll(timeout, || r.r32(JOB_INT_RAWSTAT) & (done_bit | err_bit) != 0);
        if !finished {
            // Stop it before the caller frees the memory it uses.
            r.w32(s + JS_COMMAND, JS_COMMAND_HARD_STOP);
            poll(Duration::from_millis(100), || r.r32(JOB_INT_RAWSTAT) & (done_bit | err_bit) != 0);
        }
        let raw = r.r32(JOB_INT_RAWSTAT);
        r.w32(JOB_INT_CLEAR, done_bit | err_bit);
        if finished && raw & err_bit == 0 {
            return Ok(());
        }
        let as_base = MMU_BASE + (as_nr as usize) * AS_STRIDE;
        Err(format!(
            "job slot {js}: {} (job rawstat {raw:#x}, JS_STATUS {:#x}, head now {:#x}; MMU rawstat {:#x}, AS fault {:#x} at {:#x}; GPU fault {:#x} at {:#x})",
            if finished { "error" } else { "timeout" },
            r.r32(s + JS_STATUS),
            self.r64(s + JS_HEAD_LO),
            r.r32(MMU_INT_RAWSTAT),
            r.r32(as_base + AS_FAULTSTATUS),
            u64::from(r.r32(as_base + AS_FAULTADDRESS_LO)) | (u64::from(r.r32(as_base + AS_FAULTADDRESS_HI)) << 32),
            r.r32(GPU_FAULT_STATUS),
            self.r64(GPU_FAULT_ADDRESS_LO),
        ))
    }
}

/// Mali LPAE descriptor bits (Linux io-pgtable-arm, ARM_MALI_LPAE): a
/// 4-level, 4 KiB-granule table that always starts at level 0. Tables are
/// `addr | 3`; leaves at every level are type "block" (1), with stage-2-like
/// read/write permissions, outer shareability and attribute index 0
/// (non-cacheable), and no access flag.
const PTE_TABLE: u64 = 3;
const PTE_BLOCK: u64 = 1;
const PTE_HAP_READ: u64 = 1 << 6;
const PTE_HAP_WRITE: u64 = 2 << 6;
const PTE_SH_OS: u64 = 2 << 8;
const PTE_ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

/// Four page-table pages (levels 0-3) in one physically contiguous buffer:
/// enough to map pages inside a single 2 MiB-aligned GPU region.
pub struct SmallPageTable<'a> {
    /// 4 × 512 descriptors.
    pub entries: &'a mut [u64],
    pub phys: u64,
    /// The 2 MiB region (GPU address >> 21) of the first mapping.
    pub region: Option<u64>,
}

impl SmallPageTable<'_> {
    /// Value for `AS_TRANSTAB`.
    pub fn transtab(&self) -> u64 {
        self.phys | AS_TRANSTAB_LPAE_READ_INNER | AS_TRANSTAB_LPAE_ADRMODE_TABLE
    }

    /// Maps the 4 KiB page at GPU address `va` to physical `pa`, read/write.
    /// All pages mapped must share the 2 MiB region of the first.
    pub fn map(&mut self, va: u64, pa: u64) -> Result<(), String> {
        if *self.region.get_or_insert(va >> 21) != va >> 21 {
            return Err(format!("{va:#x} is outside the 2 MiB region this table covers"));
        }
        let idx = |level: u32| ((va >> (39 - 9 * level)) & 0x1ff) as usize;
        for level in 0..3u32 {
            let next = self.phys + 4096 * (u64::from(level) + 1);
            self.entries[level as usize * 512 + idx(level)] = next | PTE_TABLE;
        }
        self.entries[3 * 512 + idx(3)] = (pa & PTE_ADDR_MASK) | PTE_BLOCK | PTE_HAP_READ | PTE_HAP_WRITE | PTE_SH_OS;
        Ok(())
    }
}

pub const JOB_TYPE_FRAGMENT: u32 = 9;
/// Tiles are 16×16 pixels (MALI_TILE_SHIFT).
pub const TILE_SHIFT: u32 = 4;
/// Size of the Midgard framebuffer descriptor (local storage, parameters,
/// tiler context, tiler weights); render targets follow it.
pub const FBD_SIZE: usize = 128;
const MIDGARD_TILER_MINIMUM_HEADER_SIZE: u32 = 512;
const MIDGARD_TILER_DISABLED: u32 = 0x1000;
const COLOR_BUFFER_INTERNAL_FORMAT_R8G8B8A8: u32 = 1;
const COLOR_FORMAT_R8G8B8A8: u32 = 19;
const BLOCK_FORMAT_LINEAR: u32 = 2;
const TIE_BREAK_RULE_MINUS_180_IN_0_OUT: u32 = 2;
const Z_INTERNAL_FORMAT_D24: u32 = 1;
/// log2 of MALI_LOCAL_STORAGE_NO_WORKGROUP_MEM (0x80000000).
const WLS_INSTANCES_NONE: u32 = 31;
/// Identity swizzle (X, Y, Z, W at 3 bits each).
const SWIZZLE_XYZW: u32 = 0x688;

/// Fills a framebuffer descriptor plus one RGBA8 linear render target
/// (`words`: at least (FBD_SIZE + 64) / 4 words) for a frame without draws
/// that clears every pixel to `color` (R in the low byte). Built like
/// Mesa's pan_emit_fbd/pan_emit_rt for v5 with the tiler disabled;
/// `polygon_list` must point to at least 516 zeroed bytes.
pub fn clear_framebuffer(words: &mut [u32], width: u32, height: u32, polygon_list: u64, rt: u64, row_stride: u32, color: u32) {
    words[..(FBD_SIZE + 64) / 4].fill(0);
    // Local storage (words 0-7): no thread or workgroup storage.
    words[1] = WLS_INSTANCES_NONE;
    // Parameters (words 8-13).
    words[8] = (width - 1) | ((height - 1) << 16);
    words[9] = 0;
    words[10] = (width - 1) | ((height - 1) << 16);
    words[11] = (TIE_BREAK_RULE_MINUS_180_IN_0_OUT << 6)
        | (8 << 9) // effective tile size: log2(16 × 16)
        | (1 << 24); // colour buffer allocation: 1024 bytes >> 10
    words[12] = Z_INTERNAL_FORMAT_D24 << 16;
    // Tiler context (words 14-23), disabled: nothing was drawn.
    words[14] = MIDGARD_TILER_MINIMUM_HEADER_SIZE;
    words[15] = MIDGARD_TILER_DISABLED;
    let body = polygon_list + u64::from(MIDGARD_TILER_MINIMUM_HEADER_SIZE);
    for (i, v) in [polygon_list, body, polygon_list, polygon_list].into_iter().enumerate() {
        words[16 + 2 * i] = v as u32;
        words[17 + 2 * i] = (v >> 32) as u32;
    }
    // Tiler weights (words 24-31): zero. Render target 0 (words 32-47).
    let r = &mut words[FBD_SIZE / 4..FBD_SIZE / 4 + 16];
    r[0] = COLOR_BUFFER_INTERNAL_FORMAT_R8G8B8A8 << 26;
    r[1] = 1 // write enable
        | (COLOR_FORMAT_R8G8B8A8 << 3)
        | (BLOCK_FORMAT_LINEAR << 10)
        | (1 << 15) // dithering
        | (SWIZZLE_XYZW << 16)
        | (1 << 31); // write clean tiles: with no draws every tile is clean
    r[8] = rt as u32;
    r[9] = (rt >> 32) as u32;
    r[10] = row_stride;
    r[11] = row_stride * height;
    r[12..16].fill(color);
}

/// Fills a 64-byte fragment job descriptor for the whole of a
/// `width`×`height` framebuffer at GPU address `fbd` (one render target).
pub fn fragment_job(words: &mut [u32], index: u16, next: u64, fbd: u64, width: u32, height: u32) {
    words[..16].fill(0);
    words[4] = 1 | (JOB_TYPE_FRAGMENT << 1) | (u32::from(index) << 16);
    words[6] = next as u32;
    words[7] = (next >> 32) as u32;
    words[8] = 0;
    words[9] = ((width - 1) >> TILE_SHIFT) | (((height - 1) >> TILE_SHIFT) << 16);
    // Framebuffer pointer: bit 0 = multi-target framebuffer, render target
    // count - 1 in bits 2-5 (0), 64-byte aligned address.
    let ptr = fbd | 1;
    words[10] = ptr as u32;
    words[11] = (ptr >> 32) as u32;
}

/// Fills a 64-byte Write Value job descriptor (job header + payload) in
/// `words` (16 little-endian u32 words).
pub fn write_value_job(words: &mut [u32], index: u16, next: u64, target: u64, kind: u32) {
    words[..16].fill(0);
    // Header word 4: "Is 64b" (bit 0), type (bits 1-7), index (bits 16-31).
    words[4] = 1 | (JOB_TYPE_WRITE_VALUE << 1) | (u32::from(index) << 16);
    words[6] = next as u32;
    words[7] = (next >> 32) as u32;
    // Payload at byte 32: address (64 bits), type (32 bits).
    words[8] = target as u32;
    words[9] = (target >> 32) as u32;
    words[10] = kind;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_table_walk() {
        let mut e = vec![0u64; 2048];
        let mut t = SmallPageTable { entries: &mut e, phys: 0x4000_0000, region: None };
        t.map(0x1234_5000, 0x1234_5000).unwrap();
        // L0 index 0, L1 index 0, L2 index 0x91, L3 index 0x145.
        assert_eq!(t.entries[0], 0x4000_1003);
        assert_eq!(t.entries[512], 0x4000_2003);
        assert_eq!(t.entries[1024 + 0x91], 0x4000_3003);
        assert_eq!(t.entries[1536 + 0x145], 0x1234_5000 | 0x2c1);
        assert!(t.map(0x9000_0000, 0).is_err());
        assert_eq!(t.transtab(), 0x4000_0007);
    }

    #[test]
    fn write_value_layout() {
        let mut w = [0xffff_ffffu32; 16];
        write_value_job(&mut w, 1, 0x1_2345_6740, 0x8000_0200, WRITE_VALUE_ZERO);
        assert_eq!(w[0], 0);
        assert_eq!(w[4], 0x0001_0005);
        assert_eq!((w[6], w[7]), (0x2345_6740, 1));
        assert_eq!((w[8], w[9], w[10]), (0x8000_0200, 0, 3));
        assert_eq!(w[11..], [0; 5]);
    }
}
