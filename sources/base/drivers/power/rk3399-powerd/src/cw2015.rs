//! CellWise CW2015 fuel gauge (read-only apart from waking it up).
//!
//! Reference: Linux drivers/power/supply/cw2015_battery.c.
//! The battery profile (0x10..0x4f) and CONFIG are never written: if the
//! firmware or a previous OS left no profile, the gauge's defaults are used.

use log::{info, warn};

use crate::i2c::{I2c, I2cError};

const REG_VERSION: u8 = 0x00;
const REG_VCELL: u8 = 0x02;
const REG_SOC: u8 = 0x04;
const REG_RRT_ALERT: u8 = 0x06;
const REG_CONFIG: u8 = 0x08;
const REG_MODE: u8 = 0x0a;

const MODE_SLEEP_MASK: u8 = 0b11 << 6;
const MODE_SLEEP: u8 = 0b11 << 6;
const MODE_NORMAL: u8 = 0x00;
const CONFIG_UPDATE_FLG: u8 = 1 << 1;
const RRT_MASK: u16 = 0x1fff;
const RRT_ALERT: u16 = 1 << 15;
const VCELL_MASK: u16 = 0x3fff;
const VCELL_UV_PER_LSB: u32 = 305;

pub struct Cw2015 {
    addr: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub voltage_uv: u32,
    /// State of charge in percent (0..=100 normally).
    pub soc: u8,
    /// Remaining run time in minutes as estimated by the gauge.
    pub rrt_min: u16,
    pub alert: bool,
}

impl Cw2015 {
    pub fn new(addr: u8) -> Self {
        Self { addr }
    }

    /// Probe the gauge and wake it from sleep mode if necessary.
    pub fn init(&self, i2c: &I2c) -> Result<(), I2cError> {
        let version = i2c.read_reg(self.addr, REG_VERSION)?;
        let config = i2c.read_reg(self.addr, REG_CONFIG)?;
        let mode = i2c.read_reg(self.addr, REG_MODE)?;
        info!(
            "CW2015 at {:#04x}: VERSION {version:#04x} CONFIG {config:#04x} MODE {mode:#04x}",
            self.addr
        );
        if config & CONFIG_UPDATE_FLG == 0 {
            warn!("CW2015: no battery profile loaded (CONFIG.UPDATE_FLG clear); readings use the gauge defaults");
        }
        if mode & MODE_SLEEP_MASK == MODE_SLEEP {
            info!("CW2015: in sleep mode, waking (MODE {mode:#04x} -> {MODE_NORMAL:#04x})");
            i2c.write_reg(self.addr, REG_MODE, MODE_NORMAL)?;
            let after = i2c.read_reg(self.addr, REG_MODE)?;
            info!("CW2015: MODE now {after:#04x}");
        }
        Ok(())
    }

    /// Is the gauge in sleep mode? Woken again if so (another agent, e.g. a
    /// reset of the gauge, might have put it back to sleep).
    fn ensure_awake(&self, i2c: &I2c) -> Result<(), I2cError> {
        let mode = i2c.read_reg(self.addr, REG_MODE)?;
        if mode & MODE_SLEEP_MASK == MODE_SLEEP {
            warn!("CW2015: found in sleep mode (MODE {mode:#04x}), waking");
            i2c.write_reg(self.addr, REG_MODE, MODE_NORMAL)?;
        }
        Ok(())
    }

    fn read_word(&self, i2c: &I2c, reg: u8) -> Result<u16, I2cError> {
        let mut b = [0u8; 2];
        i2c.read_regs(self.addr, reg, &mut b)?;
        Ok(u16::from_be_bytes(b))
    }

    pub fn read(&self, i2c: &I2c) -> Result<Reading, I2cError> {
        self.ensure_awake(i2c)?;
        // Word registers are big endian and read with one 2-byte transfer
        // each, as Linux does (cw_read_word). VCELL is averaged over three
        // samples like Linux.
        let mut vsum: u32 = 0;
        for _ in 0..3 {
            vsum += u32::from(self.read_word(i2c, REG_VCELL)? & VCELL_MASK);
        }
        let vcell = vsum / 3;
        let mut soc = [0u8; 2];
        i2c.read_regs(self.addr, REG_SOC, &mut soc)?;
        let rrt = self.read_word(i2c, REG_RRT_ALERT)?;
        Ok(Reading {
            voltage_uv: vcell * VCELL_UV_PER_LSB,
            soc: soc[0],
            rrt_min: rrt & RRT_MASK,
            alert: rrt & RRT_ALERT != 0,
        })
    }
}
