//! Rockchip RK3399 VOP framebuffer format fixup.
//!
//! U-Boot on the Pinebook Pro scans out an RGB565 framebuffer and reports it
//! through GOP as a 16-bit PixelBitMask mode. Redox's kernel and graphics
//! drivers assume 32-bit XRGB8888 pixels, so they would draw garbage with a
//! yellow cast. When the device tree describes an RK3399 VOP that scans out
//! the GOP framebuffer in RGB565, move it to a new 32-bit buffer below 4 GiB
//! (the VOP DMA limit) and reprogram window 0 to ARGB8888 without alpha.

use core::ptr;
use uefi::graphics::{GraphicsOutputModeInfo, GraphicsPixelFormat};
use uefi::memory::MemoryType;

use super::status_to_result;

const WIN0_CTRL0: usize = 0x30;
const WIN0_VIR: usize = 0x3c;
const WIN0_YRGB_MST: usize = 0x40;
const WIN0_SRC_ALPHA_CTRL: usize = 0x60;
const REG_CFG_DONE: usize = 0x00;

const FMT_SHIFT: u32 = 1;
const FMT_MASK: u32 = 0x7 << FMT_SHIFT;
const FMT_ARGB8888: u32 = 0;
const FMT_RGB565: u32 = 2;
const RB_SWAP: u32 = 1 << 12;

unsafe fn rd(base: usize, off: usize) -> u32 {
    unsafe { ptr::read_volatile((base + off) as *const u32) }
}

unsafe fn wr(base: usize, off: usize, val: u32) {
    unsafe { ptr::write_volatile((base + off) as *mut u32, val) }
}

fn vop_bases() -> alloc::vec::Vec<usize> {
    let mut bases = alloc::vec::Vec::new();
    let Some((addr, _size)) = super::dtb::find_dtb_raw() else {
        return bases;
    };
    let Ok(fdt) = (unsafe { fdt::Fdt::from_ptr(addr as *const u8) }) else {
        return bases;
    };
    for node in fdt.all_nodes() {
        let Some(compat) = node.compatible() else {
            continue;
        };
        if !compat
            .all()
            .any(|c| c == "rockchip,rk3399-vop-lit" || c == "rockchip,rk3399-vop-big")
        {
            continue;
        }
        if let Some(mut regs) = node.reg() {
            if let Some(reg) = regs.next() {
                bases.push(reg.starting_address as usize);
            }
        }
    }
    bases
}

/// Returns the new 32-bit framebuffer base if the scanout was converted.
pub fn fixup(info: &GraphicsOutputModeInfo, fb_base: u64) -> Option<u64> {
    if info.PixelFormat as u32 != GraphicsPixelFormat::PixelBitMask as u32 {
        return None;
    }
    let mask = info.PixelInformation;
    if mask.RedMask != 0xf800 || mask.GreenMask != 0x07e0 || mask.BlueMask != 0x001f {
        return None;
    }
    let width = info.HorizontalResolution as usize;
    let height = info.VerticalResolution as usize;
    let src_stride = info.PixelsPerScanLine as usize;

    for base in vop_bases() {
        unsafe {
            let ctrl0 = rd(base, WIN0_CTRL0);
            if ctrl0 & 1 == 0 || rd(base, WIN0_YRGB_MST) as u64 != fb_base {
                continue;
            }
            if (ctrl0 & FMT_MASK) >> FMT_SHIFT != FMT_RGB565 {
                log::warn!("VOP {:#x}: unexpected window format {:#x}", base, ctrl0);
                return None;
            }

            let size = width * height * 4;
            let pages = size.div_ceil(4096);
            let mut new_base: usize = 0xffff_ffff;
            if status_to_result((std::system_table().BootServices.AllocatePages)(
                1, // AllocateMaxAddress: VOP DMA addresses are 32-bit
                MemoryType::EfiRuntimeServicesData,
                pages,
                &mut new_base,
            ))
            .is_err()
            {
                log::warn!("VOP {:#x}: failed to allocate 32-bit framebuffer", base);
                return None;
            }

            // Convert the current contents so the transition is seamless.
            let src = fb_base as *const u16;
            let dst = new_base as *mut u32;
            for y in 0..height {
                for x in 0..width {
                    let p = ptr::read_volatile(src.add(y * src_stride + x)) as u32;
                    let r = (p >> 11) & 0x1f;
                    let g = (p >> 5) & 0x3f;
                    let b = p & 0x1f;
                    let rgb = ((r << 3 | r >> 2) << 16) | ((g << 2 | g >> 4) << 8) | (b << 3 | b >> 2);
                    ptr::write_volatile(dst.add(y * width + x), rgb);
                }
            }
            for i in (width * height)..(pages * 1024) {
                ptr::write_volatile(dst.add(i), 0);
            }
            // The VOP reads DRAM directly: clean the new buffer to the PoC.
            let mut line = new_base;
            while line < new_base + pages * 4096 {
                core::arch::asm!("dc cvac, {}", in(reg) line);
                line += 64;
            }
            core::arch::asm!("dsb sy");

            wr(base, WIN0_SRC_ALPHA_CTRL, 0);
            wr(base, WIN0_YRGB_MST, new_base as u32);
            wr(base, WIN0_VIR, (rd(base, WIN0_VIR) & !0x3fff) | width as u32);
            wr(
                base,
                WIN0_CTRL0,
                (ctrl0 & !(FMT_MASK | RB_SWAP)) | (FMT_ARGB8888 << FMT_SHIFT),
            );
            wr(base, REG_CFG_DONE, 1);
            log::info!(
                "VOP {:#x}: scanout {:#x} RGB565 -> {:#x} XRGB8888 {}x{}",
                base,
                fb_base,
                new_base,
                width,
                height
            );
            return Some(new_base as u64);
        }
    }
    None
}
