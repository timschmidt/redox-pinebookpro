//! Entropy from hardware random number generators described in the device
//! tree, for boards whose CPUs have no RNG instructions.

use std::ptr;
use std::time::{Duration, Instant};

use fdt::Fdt;

/// Rockchip crypto v1 TRNG (RK3288, RK3399: `rockchip,cryptov1-rng`), as
/// driven by U-Boot's rockchip_rng: an oscillator ring sampled into 256
/// bits per run.
mod cryptov1 {
    pub const COMPATIBLE: &str = "rockchip,cryptov1-rng";
    /// Control register (hiword mask: bits 31:16 select bits 15:0).
    pub const CTRL: usize = 0x0008;
    pub const RNG_START: u32 = 1 << 8;
    pub const TRNG_CTRL: usize = 0x0200;
    pub const OSC_ENABLE: u32 = 1 << 16;
    pub const SAMPLE_PERIOD: u32 = 100;
    pub const DOUT: usize = 0x0204;
    pub const DOUT_WORDS: usize = 8;
}

const PAGE_SIZE: usize = 4096;

struct Window {
    base: *mut u8,
    map_len: usize,
    map_base: *mut (),
}

impl Window {
    fn map(phys: usize, len: usize) -> Option<Self> {
        let page = phys & !(PAGE_SIZE - 1);
        let offset = phys - page;
        let map_len = (offset + len).next_multiple_of(PAGE_SIZE);
        let virt = unsafe {
            common::physmap(page, map_len, common::Prot::RW, common::MemoryType::DeviceMemory)
        }
        .ok()?;
        Some(Window {
            base: unsafe { (virt as *mut u8).add(offset) },
            map_len,
            map_base: virt,
        })
    }

    fn r32(&self, off: usize) -> u32 {
        unsafe { ptr::read_volatile(self.base.add(off) as *const u32) }
    }

    fn w32(&self, off: usize, val: u32) {
        unsafe { ptr::write_volatile(self.base.add(off) as *mut u32, val) }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { libredox::call::munmap(self.map_base as *mut _, self.map_len) };
    }
}

/// One 256-bit sample of the crypto v1 TRNG.
fn cryptov1_sample(w: &Window) -> Option<[u32; cryptov1::DOUT_WORDS]> {
    use cryptov1::*;
    w.w32(TRNG_CTRL, OSC_ENABLE | SAMPLE_PERIOD);
    w.w32(CTRL, (RNG_START << 16) | RNG_START);
    let deadline = Instant::now() + Duration::from_millis(50);
    let done = loop {
        if w.r32(CTRL) & RNG_START == 0 {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        std::hint::spin_loop();
    };
    let mut out = [0u32; DOUT_WORDS];
    if done {
        for (i, word) in out.iter_mut().enumerate() {
            *word = w.r32(DOUT + 4 * i);
        }
    }
    // Stop the generator.
    w.w32(CTRL, RNG_START << 16);
    done.then_some(out)
}

fn dtb_has(dtb: &[u8], compatible: &str) -> bool {
    dtb.windows(compatible.len()).any(|w| w == compatible.as_bytes())
}

/// Append raw output of the device tree's hardware RNGs to `out`. Returns
/// a description of the source when one produced plausible output.
pub fn read(out: &mut Vec<u8>) -> Option<String> {
    let dtb = std::fs::read("/scheme/kernel.dtb").ok()?;
    if !dtb_has(&dtb, cryptov1::COMPATIBLE) {
        return None;
    }
    // Opens the physical memory scheme used by `common::physmap`.
    common::init();
    let fdt = Fdt::new_unaligned(&dtb).ok()?;
    for node in fdt.all_compatible(&[cryptov1::COMPATIBLE]) {
        let okay = node
            .raw_property("status")
            .is_none_or(|p| p.value.starts_with(b"okay") || p.value.starts_with(b"ok\0"));
        if !okay {
            continue;
        }
        let Some(Ok(reg)) = node.reg().and_then(|r| r.iter::<u64, u64>().next()) else {
            continue;
        };
        let Some(window) = Window::map(reg.address as usize, PAGE_SIZE) else {
            continue;
        };
        // Several runs: a stuck generator shows up as repeated output.
        let mut samples = Vec::new();
        for _ in 0..8 {
            match cryptov1_sample(&window) {
                Some(s) => samples.push(s),
                None => break,
            }
        }
        let distinct = samples.windows(2).all(|p| p[0] != p[1]);
        let nonzero = samples.iter().all(|s| s.iter().any(|&w| w != 0 && w != u32::MAX));
        if samples.len() == 8 && distinct && nonzero {
            for s in &samples {
                for w in s {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
            return Some(format!("{} at {:#x}", cryptov1::COMPATIBLE, reg.address));
        }
    }
    None
}
