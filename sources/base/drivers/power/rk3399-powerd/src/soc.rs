//! RK3399 clock gates/rates and pin muxing needed by the PMU-domain I2C
//! controllers and the GPIO banks.
//!
//! References: Linux drivers/clk/rockchip/clk-rk3399.c, clk-pll.c and
//! drivers/pinctrl/pinctrl-rockchip.c (rk3399_pin_ctrl).
//!
//! - PMUCRU (0xff750000): PPLL CON0..3 at 0x00..0x0c.
//!   PMU_CLKSEL_CON(n) = 0x80 + 4n, PMU_CLKGATE_CON(n) = 0x100 + 4n.
//!   clk_i2c0_pmu = PPLL / (PMU_CLKSEL_CON2[6:0] + 1), gate PMU_CLKGATE_CON0 bit 9
//!   clk_i2c4_pmu = PPLL / (PMU_CLKSEL_CON3[6:0] + 1), gate PMU_CLKGATE_CON0 bit 10
//!   pclk_i2c0_pmu gate PMU_CLKGATE_CON1 bit 7, pclk_i2c4_pmu bit 8
//!   pclk_gpio0_pmu / pclk_gpio1_pmu gate PMU_CLKGATE_CON1 bits 3 / 4
//! - CRU (0xff760000): pclk_gpio2/3/4 gate CLKGATE_CON31 (0x37c) bits 3/4/5.
//! - Iomux: GPIO0/1 in PMUGRF (0xff320000) at bank*0x10 + (pin/8)*4,
//!   GPIO2..4 in GRF (0xff770000) at 0xe000 + (bank-2)*0x10 + (pin/8)*4;
//!   2 bits per pin at (pin%8)*2, hiword-masked.
//!
//! Gate bits are 1 = gated. All writes use the hiword mask so only the
//! intended bits change, and every write is logged with before/after values.

use log::{info, warn};

use crate::mmio::{hiword_update, Mmio};

pub const PMUCRU_DEFAULT_BASE: usize = 0xff75_0000;
pub const CRU_DEFAULT_BASE: usize = 0xff76_0000;
pub const PMUGRF_DEFAULT_BASE: usize = 0xff32_0000;
pub const GRF_DEFAULT_BASE: usize = 0xff77_0000;

const OSC_HZ: u64 = 24_000_000;
/// PPLL rate configured by the firmware per rk3399.dtsi (676 MHz). Used as a
/// worst case (highest plausible input clock) when PPLL cannot be read.
pub const PPLL_NOMINAL_HZ: u64 = 676_000_000;

const PMU_CLKSEL_CON: usize = 0x80;
const PMU_CLKGATE_CON: usize = 0x100;
const CRU_CLKGATE_CON31: usize = 0x300 + 4 * 31;
const GRF_IOMUX_BASE: usize = 0xe000;

/// Static description of one PMU-domain I2C controller.
#[derive(Clone, Copy, Debug)]
pub struct I2cClocks {
    pub name: &'static str,
    pub base: usize,
    /// PMU_CLKSEL_CON index holding the divider in bits [6:0].
    clksel: usize,
    /// PMU_CLKGATE_CON0 bit of the "i2c" clock.
    sclk_gate_bit: u32,
    /// PMU_CLKGATE_CON1 bit of the APB clock.
    pclk_gate_bit: u32,
    /// Default pins (from rk3399.dtsi) if the DT pinctrl can't be resolved.
    pub default_pins: &'static [crate::dt::PinMux],
}

pub const I2C0: I2cClocks = I2cClocks {
    name: "i2c0",
    base: 0xff3c_0000,
    clksel: 2,
    sclk_gate_bit: 9,
    pclk_gate_bit: 7,
    // i2c0_xfer: GPIO1_B7, GPIO1_C0, function 2
    default_pins: &[
        crate::dt::PinMux {
            bank: 1,
            pin: 15,
            func: 2,
        },
        crate::dt::PinMux {
            bank: 1,
            pin: 16,
            func: 2,
        },
    ],
};

pub const I2C4: I2cClocks = I2cClocks {
    name: "i2c4",
    base: 0xff3d_0000,
    clksel: 3,
    sclk_gate_bit: 10,
    pclk_gate_bit: 8,
    // i2c4_xfer: GPIO1_B4, GPIO1_B3, function 1
    default_pins: &[
        crate::dt::PinMux {
            bank: 1,
            pin: 12,
            func: 1,
        },
        crate::dt::PinMux {
            bank: 1,
            pin: 11,
            func: 1,
        },
    ],
};

pub fn i2c_clocks_for(base: usize) -> Option<I2cClocks> {
    [I2C0, I2C4].into_iter().find(|c| c.base == base)
}

pub struct Soc {
    pmucru: Option<Mmio>,
    cru: Option<Mmio>,
    pmugrf: Option<Mmio>,
    grf_iomux: Option<Mmio>,
}

fn map_logged(name: &str, base: usize, len: usize) -> Option<Mmio> {
    match Mmio::map(base, len, true) {
        Ok(m) => Some(m),
        Err(err) => {
            warn!("cannot map {name}: {err}");
            None
        }
    }
}

impl Soc {
    pub fn new(pmucru: usize, cru: usize, pmugrf: usize, grf: usize) -> Self {
        Self {
            pmucru: map_logged("PMUCRU", pmucru, 0x200),
            cru: map_logged("CRU", cru, 0x400),
            pmugrf: map_logged("PMUGRF", pmugrf, 0x100),
            grf_iomux: map_logged("GRF iomux", grf + GRF_IOMUX_BASE, 0x100),
        }
    }

    fn ppll_hz(&self) -> Option<u64> {
        let regs = self.pmucru.as_ref()?;
        let con0 = regs.r32(0x00);
        let con1 = regs.r32(0x04);
        let con2 = regs.r32(0x08);
        let con3 = regs.r32(0x0c);
        let mode = (con3 >> 8) & 3;
        let fbdiv = u64::from(con0 & 0xfff);
        let refdiv = u64::from(con1 & 0x3f);
        let postdiv1 = u64::from((con1 >> 8) & 7);
        let postdiv2 = u64::from((con1 >> 12) & 7);
        let frac = u64::from(con2 & 0xff_ffff);
        let dsmpd = (con3 >> 3) & 1;
        let pwrdown = con3 & 1;
        let rate = match mode {
            0 => Some(OSC_HZ),
            2 => Some(32_768),
            1 if pwrdown == 0 && refdiv != 0 && postdiv1 != 0 && postdiv2 != 0 && fbdiv != 0 => {
                let mut rate = OSC_HZ * fbdiv / refdiv;
                if dsmpd == 0 {
                    rate += ((OSC_HZ * frac) / refdiv) >> 24;
                }
                Some(rate / postdiv1 / postdiv2)
            }
            _ => None,
        };
        info!(
            "PPLL CON0-3 {con0:#010x} {con1:#010x} {con2:#010x} {con3:#010x} => {}",
            rate.map_or("unknown".to_string(), |r| format!("{r} Hz"))
        );
        rate
    }

    /// Make sure the I2C controller clocks are running (ungating them only
    /// if gated) and return the "i2c" (function) clock rate.
    pub fn prepare_i2c_clocks(&self, c: &I2cClocks) -> Option<u64> {
        let Some(pmucru) = self.pmucru.as_ref() else {
            warn!("{}: PMUCRU not mapped, clock state unknown", c.name);
            return None;
        };
        let gate0_off = PMU_CLKGATE_CON;
        let gate1_off = PMU_CLKGATE_CON + 4;
        let gate0 = pmucru.r32(gate0_off);
        let gate1 = pmucru.r32(gate1_off);
        info!(
            "{}: PMU_CLKGATE_CON0 {gate0:#010x} (sclk bit {} {}), PMU_CLKGATE_CON1 {gate1:#010x} (pclk bit {} {})",
            c.name,
            c.sclk_gate_bit,
            if gate0 & (1 << c.sclk_gate_bit) != 0 { "GATED" } else { "on" },
            c.pclk_gate_bit,
            if gate1 & (1 << c.pclk_gate_bit) != 0 { "GATED" } else { "on" },
        );
        if gate0 & (1 << c.sclk_gate_bit) != 0 {
            pmucru.w32(gate0_off, hiword_update(0, 1, c.sclk_gate_bit));
            info!(
                "{}: ungated clk_{}_pmu: PMU_CLKGATE_CON0 {gate0:#010x} -> {:#010x}",
                c.name,
                c.name,
                pmucru.r32(gate0_off)
            );
        }
        if gate1 & (1 << c.pclk_gate_bit) != 0 {
            pmucru.w32(gate1_off, hiword_update(0, 1, c.pclk_gate_bit));
            info!(
                "{}: ungated pclk_{}_pmu: PMU_CLKGATE_CON1 {gate1:#010x} -> {:#010x}",
                c.name,
                c.name,
                pmucru.r32(gate1_off)
            );
        }

        let sel_off = PMU_CLKSEL_CON + 4 * c.clksel;
        let sel = pmucru.r32(sel_off);
        let div = u64::from(sel & 0x7f) + 1;
        let ppll = self.ppll_hz()?;
        let rate = ppll / div;
        info!(
            "{}: PMU_CLKSEL_CON{} {sel:#010x}: clk = PPLL {ppll} Hz / {div} = {rate} Hz",
            c.name, c.clksel
        );
        Some(rate)
    }

    fn iomux_reg(&self, bank: u32, pin: u32) -> Option<(&Mmio, usize, &'static str)> {
        let group = (pin / 8) as usize * 4;
        match bank {
            0 | 1 => Some((
                self.pmugrf.as_ref()?,
                bank as usize * 0x10 + group,
                "PMUGRF",
            )),
            2..=4 => Some((
                self.grf_iomux.as_ref()?,
                (bank as usize - 2) * 0x10 + group,
                "GRF",
            )),
            _ => None,
        }
    }

    fn iomux_desc(bank: u32, pin: u32) -> String {
        let port = ['A', 'B', 'C', 'D'][(pin / 8) as usize % 4];
        format!("GPIO{bank}_{port}{}", pin % 8)
    }

    /// Read the current iomux function of a pin.
    pub fn iomux_get(&self, bank: u32, pin: u32) -> Option<u32> {
        let (regs, off, _) = self.iomux_reg(bank, pin)?;
        Some((regs.r32(off) >> ((pin % 8) * 2)) & 3)
    }

    /// Set the iomux function of the given pins if they differ.
    pub fn apply_pinmux(&self, what: &str, pins: &[crate::dt::PinMux]) {
        for p in pins {
            let desc = Self::iomux_desc(p.bank, p.pin);
            if p.pin >= 32 || p.func > 3 {
                warn!("{what}: unsupported pin config {p:?}, skipping");
                continue;
            }
            let Some((regs, off, grf_name)) = self.iomux_reg(p.bank, p.pin) else {
                warn!("{what}: cannot access iomux for {desc}, leaving as is");
                continue;
            };
            let shift = (p.pin % 8) * 2;
            let before = regs.r32(off);
            let cur = (before >> shift) & 3;
            if cur == p.func {
                info!(
                    "{what}: {desc} already function {cur} ({grf_name}+{off:#x} = {before:#010x})"
                );
                continue;
            }
            regs.w32(off, hiword_update(p.func, 3, shift));
            let after = regs.r32(off);
            info!(
                "{what}: {desc} function {cur} -> {}: {grf_name}+{off:#x} {before:#010x} -> {after:#010x}",
                p.func
            );
        }
    }

    /// Make sure a GPIO bank's APB clock is running (ungate only if gated).
    pub fn prepare_gpio_clock(&self, bank: usize) {
        let (regs, off, bit, name) = match bank {
            0 | 1 => match self.pmucru.as_ref() {
                Some(r) => (r, PMU_CLKGATE_CON + 4, 3 + bank as u32, "PMU_CLKGATE_CON1"),
                None => return,
            },
            2..=4 => match self.cru.as_ref() {
                Some(r) => (r, CRU_CLKGATE_CON31, 3 + (bank as u32 - 2), "CLKGATE_CON31"),
                None => return,
            },
            _ => return,
        };
        let before = regs.r32(off);
        if before & (1 << bit) == 0 {
            info!("pclk_gpio{bank} is on ({name} {before:#010x})");
            return;
        }
        regs.w32(off, hiword_update(0, 1, bit));
        info!(
            "ungated pclk_gpio{bank}: {name} {before:#010x} -> {:#010x}",
            regs.r32(off)
        );
    }
}
