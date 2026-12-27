//! Broadcom AI (AXI) chip: core enumeration from the EROM, core
//! reset/disable through the wrapper registers, and ARM CR4 control.
//!
//! References: Linux brcmfmac chip.c (brcmf_chip_dmp_erom_scan,
//! brcmf_chip_ai_coredisable/resetcore, brcmf_chip_cr4_set_passive/active,
//! brcmf_chip_tcm_ramsize/rambase), chipcommon.h, include/linux/bcma/bcma.h.

use std::time::Duration;

use log::{debug, info};

use crate::backplane::Backplane;
use crate::hw::{poll_until, sleep_ms};
use crate::sdio::SdioResult;

pub const SI_ENUM_BASE: u32 = 0x1800_0000;

// Core ids (bcma.h)
pub const CORE_CHIPCOMMON: u16 = 0x800;
pub const CORE_80211: u16 = 0x812;
pub const CORE_PMU: u16 = 0x827;
pub const CORE_SDIO_DEV: u16 = 0x829;
pub const CORE_ARM_CR4: u16 = 0x83e;
pub const CORE_GCI: u16 = 0x840;

// ChipCommon registers
pub const CC_CHIPID: u32 = 0x00;
pub const CC_CAPS: u32 = 0x04;
pub const CC_CAPS_EXT: u32 = 0xac;
pub const CC_EROMPTR: u32 = 0xfc;
pub const PMU_CONTROL: u32 = 0x600;
pub const PMU_CAPS: u32 = 0x604;
pub const PMU_CHIPCONTROL_ADDR: u32 = 0x650;
pub const PMU_CHIPCONTROL_DATA: u32 = 0x654;
const CC_CAP_PMU: u32 = 0x1000_0000;
const CC_CAP_EXT_AOB_PRESENT: u32 = 0x40;

// Wrapper registers (bcma.h)
const BCMA_IOCTL: u32 = 0x408;
const BCMA_IOCTL_CLK: u32 = 0x0001;
const BCMA_IOCTL_FGC: u32 = 0x0002;
const BCMA_RESET_CTL: u32 = 0x800;
const BCMA_RESET_CTL_RESET: u32 = 0x0001;

const ARMCR4_IOCTL_CPUHALT: u32 = 0x0020;
const D11_IOCTL_PHYCLOCKEN: u32 = 0x0004;
const D11_IOCTL_PHYRESET: u32 = 0x0008;

// ARM CR4 core registers
const ARMCR4_CAP: u32 = 0x04;
const ARMCR4_BANKIDX: u32 = 0x40;
const ARMCR4_BANKINFO: u32 = 0x44;

// EROM descriptors
const DESC_TYPE_MASK: u32 = 0xf;
const DESC_EMPTY: u32 = 0x0;
const DESC_VALID: u32 = 0x1;
const DESC_COMPONENT: u32 = 0x1;
const DESC_MASTER_PORT: u32 = 0x3;
const DESC_ADDRESS: u32 = 0x5;
const DESC_ADDRSIZE_GT32: u32 = 0x8;
const DESC_EOT: u32 = 0xf;
const SLAVE_TYPE_SLAVE: u32 = 0;
const SLAVE_TYPE_SWRAP: u32 = 2;
const SLAVE_TYPE_MWRAP: u32 = 3;
const SLAVE_SIZE_DESC: u32 = 3;

#[derive(Clone, Copy, Debug)]
pub struct Core {
    pub id: u16,
    pub base: u32,
    pub wrap: u32,
    pub rev: u8,
}

pub struct Chip {
    pub cores: Vec<Core>,
    pub pmu_base: u32,
    pub pmu_rev: u32,
    pub ram_base: u32,
    pub ram_size: u32,
}

impl Chip {
    pub fn core(&self, id: u16) -> Option<Core> {
        self.cores.iter().copied().find(|c| c.id == id)
    }

    pub fn sdio_core(&self) -> Core {
        self.core(CORE_SDIO_DEV).expect("checked in attach")
    }
}

struct Erom {
    addr: u32,
}

impl Erom {
    fn desc(&mut self, bp: &mut Backplane) -> SdioResult<(u32, u32)> {
        let v = bp.read32(self.addr)?;
        self.addr += 4;
        let mut ty = v & DESC_TYPE_MASK;
        if ty & !DESC_ADDRSIZE_GT32 == DESC_ADDRESS {
            ty = DESC_ADDRESS;
        }
        Ok((v, ty))
    }

    /// Slave register base and wrapper base of the current component.
    fn regaddr(&mut self, bp: &mut Backplane) -> Result<(u32, u32), String> {
        let e = |e| format!("EROM read failed: {e:?}");
        let (_, ty) = self.desc(bp).map_err(e)?;
        let wraptype = match ty {
            DESC_MASTER_PORT => SLAVE_TYPE_MWRAP,
            DESC_ADDRESS => {
                self.addr -= 4;
                SLAVE_TYPE_SWRAP
            }
            _ => {
                self.addr -= 4;
                return Err(format!("unexpected EROM descriptor type {ty:#x}"));
            }
        };
        let (mut base, mut wrap) = (0, 0);
        loop {
            let (v, ty) = loop {
                let (v, ty) = self.desc(bp).map_err(e)?;
                if ty == DESC_EOT {
                    self.addr -= 4;
                    return Err("EROM ended inside a component".into());
                }
                if ty == DESC_ADDRESS || ty == DESC_COMPONENT {
                    break (v, ty);
                }
            };
            if ty == DESC_COMPONENT {
                self.addr -= 4;
                return Ok((base, wrap));
            }
            if v & DESC_ADDRSIZE_GT32 != 0 {
                self.desc(bp).map_err(e)?;
            }
            let sztype = (v >> 4) & 3;
            if sztype == SLAVE_SIZE_DESC {
                let (sz, _) = self.desc(bp).map_err(e)?;
                if sz & DESC_ADDRSIZE_GT32 != 0 {
                    self.desc(bp).map_err(e)?;
                }
            }
            if sztype > 1 {
                continue;
            }
            let stype = (v >> 6) & 3;
            if base == 0 && stype == SLAVE_TYPE_SLAVE {
                base = v & 0xffff_f000;
            }
            if wrap == 0 && stype == wraptype {
                wrap = v & 0xffff_f000;
            }
            if base != 0 && wrap != 0 {
                return Ok((base, wrap));
            }
        }
    }
}

fn erom_scan(bp: &mut Backplane) -> Result<Vec<Core>, String> {
    let e = |e| format!("EROM read failed: {e:?}");
    let mut erom = Erom {
        addr: bp.read32(SI_ENUM_BASE + CC_EROMPTR).map_err(e)?,
    };
    let start = erom.addr;
    let mut words = Vec::new();
    for i in 0..16 {
        words.push(bp.read32(start + 4 * i).map_err(e)?);
    }
    debug!("EROM at {start:#010x}: {words:08x?}");
    let mut cores = Vec::new();
    for _ in 0..4096 {
        let (v, ty) = erom.desc(bp).map_err(e)?;
        if ty == DESC_EOT {
            return Ok(cores);
        }
        if v & DESC_VALID == 0 || ty == DESC_EMPTY || ty != DESC_COMPONENT {
            continue;
        }
        let id = ((v >> 8) & 0xfff) as u16;
        let (v, _) = erom.desc(bp).map_err(e)?;
        if v & DESC_TYPE_MASK != DESC_COMPONENT {
            return Err(format!("EROM: component without second word ({v:#x})"));
        }
        let nmw = (v >> 14) & 0x1f;
        let nsw = (v >> 19) & 0x1f;
        let rev = (v >> 24) as u8;
        if nmw + nsw == 0 && id != CORE_PMU && id != CORE_GCI {
            continue;
        }
        match erom.regaddr(bp) {
            Ok((base, wrap)) => cores.push(Core {
                id,
                base,
                wrap,
                rev,
            }),
            Err(err) => debug!("EROM: core {id:#x}: {err}"),
        }
    }
    Err("EROM has no end marker".into())
}

fn core_disable(bp: &mut Backplane, c: &Core, prereset: u32, reset: u32) -> SdioResult<()> {
    if bp.read32(c.wrap + BCMA_RESET_CTL)? & BCMA_RESET_CTL_RESET == 0 {
        bp.write32(
            c.wrap + BCMA_IOCTL,
            prereset | BCMA_IOCTL_FGC | BCMA_IOCTL_CLK,
        )?;
        bp.read32(c.wrap + BCMA_IOCTL)?;
        bp.write32(c.wrap + BCMA_RESET_CTL, BCMA_RESET_CTL_RESET)?;
        let mut ok = true;
        let _ = poll_until(Duration::from_micros(300), || {
            match bp.read32(c.wrap + BCMA_RESET_CTL) {
                Ok(v) => v == BCMA_RESET_CTL_RESET,
                Err(_) => {
                    ok = false;
                    true
                }
            }
        });
    }
    bp.write32(c.wrap + BCMA_IOCTL, reset | BCMA_IOCTL_FGC | BCMA_IOCTL_CLK)?;
    bp.read32(c.wrap + BCMA_IOCTL)?;
    Ok(())
}

fn core_reset(
    bp: &mut Backplane,
    c: &Core,
    prereset: u32,
    reset: u32,
    postreset: u32,
) -> SdioResult<()> {
    core_disable(bp, c, prereset, reset)?;
    for _ in 0..50 {
        if bp.read32(c.wrap + BCMA_RESET_CTL)? & BCMA_RESET_CTL_RESET == 0 {
            break;
        }
        bp.write32(c.wrap + BCMA_RESET_CTL, 0)?;
        std::thread::sleep(Duration::from_micros(50));
    }
    bp.write32(c.wrap + BCMA_IOCTL, postreset | BCMA_IOCTL_CLK)?;
    bp.read32(c.wrap + BCMA_IOCTL)?;
    Ok(())
}

/// Enumerate the cores, find the PMU and RAM, and halt the ARM CR4 with
/// the 802.11 cores disabled, ready for a firmware download.
pub fn attach(bp: &mut Backplane, ram_base: u32) -> Result<Chip, String> {
    let e = |e| format!("backplane access failed: {e:?}");
    let chipid = bp.read32(SI_ENUM_BASE + CC_CHIPID).map_err(e)?;
    if (chipid >> 28) & 0xf != 1 {
        return Err(format!("chip {chipid:#x} is not an AXI chip"));
    }
    let cores = erom_scan(bp)?;
    for c in &cores {
        info!(
            "core {:#05x} rev {:2} at {:#010x} wrapper {:#010x}",
            c.id, c.rev, c.base, c.wrap
        );
    }
    let mut chip = Chip {
        cores,
        pmu_base: SI_ENUM_BASE,
        pmu_rev: 0,
        ram_base,
        ram_size: 0,
    };
    let cc = chip.core(CORE_CHIPCOMMON).ok_or("no ChipCommon core")?;
    chip.core(CORE_SDIO_DEV).ok_or("no SDIO device core")?;
    let cr4 = chip.core(CORE_ARM_CR4).ok_or("no ARM CR4 core")?;

    let caps = bp.read32(cc.base + CC_CAPS).map_err(e)?;
    let caps_ext = bp.read32(cc.base + CC_CAPS_EXT).map_err(e)?;
    if cc.rev >= 35 && caps_ext & CC_CAP_EXT_AOB_PRESENT != 0 {
        if let Some(pmu) = chip.core(CORE_PMU) {
            chip.pmu_base = pmu.base;
        }
    } else {
        chip.pmu_base = cc.base;
    }
    if caps & CC_CAP_PMU != 0 {
        chip.pmu_rev = bp.read32(chip.pmu_base + PMU_CAPS).map_err(e)? & 0xff;
    }
    info!(
        "ChipCommon rev {} caps {caps:#010x} ext {caps_ext:#010x}; PMU at {:#010x} rev {}",
        cc.rev, chip.pmu_base, chip.pmu_rev
    );

    set_passive(bp, &chip)?;

    // TCM size from the CR4 bank registers.
    let corecap = bp.read32(cr4.base + ARMCR4_CAP).map_err(e)?;
    let banks = (corecap & 0xf) + ((corecap >> 4) & 0xf);
    for idx in 0..banks {
        bp.write32(cr4.base + ARMCR4_BANKIDX, idx).map_err(e)?;
        let info = bp.read32(cr4.base + ARMCR4_BANKINFO).map_err(e)?;
        let blk = if info & 0x200 != 0 { 1024 } else { 8192 };
        chip.ram_size += ((info & 0x7f) + 1) * blk;
    }
    if chip.ram_size == 0 || chip.ram_size > 4 << 20 {
        return Err(format!("implausible RAM size {:#x}", chip.ram_size));
    }
    info!(
        "RAM {:#x} bytes at {:#x} ({banks} banks)",
        chip.ram_size, chip.ram_base
    );
    Ok(chip)
}

/// Halt the CR4 (clock on) and put the 802.11 cores in reset.
pub fn set_passive(bp: &mut Backplane, chip: &Chip) -> Result<(), String> {
    let e = |e| format!("core reset failed: {e:?}");
    let cr4 = chip.core(CORE_ARM_CR4).ok_or("no ARM CR4 core")?;
    let halt = bp.read32(cr4.wrap + BCMA_IOCTL).map_err(e)? & ARMCR4_IOCTL_CPUHALT;
    core_reset(bp, &cr4, halt, ARMCR4_IOCTL_CPUHALT, ARMCR4_IOCTL_CPUHALT).map_err(e)?;
    for d11 in chip.cores.iter().filter(|c| c.id == CORE_80211) {
        core_disable(
            bp,
            d11,
            D11_IOCTL_PHYRESET | D11_IOCTL_PHYCLOCKEN,
            D11_IOCTL_PHYCLOCKEN,
        )
        .map_err(e)?;
    }
    Ok(())
}

/// Release the CR4 from halt so it runs the downloaded firmware.
pub fn set_active(bp: &mut Backplane, chip: &Chip) -> Result<(), String> {
    let cr4 = chip.core(CORE_ARM_CR4).ok_or("no ARM CR4 core")?;
    core_reset(bp, &cr4, ARMCR4_IOCTL_CPUHALT, 0, 0)
        .map_err(|e| format!("CR4 start failed: {e:?}"))?;
    sleep_ms(1);
    Ok(())
}

/// Save/restore engine availability (4345: PMU chipcontrol 3 bit 2).
pub fn sr_capable(bp: &mut Backplane, chip: &Chip) -> SdioResult<bool> {
    if chip.pmu_rev < 17 {
        return Ok(false);
    }
    bp.write32(chip.pmu_base + PMU_CHIPCONTROL_ADDR, 3)?;
    Ok(bp.read32(chip.pmu_base + PMU_CHIPCONTROL_DATA)? & (1 << 2) != 0)
}
