//! Pinebook Pro panel backlight: PWM0 (rockchip,rk3399-pwm at 0xff420000),
//! which the firmware leaves enabled at 100 % duty (`pwm-backlight`,
//! 125 us period). Brightness is the duty cycle.

use log::info;

use crate::mmio::Mmio;

pub const PBP_PWM0_BASE: usize = 0xff42_0000;

const PERIOD: usize = 0x04;
const DUTY: usize = 0x08;
const CTRL: usize = 0x0c;
const CTRL_ENABLE: u32 = 1 << 0;

pub struct Backlight {
    regs: Mmio,
}

impl Backlight {
    /// Use PWM0 only if the firmware set it up (enabled, nonzero period).
    pub fn new(base: usize) -> Result<Self, String> {
        let regs = Mmio::map(base, 0x10, true)?;
        let (period, duty, ctrl) = (regs.r32(PERIOD), regs.r32(DUTY), regs.r32(CTRL));
        info!("backlight: PWM at {base:#x}: period {period} duty {duty} ctrl {ctrl:#x}");
        if ctrl & CTRL_ENABLE == 0 || period == 0 {
            return Err("PWM not enabled by the firmware".to_string());
        }
        Ok(Self { regs })
    }

    /// Brightness in percent.
    pub fn get(&self) -> u32 {
        let period = u64::from(self.regs.r32(PERIOD)).max(1);
        let duty = u64::from(self.regs.r32(DUTY)).min(period);
        ((duty * 100 + period / 2) / period) as u32
    }

    pub fn set(&self, percent: u32) {
        let period = u64::from(self.regs.r32(PERIOD));
        let duty = period * u64::from(percent.min(100)) / 100;
        self.regs.w32(DUTY, duty as u32);
    }
}
