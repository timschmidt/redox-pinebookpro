//! RK808 RTC, board power rails, 32 kHz clock and explicit power off.
//!
//! Boot can enable the clock, load switches and always-on LDOs from
//! the device tree. Program fixed voltages only on disabled LDOs.
//! Suspend programs sleep state separately from the running outputs.
//! RTC reads pulse GET_TIME. Setting the RTC and powering the board
//! off require an explicit request.
//!
//! References: RK808 Datasheet rev 1.6 and the Linux rtc-rk808,
//! rk8xx-core and rk808-regulator drivers.

use log::{info, warn};

use crate::i2c::{I2c, I2cError};
use crate::time::{civil_to_epoch, DateTime};

const REG_SECONDS: u8 = 0x00;
const REG_RTC_CTRL: u8 = 0x10;
const REG_RTC_STATUS: u8 = 0x11;
const REG_DEVCTRL: u8 = 0x4b;

const RTC_CTRL_STOP: u8 = 1 << 0;
const RTC_CTRL_AMPM_MODE: u8 = 1 << 3;
const RTC_CTRL_GET_TIME: u8 = 1 << 6;
const RTC_CTRL_READSEL: u8 = 1 << 7;

/// Linux uses DEV_OFF_RST (bit 3) rather than DEV_OFF (bit 0) to power off
/// the RK808 (rk8xx-core.c, rk808_power_off).
const DEVCTRL_DEV_OFF_RST: u8 = 1 << 3;

/// Years before this are treated as "RTC never set".
const MIN_PLAUSIBLE_YEAR: i64 = 2020;

pub struct Rk808 {
    addr: u8,
}

#[derive(Debug)]
pub enum RtcError {
    I2c(I2cError),
    Stopped,
    Invalid(String),
}

impl std::fmt::Display for RtcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RtcError::I2c(e) => write!(f, "I2C error: {e}"),
            RtcError::Stopped => write!(f, "RTC is stopped (RTC_CTRL.STOP_RTC set)"),
            RtcError::Invalid(s) => write!(f, "invalid time: {s}"),
        }
    }
}

impl From<I2cError> for RtcError {
    fn from(e: I2cError) -> Self {
        RtcError::I2c(e)
    }
}

fn bcd(v: u8, mask: u8, what: &str) -> Result<u8, RtcError> {
    let v = v & mask;
    let (hi, lo) = (v >> 4, v & 0xf);
    if hi > 9 || lo > 9 {
        return Err(RtcError::Invalid(format!(
            "{what} register {v:#04x} is not BCD"
        )));
    }
    Ok(hi * 10 + lo)
}

/// The RK808 calendar wrongly has a November 31st. Linux counts the
/// number of such days since 2016 (when the driver started compensating)
/// and adds them back (rtc-rk808.c, rockchip_to_gregorian).
fn nov2dec_transitions(year: i64, month: u32) -> i64 {
    year - 2016 + i64::from(month > 11)
}

fn to_bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// The RK808 calendar date for a Unix time: the inverse of the Nov 31
/// compensation in [`Rk808::read_time`] (rtc-rk808.c, gregorian_to_rockchip).
fn rockchip_date(epoch: i64) -> DateTime {
    let real = DateTime::from_epoch(epoch);
    let extra = nov2dec_transitions(real.year, real.month);
    let mut dt = DateTime::from_epoch(epoch - extra * 86400);
    // Going back over the RTC's Nov 31 needs one day less.
    if nov2dec_transitions(dt.year, dt.month) < extra {
        if dt.month == 11 {
            dt.day += 1; // may yield Nov 31
        } else {
            dt = DateTime::from_epoch(epoch - (extra - 1) * 86400);
        }
    }
    dt
}

fn ldo_mask(num: u8) -> u8 {
    if num == 3 { 0x0f } else { 0x1f }
}

// RK808 Datasheet rev 1.6 pp. 58-64. LDO3 has a four-bit field.
// Linux and the datasheet disagree on code 13, and 14 is not
// documented. Neither is required for vcc1v8_pmupll (code 10).
fn ldo_uv(num: u8, code: u8) -> Option<u32> {
    let step = u32::from(code) * 100_000;
    match (num, code) {
        (3, 0..=12) | (6 | 7, 0..=17) => Some(800_000 + step),
        (3, 15) => Some(2_500_000),
        (1 | 2 | 4 | 5 | 8, 0..=16) => Some(1_800_000 + step),
        _ => None,
    }
}

impl Rk808 {
    pub fn new(addr: u8) -> Self {
        Self { addr }
    }

    /// Read the raw time registers after latching the shadow copy.
    fn read_raw(&self, i2c: &I2c) -> Result<([u8; 7], u8, u8), RtcError> {
        let ctrl = i2c.read_reg(self.addr, REG_RTC_CTRL)?;
        let status = i2c.read_reg(self.addr, REG_RTC_STATUS)?;
        if ctrl & RTC_CTRL_STOP != 0 {
            warn!("RK808 RTC_CTRL {ctrl:#04x}: RTC is stopped, not latching");
            return Err(RtcError::Stopped);
        }
        let base = ctrl & !(RTC_CTRL_GET_TIME | RTC_CTRL_READSEL);
        // Latch the current time into the shadow registers (rising edge of
        // GET_TIME), then clear GET_TIME again. The second I2C write takes
        // far longer than the required 31.25 us (one 32 kHz cycle).
        i2c.write_reg(self.addr, REG_RTC_CTRL, base | RTC_CTRL_GET_TIME)?;
        i2c.write_reg(self.addr, REG_RTC_CTRL, base)?;
        let mut regs = [0u8; 7];
        i2c.read_regs(self.addr, REG_SECONDS, &mut regs)?;
        Ok((regs, ctrl, status))
    }

    /// Read the RTC and convert it to Unix time (UTC). Returns an error if
    /// the RTC is stopped or reports an invalid/implausible time.
    pub fn read_time(&self, i2c: &I2c) -> Result<(DateTime, i64), RtcError> {
        let (r, ctrl, status) = self.read_raw(i2c)?;
        log::debug!(
            "RK808 RTC raw {:02x?} RTC_CTRL {ctrl:#04x} RTC_STATUS {status:#04x}",
            r
        );
        if ctrl & RTC_CTRL_AMPM_MODE != 0 {
            warn!("RK808 RTC_CTRL {ctrl:#04x} has AMPM_MODE set; hours are interpreted as 24h like Linux does");
        }
        let sec = bcd(r[0], 0x7f, "seconds")?;
        let min = bcd(r[1], 0x7f, "minutes")?;
        let hour = bcd(r[2], 0x3f, "hours")?;
        let day = bcd(r[3], 0x3f, "days")?;
        let month = bcd(r[4], 0x1f, "months")?;
        let year = 2000 + i64::from(bcd(r[5], 0xff, "years")?);
        if sec > 59
            || min > 59
            || hour > 23
            || !(1..=31).contains(&day)
            || !(1..=12).contains(&month)
        {
            return Err(RtcError::Invalid(format!(
                "{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}"
            )));
        }
        if year < MIN_PLAUSIBLE_YEAR {
            return Err(RtcError::Invalid(format!(
                "{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02} (RTC not set?)"
            )));
        }
        // Day numbers are counted linearly, so "Nov 31" lands on Dec 1 and
        // the accumulated missing days are added back afterwards.
        let naive = civil_to_epoch(year, u32::from(month), u32::from(day))
            + i64::from(hour) * 3600
            + i64::from(min) * 60
            + i64::from(sec);
        let epoch = naive + nov2dec_transitions(year, u32::from(month)) * 86400;
        Ok((DateTime::from_epoch(epoch), epoch))
    }

    /// Set the RTC to a Unix time (UTC), 2020..=2099.
    pub fn set_time(&self, i2c: &I2c, epoch: i64) -> Result<(), RtcError> {
        let dt = rockchip_date(epoch);
        if !(MIN_PLAUSIBLE_YEAR..=2099).contains(&dt.year) {
            return Err(RtcError::Invalid(format!("{dt}: year out of range")));
        }
        // 1970-01-01 was a Thursday; the RK808 counts weekdays 0 = Sunday.
        let wday = (epoch.div_euclid(86400) + 4).rem_euclid(7) as u32;
        let regs = [
            REG_SECONDS,
            to_bcd(dt.sec),
            to_bcd(dt.min),
            to_bcd(dt.hour),
            to_bcd(dt.day),
            to_bcd(dt.month),
            to_bcd((dt.year - 2000) as u32),
            to_bcd(wday),
        ];
        let ctrl = i2c.read_reg(self.addr, REG_RTC_CTRL)?;
        let base = ctrl & !(RTC_CTRL_GET_TIME | RTC_CTRL_READSEL | RTC_CTRL_STOP);
        info!("RK808: setting RTC to {dt} (RTC calendar) for epoch {epoch}");
        // Stop the clock while the registers are written, as Linux does.
        i2c.write_reg(self.addr, REG_RTC_CTRL, base | RTC_CTRL_STOP)?;
        let res = i2c.write(self.addr, &regs);
        i2c.write_reg(self.addr, REG_RTC_CTRL, base)?;
        res?;
        Ok(())
    }

    /// Log the RTC control/status registers (read-only).
    pub fn log_state(&self, i2c: &I2c) {
        match (
            i2c.read_reg(self.addr, REG_RTC_CTRL),
            i2c.read_reg(self.addr, REG_RTC_STATUS),
        ) {
            (Ok(ctrl), Ok(status)) => {
                info!(
                    "RK808 at {:#04x}: RTC_CTRL {ctrl:#04x} RTC_STATUS {status:#04x}",
                    self.addr
                )
            }
            (Err(e), _) | (_, Err(e)) => warn!("RK808 at {:#04x}: not responding: {e}", self.addr),
        }
    }

    /// Switch on the always-on load switches (SWITCH_REG1/2: DCDC_EN bits
    /// 5 and 6).
    pub fn enable_always_on_switches(&self, i2c: &I2c, switches: &[crate::dt::AlwaysOnLdo]) {
        const REG_DCDC_EN: u8 = 0x23;
        let en = match i2c.read_reg(self.addr, REG_DCDC_EN) {
            Ok(v) => v,
            Err(e) => {
                warn!("RK808: cannot read DCDC_EN: {e}");
                return;
            }
        };
        let mut new_en = en;
        for sw in switches {
            let bit = 1u8 << (4 + sw.num);
            if en & bit == 0 {
                info!("RK808: enabling always-on SWITCH{} ({})", sw.num, sw.name);
                new_en |= bit;
            }
        }
        if new_en != en {
            if let Err(e) = i2c.write_reg(self.addr, REG_DCDC_EN, new_en) {
                warn!("RK808: cannot write DCDC_EN: {e}");
                return;
            }
        }
        info!(
            "RK808: DCDC_EN {en:#04x} -> {:#04x}",
            i2c.read_reg(self.addr, REG_DCDC_EN).unwrap_or(0xff)
        );
    }

    /// Switch on the 32.768 kHz CLKOUT2 (CLK32OUT_REG 0x20 bit 0) when the
    /// device tree has consumers for it, as Linux's clk-rk808 does when they
    /// prepare the clock.
    pub fn enable_clkout2(&self, i2c: &I2c, consumers: &[String]) {
        const REG_CLK32OUT: u8 = 0x20;
        const CLK32KOUT2_EN: u8 = 1 << 0;
        if consumers.is_empty() {
            return;
        }
        let val = match i2c.read_reg(self.addr, REG_CLK32OUT) {
            Ok(v) => v,
            Err(e) => {
                warn!("RK808: cannot read CLK32OUT: {e}");
                return;
            }
        };
        if val & CLK32KOUT2_EN != 0 {
            info!("RK808: CLKOUT2 is on (CLK32OUT {val:#04x}), used by {consumers:?}");
            return;
        }
        if let Err(e) = i2c.write_reg(self.addr, REG_CLK32OUT, val | CLK32KOUT2_EN) {
            warn!("RK808: cannot write CLK32OUT: {e}");
            return;
        }
        info!(
            "RK808: enabled CLKOUT2 for {consumers:?}: CLK32OUT {val:#04x} -> {:#04x}",
            i2c.read_reg(self.addr, REG_CLK32OUT).unwrap_or(0xff)
        );
    }

    /// U-Boot leaves some always-on regulators off (including the
    /// ES8316 analog supply). Verify a fixed selector before enabling.
    pub fn enable_always_on_ldos(&self, i2c: &I2c, ldos: &[crate::dt::AlwaysOnLdo]) {
        const REG_LDO_EN: u8 = 0x24;
        let en = match i2c.read_reg(self.addr, REG_LDO_EN) {
            Ok(v) => v,
            Err(e) => {
                warn!("RK808: cannot read LDO_EN: {e}");
                return;
            }
        };
        let mut new_en = en;
        for ldo in ldos {
            let bit = 1u8 << (ldo.num - 1);
            let vsel_reg = 0x3b + 2 * (ldo.num - 1);
            let mask = ldo_mask(ldo.num);
            let cur = match i2c.read_reg(self.addr, vsel_reg) {
                Ok(cur) => cur,
                Err(e) => {
                    warn!("RK808 LDO{}: cannot read voltage: {e}", ldo.num);
                    continue;
                }
            };
            let code = cur & mask;
            if en & bit != 0 {
                match ldo_uv(ldo.num, code) {
                    Some(uv) => info!("RK808 LDO{} ({}): on, {uv} uV", ldo.num, ldo.name),
                    None => warn!("RK808 LDO{}: on with unknown selector {code}", ldo.num),
                }
                continue;
            }
            if let Some(uv) = ldo.microvolts {
                let Some(sel) = (0..=mask).find(|&s| ldo_uv(ldo.num, s) == Some(uv)) else {
                    warn!("RK808 LDO{} ({}): cannot set {uv} uV, leaving it off", ldo.num, ldo.name);
                    continue;
                };
                if sel != code {
                    let val = (cur & !mask) | sel;
                    if let Err(e) = i2c.write_reg(self.addr, vsel_reg, val) {
                        warn!("RK808 LDO{}: cannot set voltage: {e}", ldo.num);
                        continue;
                    }
                    if !matches!(i2c.read_reg(self.addr, vsel_reg), Ok(v) if v & mask == sel) {
                        warn!("RK808 LDO{}: selector did not verify, leaving it off", ldo.num);
                        continue;
                    }
                }
            } else if ldo_uv(ldo.num, code).is_none() {
                warn!("RK808 LDO{}: unknown selector {code}, leaving it off", ldo.num);
                continue;
            }
            new_en |= bit;
            info!(
                "RK808: enabling always-on LDO{} ({}{})",
                ldo.num,
                ldo.name,
                ldo.microvolts.map_or(String::new(), |uv| format!(", {uv} uV"))
            );
        }
        if new_en != en {
            if let Err(e) = i2c.write_reg(self.addr, REG_LDO_EN, new_en) {
                warn!("RK808: cannot write LDO_EN: {e}");
                return;
            }
        }
        info!(
            "RK808: LDO_EN {en:#04x} -> {:#04x}",
            i2c.read_reg(self.addr, REG_LDO_EN).unwrap_or(0xff)
        );
    }

    /// Registers 0x20..=0x4b (clock, enables, sleep-off, voltages), for
    /// `/scheme/power/pmic`.
    pub fn dump(&self, i2c: &I2c) -> Result<String, I2cError> {
        let mut regs = [0u8; 0x2c];
        i2c.read_regs(self.addr, 0x20, &mut regs)?;
        let mut out = String::new();
        for (row, chunk) in regs.chunks(16).enumerate() {
            out += &format!("{:#04x}:", 0x20 + row * 16);
            for v in chunk {
                out += &format!(" {v:02x}");
            }
            out.push('\n');
        }
        Ok(out)
    }

    /// Prepare for system suspend. TF-A asserts the RK808 sleep pin, which
    /// switches every output to its sleep setting: off if its bit in
    /// SLEEP_SET_OFF_REG1/2 is set, else at its *_SLP_VSEL voltage. Linux
    /// programs these from the device tree's regulator-state-mem; here
    /// every output simply keeps its running state, so the PMU's own
    /// supplies (vcc_3v0, vcc1v8_pmupll) and DDR stay up.
    pub fn prepare_suspend(&self, i2c: &I2c) -> Result<(), I2cError> {
        const SLEEP_SET_OFF: [u8; 2] = [0x25, 0x26];
        // (ON_VSEL, SLP_VSEL): BUCK1, BUCK2, BUCK4, LDO1..LDO8.
        const VSEL: [(u8, u8); 11] = [
            (0x2f, 0x30),
            (0x33, 0x34),
            (0x38, 0x39),
            (0x3b, 0x3c),
            (0x3d, 0x3e),
            (0x3f, 0x40),
            (0x41, 0x42),
            (0x43, 0x44),
            (0x45, 0x46),
            (0x47, 0x48),
            (0x49, 0x4a),
        ];
        let mut changed = Vec::new();
        for (on, slp) in VSEL {
            let v = i2c.read_reg(self.addr, on)?;
            let old = i2c.read_reg(self.addr, slp)?;
            if old != v {
                i2c.write_reg(self.addr, slp, v)?;
                changed.push(format!("{slp:#04x} {old:#04x}->{v:#04x}"));
            }
        }
        for reg in SLEEP_SET_OFF {
            let old = i2c.read_reg(self.addr, reg)?;
            if old != 0 {
                i2c.write_reg(self.addr, reg, 0)?;
                changed.push(format!("{reg:#04x} {old:#04x}->0"));
            }
        }
        info!("RK808 sleep state = run state ({})", if changed.is_empty() { "unchanged".to_string() } else { changed.join(", ") });
        Ok(())
    }

    /// Test aid: the Pinebook Pro device tree's regulator-state-mem (what
    /// Linux programs, and what the RK808 held from Manjaro): vdd_center,
    /// vdd_cpu_l, vcc3v3_s3, vcc3v3_s0 and LDO5/LDO7 off in sleep, LDO1/2
    /// at 1.8 V. With these the armed power key fires as soon as the board
    /// sleeps, which makes a suspend/resume cycle without a key press.
    pub fn prepare_suspend_rails_off(&self, i2c: &I2c) -> Result<(), I2cError> {
        for (reg, val) in [(0x3c, 0x13), (0x3e, 0x13), (0x25, 0x63), (0x26, 0x50)] {
            i2c.write_reg(self.addr, reg, val)?;
        }
        info!("RK808 sleep state = device tree state-mem (rails off)");
        Ok(())
    }

    /// Turn the board off. Only called on an explicit request.
    pub fn power_off(&self, i2c: &I2c) -> Result<(), I2cError> {
        let devctrl = i2c.read_reg(self.addr, REG_DEVCTRL)?;
        warn!(
            "RK808: powering off: DEVCTRL {devctrl:#04x} -> {:#04x}",
            devctrl | DEVCTRL_DEV_OFF_RST
        );
        i2c.write_reg(self.addr, REG_DEVCTRL, devctrl | DEVCTRL_DEV_OFF_RST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nov31_quirk() {
        // 2016: no compensation yet.
        assert_eq!(nov2dec_transitions(2016, 1), 0);
        // Dec 2016 is after the first bogus Nov 31.
        assert_eq!(nov2dec_transitions(2016, 12), 1);
        assert_eq!(nov2dec_transitions(2026, 6), 10);
    }

    /// Converting to the RTC calendar and back (as read_time does) is the
    /// identity, including around the bogus Nov 31.
    #[test]
    fn rockchip_roundtrip() {
        let start = civil_to_epoch(2020, 1, 1);
        for day in 0..(366 * 8) {
            let epoch = start + day * 86400 + 12 * 3600 + 34 * 60 + 56;
            let dt = rockchip_date(epoch);
            let naive = civil_to_epoch(dt.year, dt.month, dt.day)
                + i64::from(dt.hour) * 3600
                + i64::from(dt.min) * 60
                + i64::from(dt.sec);
            assert_eq!(naive + nov2dec_transitions(dt.year, dt.month) * 86400, epoch, "{dt}");
        }
    }
}
