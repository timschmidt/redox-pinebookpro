//! DC-in ("gpio-charger") detection via the RK3399 GPIO data register.
//! Strictly read-only.

use log::{info, warn};

use crate::dt::GpioLine;
use crate::mmio::Mmio;

const GPIO_SWPORTA_DDR: usize = 0x04;
const GPIO_EXT_PORTA: usize = 0x50;

pub struct DcCharger {
    line: GpioLine,
    regs: Mmio,
}

impl DcCharger {
    pub fn new(line: GpioLine) -> Result<Self, String> {
        let regs = Mmio::map(line.base, 0x100, false)?;
        let ddr = regs.r32(GPIO_SWPORTA_DDR);
        if ddr & (1 << line.pin) != 0 {
            warn!(
                "DC-in GPIO{}[{}] is configured as an output (DDR {ddr:#010x}); reading anyway",
                line.bank, line.pin
            );
        }
        let this = Self { line, regs };
        info!(
            "DC-in detect: GPIO{} pin {} (active {}), EXT_PORTA {:#010x} => online={}",
            line.bank,
            line.pin,
            if line.active_low { "low" } else { "high" },
            this.regs.r32(GPIO_EXT_PORTA),
            u8::from(this.online())
        );
        Ok(this)
    }

    pub fn online(&self) -> bool {
        let level = self.regs.r32(GPIO_EXT_PORTA) & (1 << self.line.pin) != 0;
        level != self.line.active_low
    }
}
