//! RK3399 TSADC: CPU temperature, and a software over-temperature guard.
//!
//! Reference: Linux drivers/thermal/rockchip_thermal.c (rk3399_tsadc_data,
//! rk_tsadcv3_initialize) and drivers/clk/rockchip/clk-rk3399.c.
//!
//! U-Boot leaves the TSADC unconfigured, so there is no hardware thermal
//! shutdown. Linux runs the TSADC in auto mode, which also arms the
//! hardware TSHUT, but auto mode samples the GPU sensor too. With the GPU
//! power domain off (no GPU driver), a GPU conversion never completes and
//! wedges the controller until it is reset. So the CPU sensor (channel 0) is
//! converted on demand in user mode, and powerd polls it and powers the
//! board off at [`CRITICAL_MILLI_C`].

use std::thread;
use std::time::{Duration, Instant};

use log::warn;

use crate::mmio::{hiword_update, Mmio};

pub const TSADC_DEFAULT_BASE: usize = 0xff26_0000;

const USER_CON: usize = 0x00;
const AUTO_CON: usize = 0x04;
const INT_EN: usize = 0x08;
const INT_PD: usize = 0x0c;
const DATA0: usize = 0x20;

/// Power-up wait of 8 TSADC clocks (the reset value of inter_pd_soc).
const USER_CON_INTER_PD: u32 = 8 << 6;
const USER_CON_POWER_UP: u32 = 1 << 3;
const USER_CON_START: u32 = 1 << 5;
const INT_PD_USER_EOC: u32 = 1 << 16;
const DATA_MASK: u32 = 0x3ff;
const CPU_CHANNEL: u32 = 0;

// GRF test bits (offsets from the GRF base).
const GRF_SARADC_TESTBIT: usize = 0xe644;
const GRF_TSADC_TESTBIT_L: usize = 0xe648;
const GRF_TSADC_TESTBIT_H: usize = 0xe64c;
const GRF_SARADC_TESTBIT_ON: u32 = 0x10001 << 2;
const GRF_TSADC_TESTBIT_H_ON: u32 = 0x10001 << 2;
const GRF_TSADC_VCM_EN: u32 = 0x10001 << 7;

// CRU: clk_tsadc = xin24m / 32 = 750 kHz; gates; SRST_TSADC (id 232).
const CRU_CLKSEL_CON27: usize = 0x100 + 27 * 4;
const CRU_CLKGATE_CON9: usize = 0x300 + 9 * 4;
const CRU_CLKGATE_CON22: usize = 0x300 + 22 * 4;
const CRU_SOFTRST_CON14: usize = 0x400 + 14 * 4;
const CLK_TSADC_GATE_BIT: u32 = 10;
const PCLK_TSADC_GATE_BIT: u32 = 13;
const SRST_TSADC_BIT: u32 = 8;
const CLK_TSADC_DIV: u32 = 31;

/// Linux's critical trip for the Pinebook Pro CPU zone.
pub const CRITICAL_MILLI_C: i32 = 95_000;

/// rk3399_code_table: (ADC code, millidegrees Celsius), increasing. The
/// code is the inverted conversion result (1024 - q, what auto mode reports
/// with Q_SEL).
const TABLE: [(u32, i32); 34] = [
    (402, -40_000),
    (410, -35_000),
    (419, -30_000),
    (427, -25_000),
    (436, -20_000),
    (444, -15_000),
    (453, -10_000),
    (461, -5_000),
    (470, 0),
    (478, 5_000),
    (487, 10_000),
    (496, 15_000),
    (504, 20_000),
    (513, 25_000),
    (521, 30_000),
    (530, 35_000),
    (538, 40_000),
    (547, 45_000),
    (555, 50_000),
    (564, 55_000),
    (573, 60_000),
    (581, 65_000),
    (590, 70_000),
    (599, 75_000),
    (607, 80_000),
    (616, 85_000),
    (624, 90_000),
    (633, 95_000),
    (642, 100_000),
    (650, 105_000),
    (659, 110_000),
    (668, 115_000),
    (677, 120_000),
    (685, 125_000),
];

/// Convert a code to millidegrees, interpolating linearly like Linux.
fn code_to_milli_c(code: u32) -> Option<i32> {
    let first = TABLE[0];
    let last = TABLE[TABLE.len() - 1];
    if code < first.0 {
        return None;
    }
    if code > last.0 {
        // Implausible (a zero conversion result would read as 125 C).
        return None;
    }
    TABLE.windows(2).find(|w| code <= w[1].0).map(|w| {
        let ((c0, t0), (c1, t1)) = (w[0], w[1]);
        t0 + ((code - c0) as i64 * (t1 - t0) as i64 / (c1 - c0) as i64) as i32
    })
}

pub struct Tsadc {
    regs: Mmio,
    grf: Mmio,
    cru: Mmio,
}

impl Tsadc {
    pub fn new(cru_base: usize, grf_base: usize, base: usize) -> Result<Self, String> {
        let tsadc = Self {
            regs: Mmio::map(base, 0x100, true)?,
            grf: Mmio::map(grf_base + GRF_SARADC_TESTBIT, 0x0c, true)?,
            cru: Mmio::map(cru_base, 0x500, true)?,
        };
        tsadc.reset();
        Ok(tsadc)
    }

    /// Clocks on, reset pulse, analog power-up sequence
    /// (rk_tsadcv3_initialize): the GRF bits must go 0 -> 1 in order.
    fn reset(&self) {
        let cru = &self.cru;
        cru.w32(CRU_CLKSEL_CON27, hiword_update(0, 1, 15) | hiword_update(CLK_TSADC_DIV, 0x3ff, 0));
        cru.w32(CRU_CLKGATE_CON9, hiword_update(0, 1, CLK_TSADC_GATE_BIT));
        cru.w32(CRU_CLKGATE_CON22, hiword_update(0, 1, PCLK_TSADC_GATE_BIT));

        let grf = &self.grf;
        let (sar, l, h) = (0, GRF_TSADC_TESTBIT_L - GRF_SARADC_TESTBIT, GRF_TSADC_TESTBIT_H - GRF_SARADC_TESTBIT);
        grf.w32(sar, GRF_SARADC_TESTBIT_ON & 0xffff_0000);
        grf.w32(l, GRF_TSADC_VCM_EN & 0xffff_0000);
        grf.w32(h, (GRF_TSADC_VCM_EN | GRF_TSADC_TESTBIT_H_ON) & 0xffff_0000);

        cru.w32(CRU_SOFTRST_CON14, hiword_update(1, 1, SRST_TSADC_BIT));
        thread::sleep(Duration::from_micros(20));
        cru.w32(CRU_SOFTRST_CON14, hiword_update(0, 1, SRST_TSADC_BIT));

        grf.w32(l, GRF_TSADC_VCM_EN);
        grf.w32(h, GRF_TSADC_VCM_EN);
        thread::sleep(Duration::from_micros(100));
        grf.w32(sar, GRF_SARADC_TESTBIT_ON);
        grf.w32(h, GRF_TSADC_TESTBIT_H_ON);
        thread::sleep(Duration::from_micros(200));

        self.regs.w32(AUTO_CON, 0);
        self.regs.w32(INT_EN, 0);
        self.regs.w32(USER_CON, USER_CON_INTER_PD);
    }

    fn convert(&self, chn: u32) -> Option<u32> {
        let regs = &self.regs;
        regs.w32(INT_PD, u32::MAX);
        regs.w32(USER_CON, USER_CON_INTER_PD | USER_CON_POWER_UP | chn);
        regs.w32(USER_CON, USER_CON_INTER_PD | USER_CON_POWER_UP | USER_CON_START | chn);
        let start = Instant::now();
        let done = loop {
            if regs.r32(INT_PD) & INT_PD_USER_EOC != 0 {
                break true;
            }
            if start.elapsed() > Duration::from_millis(5) {
                break false;
            }
            thread::sleep(Duration::from_micros(50));
        };
        let q = regs.r32(DATA0 + chn as usize * 4) & DATA_MASK;
        regs.w32(USER_CON, USER_CON_INTER_PD);
        regs.w32(INT_PD, u32::MAX);
        done.then_some(q)
    }

    /// CPU temperature in millidegrees Celsius.
    pub fn cpu_milli_c(&self) -> Option<i32> {
        let q = match self.convert(CPU_CHANNEL) {
            Some(q) => q,
            None => {
                warn!("TSADC: conversion timed out, resetting the controller");
                self.reset();
                self.convert(CPU_CHANNEL)?
            }
        };
        code_to_milli_c(1024 - q)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion() {
        assert_eq!(code_to_milli_c(470), Some(0));
        assert_eq!(code_to_milli_c(633), Some(95_000));
        assert_eq!(code_to_milli_c(401), None);
        assert_eq!(code_to_milli_c(685), Some(125_000));
        assert_eq!(code_to_milli_c(1024), None);
        assert!(code_to_milli_c(474).is_some_and(|t| t > 0 && t < 5_000));
    }
}
