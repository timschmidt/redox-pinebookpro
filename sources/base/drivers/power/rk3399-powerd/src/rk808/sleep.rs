//! RK808 sleep settings, held only for the duration of one kernel request.
//! Only the power daemon owns this PMIC. The same thread performs DVFS.

use super::{ldo_mask, ldo_uv, I2c, I2cError, Rk808};
use log::warn;

const DCDC_EN: u8 = 0x23;
const LDO_EN: u8 = 0x24;
const SLEEP_SET_OFF1: u8 = 0x25;
const SLEEP_SET_OFF2: u8 = 0x26;

struct Change {
    reg: u8,
    mask: u8,
    old: u8,
    new: u8,
}

#[must_use = "dropping the guard restores the pre-suspend settings"]
pub(crate) struct SleepSettings<'a> {
    bus: &'a I2c,
    addr: u8,
    changes: Vec<Change>,
    touched: usize,
}

impl Rk808 {
    /// Copy live selectors to the sleep bank for supplies remaining
    /// enabled. The optional test switches off only the Pinebook Pro
    /// regulator-off-in-suspend group. LDO1/2 are unused on this board.
    pub(crate) fn prepare_suspend<'a>(
        &self,
        bus: &'a I2c,
        rails_off: bool,
    ) -> Result<SleepSettings<'a>, I2cError> {
        let mut settings = SleepSettings {
            bus,
            addr: self.addr,
            changes: Vec::new(),
            touched: 0,
        };
        // Bits 4 and 7 in SLEEP_SET_OFF1 are reserved. Leave disabled
        // outputs and the unused LDOs' settings alone.
        let dcdc = bus.read_reg(self.addr, DCDC_EN)? & 0x6f;
        let ldo = bus.read_reg(self.addr, LDO_EN)? & 0xfc;
        // BUCK1/2, SWITCH1/2 and LDO5/7. Never disable DDR (BUCK3),
        // VCC_1V8 (BUCK4), the PMU PLL (LDO3) or VCC_3V0 (LDO8).
        let (dcdc_off, ldo_off) = if rails_off { (0x63, 0x50) } else { (0, 0) };
        for (bit, on, mask) in [(0, 0x2f, 0x3f), (1, 0x33, 0x3f), (3, 0x38, 0x0f)] {
            if dcdc & !dcdc_off & (1 << bit) != 0 {
                settings.plan(on + 1, mask, bus.read_reg(self.addr, on)?)?;
            }
        }
        for num in 3..=8 {
            if ldo & !ldo_off & (1 << (num - 1)) != 0 {
                let on = 0x3b + (num - 1) * 2;
                let mask = ldo_mask(num);
                let code = bus.read_reg(self.addr, on)? & mask;
                if ldo_uv(num, code).is_none() {
                    warn!("RK808: LDO{num} has unknown selector {code}");
                    return Err(I2cError::Invalid("unknown LDO voltage"));
                }
                settings.plan(on + 1, mask, code)?;
            }
        }
        settings.plan(SLEEP_SET_OFF1, dcdc, dcdc_off)?;
        settings.plan(SLEEP_SET_OFF2, ldo, ldo_off)?;

        // Finish all reads and validation before the first write. A lost
        // ACK can still mean the PMIC accepted the write, so include the
        // current register in rollback before touching the bus.
        for change in &settings.changes {
            settings.touched += 1;
            settings.write_checked(change, change.new)?;
        }
        Ok(settings)
    }
}

impl SleepSettings<'_> {
    fn plan(&mut self, reg: u8, mask: u8, value: u8) -> Result<(), I2cError> {
        let old = self.bus.read_reg(self.addr, reg)?;
        let new = (old & !mask) | (value & mask);
        if old != new {
            self.changes.push(Change { reg, mask, old, new });
        }
        Ok(())
    }

    fn write_checked(&self, change: &Change, value: u8) -> Result<(), I2cError> {
        self.bus.write_reg(self.addr, change.reg, value)?;
        let actual = self.bus.read_reg(self.addr, change.reg)?;
        if (actual ^ value) & change.mask != 0 {
            warn!("RK808: sleep register {:#04x} reads {actual:#04x}, wrote {value:#04x}", change.reg);
            return Err(I2cError::Invalid("sleep setting did not latch"));
        }
        Ok(())
    }

    /// Try every saved register even if the first restore fails. Never
    /// replay a failed write in Drop after an explicit restore.
    pub(crate) fn restore(&mut self) -> Result<(), I2cError> {
        let mut result = Ok(());
        while self.touched > 0 {
            self.touched -= 1;
            let change = &self.changes[self.touched];
            if let Err(err) = self.write_checked(change, change.old) {
                warn!("RK808: failed to restore sleep register {:#04x}: {err}", change.reg);
                result = Err(err);
            }
        }
        result
    }
}

impl Drop for SleepSettings<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
