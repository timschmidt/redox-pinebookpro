//! One-shot, fixed 5 V source. The switch is independent of I2C.
//! Drop it before attempting controller cleanup on every fault.
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::{
    State, TypeC, CONTROL0, CONTROL2, MDAC_RA, MDAC_RD, MEASURE, POWER, RESET, STATUS0,
    STATUS0_ACTIVITY, STATUS0_COMP, STATUS0_VBUSOK, SW0_MEAS_CC1, SW0_MEAS_CC2, SW0_PU_EN1,
    SW0_PU_EN2, SWITCHES0,
};

const CC_DEBOUNCE: Duration = Duration::from_millis(120);
const RISE_TIME: Duration = Duration::from_millis(10);
const MEAS_VBUS: u8 = 1 << 6;

fn switches(cc2: bool) -> u8 {
    if cc2 {
        SW0_PU_EN2 | SW0_MEAS_CC2
    } else {
        SW0_PU_EN1 | SW0_MEAS_CC1
    }
}

impl TypeC {
    pub(super) fn block_source(&mut self, reason: &'static str) {
        self.vbus(false);
        self.state = State::Blocked(reason);
        if self.end_pd().is_err() {
            let _ = self.w(RESET, 1);
        }
        let _ = self.w(CONTROL2, 0);
        let _ = self.w(SWITCHES0, 0);
    }

    /// While switching out of a fault do not let normal DRP operation
    /// automatically reapply power to the same device.
    pub(super) fn source_empty(&self) -> Result<bool, String> {
        if self.vbus_on() || self.r(STATUS0)? & STATUS0_VBUSOK != 0 {
            return Ok(false);
        }
        self.w(RESET, 1)?;
        self.w(POWER, 7)?;
        self.w(CONTROL0, 0x24)?;
        let result = (|| {
            for cc2 in [false, true] {
                self.w(SWITCHES0, switches(cc2))?;
                if !self.above(MDAC_RD)? {
                    return Ok(false);
                }
            }
            self.w(SWITCHES0, 0)?;
            Ok(!self.above(MEAS_VBUS)? && self.r(STATUS0)? & STATUS0_VBUSOK == 0)
        })();
        self.w(SWITCHES0, 0)?;
        self.w(MEASURE, MDAC_RD)?;
        result
    }

    fn selected_rd(&self, cc2: bool) -> Result<bool, String> {
        let sw = switches(cc2);
        self.w(SWITCHES0, sw)?;
        Ok(self.r(SWITCHES0)? == sw && self.above(MDAC_RA)? && !self.above(MDAC_RD)?)
    }

    /// Table 20 of the FUSB302B data sheet. The VBUS comparator uses
    /// 420 mV steps and must not share the measurement block with CC.
    /// Keep Rp on the active pin while the mux is switched away.
    fn check_vbus(&self, cc2: bool, powered: bool) -> Result<bool, String> {
        let sw = switches(cc2);
        self.w(SWITCHES0, sw & !(SW0_MEAS_CC1 | SW0_MEAS_CC2))?;
        let valid = if powered {
            // Coarse sanity check at 4.62 V and 5.46 V. This is not a
            // calibrated voltage reading or overcurrent protection.
            self.above(MEAS_VBUS | 10)? && !self.above(MEAS_VBUS | 12)?
        } else {
            // VBUSOK alone could still mean several volts on the line.
            !self.above(MEAS_VBUS)?
        };
        self.w(MEASURE, MDAC_RD)?;
        self.w(SWITCHES0, sw)?;
        sleep(Duration::from_micros(500));
        let status = self.r(STATUS0)?;
        Ok(valid
            && (status & STATUS0_VBUSOK != 0) == powered
            && status & (STATUS0_COMP | STATUS0_ACTIVITY) == 0
            && self.r(SWITCHES0)? == sw)
    }

    fn single_sink(&self, cc2: bool) -> Result<bool, String> {
        // An Ra on the opposite pin would require VCONN. A second Rd
        // could be a debug accessory. Do not power either configuration.
        self.w(SWITCHES0, switches(!cc2))?;
        Ok(self.above(MDAC_RD)? && self.selected_rd(cc2)? && self.check_vbus(cc2, false)?)
    }

    pub(super) fn begin_source(&mut self, cc2: bool, now: Instant) -> Result<(), String> {
        self.w(CONTROL2, 0)?;
        if self.vbus_on() || !self.single_sink(cc2)? {
            self.block_source("unsafe_attach");
        } else {
            self.state = State::Checking {
                cc2,
                since: now,
                last: now,
            };
        }
        Ok(())
    }

    pub(super) fn debounce_source(
        &mut self,
        cc2: bool,
        since: Instant,
        last: Instant,
        now: Instant,
    ) -> Result<(), String> {
        let elapsed = now.saturating_duration_since(since);
        if now.saturating_duration_since(last) > Duration::from_millis(20)
            || elapsed > Duration::from_millis(200)
            || self.r(SWITCHES0)? != switches(cc2)
            || self.r(POWER)? != 7
            || self.r(STATUS0)? & (STATUS0_VBUSOK | STATUS0_ACTIVITY | STATUS0_COMP) != 0
            || !self.selected_rd(cc2)?
        {
            self.block_source("unstable_cc");
        } else if elapsed >= CC_DEBOUNCE {
            if !self.single_sink(cc2)? {
                self.block_source("unsafe_attach");
            } else {
                self.vbus(true);
                self.state = State::Rising { cc2, since: now };
            }
        } else {
            self.state = State::Checking {
                cc2,
                since,
                last: now,
            };
        }
        Ok(())
    }

    pub(super) fn check_supply(
        &mut self,
        cc2: bool,
        since: Instant,
        now: Instant,
    ) -> Result<(), String> {
        let elapsed = now.saturating_duration_since(since);
        if !self.vbus_on() || self.r(SWITCHES0)? != switches(cc2) || !self.selected_rd(cc2)? {
            self.block_source("detached");
        } else if elapsed >= RISE_TIME {
            if elapsed > Duration::from_millis(100) || !self.check_vbus(cc2, true)? {
                self.block_source("invalid_supply");
            } else {
                self.start_pd(cc2, now)?;
                self.state = State::Source { cc2 };
            }
        }
        Ok(())
    }

    pub(super) fn service_source(&mut self, cc2: bool, now: Instant) -> Result<(), String> {
        let status = self.r(STATUS0)?;
        if !self.vbus_on() || status & STATUS0_VBUSOK == 0 {
            self.block_source("supply_lost");
        } else if status & STATUS0_COMP != 0 || self.r(SWITCHES0)? != switches(cc2) {
            self.block_source("detached");
        } else {
            self.poll_pd(cc2, now)?;
            if let Some(link) = &self.link {
                if link.session.failed() {
                    self.block_source(link.session.state());
                }
            }
        }
        Ok(())
    }
}
