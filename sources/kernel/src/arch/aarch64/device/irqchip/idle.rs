//! Temporarily admit only the architected timer while the BSP waits in
//! WFI. Interrupts stay masked in DAIF. Do not acknowledge or deactivate
//! any pending peripheral IRQs on behalf of their drivers.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use syscall::{Error, Result, EINVAL, EIO, EOPNOTSUPP};

const ENABLE: usize = 0x100;
const DISABLE: usize = 0x180;
const PENDING: usize = 0x200;
const ACTIVE: usize = 0x300;
const PRIORITY: usize = 0x400;

// Both drivers initialize all priorities to 0xa0.
const TIMER_PRIORITY: u8 = 0x40;
const IDLE_MASK: u32 = 0x80;

/// A validated view of the current CPU's GIC. The BSP owns it for the
/// duration of the wait, with interrupts masked and all other CPUs off.
pub(super) struct Local {
    pub(super) dist: usize,
    pub(super) lines: u32,
    pub(super) private: usize,
    pub(super) interface: Interface,
}

pub(super) enum Interface {
    V2 { cpu: usize },
    V3 { redistributor: usize },
}

fn read(base: usize, offset: usize) -> u32 {
    unsafe { read_volatile((base + offset) as *const u32) }
}

fn sync() {
    unsafe { asm!("dsb sy", "isb", options(nostack, preserves_flags)) };
}

impl Local {
    fn mask(&self) -> u32 {
        match self.interface {
            Interface::V2 { cpu } => read(cpu, 4),
            Interface::V3 { .. } => {
                let value: u64;
                unsafe {
                    asm!("mrs {}, icc_pmr_el1", out(reg) value, options(nostack, preserves_flags));
                }
                value as u32
            }
        }
    }

    fn set_mask(&self, value: u32) {
        unsafe {
            match self.interface {
                Interface::V2 { cpu } => write_volatile((cpu + 4) as *mut u32, value),
                Interface::V3 { .. } => {
                    asm!("msr icc_pmr_el1, {}", in(reg) u64::from(value), options(nostack, preserves_flags));
                }
            }
        }
        sync();
    }

    fn priority(&self, ppi: u32) -> u8 {
        unsafe { read_volatile((self.private + PRIORITY + ppi as usize) as *const u8) }
    }

    fn set_priority(&self, ppi: u32, priority: u8) -> bool {
        // Disable just this PPI while changing priority. The priority of
        // an enabled, already pending interrupt can remain unchanged.
        let bit = 1 << ppi;
        unsafe { write_volatile((self.private + DISABLE) as *mut u32, bit) };
        sync();
        let ready = match self.interface {
            Interface::V2 { .. } => true,
            Interface::V3 { redistributor } => {
                // GICR_CTLR.RWP covers the preceding ICENABLER write.
                (0..100_000).any(|_| read(redistributor, 0) & (1 << 3) == 0)
            }
        };
        let disabled = ready && read(self.private, ENABLE) & bit == 0;
        if disabled {
            unsafe { write_volatile((self.private + PRIORITY + ppi as usize) as *mut u8, priority) };
            sync();
        }
        unsafe { write_volatile((self.private + ENABLE) as *mut u32, bit) };
        sync();
        disabled && self.priority(ppi) == priority && read(self.private, ENABLE) & bit != 0
    }

    fn signalled(&self, spi: u32) -> bool {
        let offset = (spi / 32) as usize * 4;
        let state = read(self.dist, PENDING + offset) | read(self.dist, ACTIVE + offset);
        state & (1 << (spi % 32)) != 0
    }
}

/// Run a bounded wait with the current timer as the only high-priority
/// interrupt. The callback may observe a selected shared interrupt.
pub(crate) fn with_timer<T>(
    ppi: u32,
    wake: Option<u32>,
    wait: impl FnOnce(&dyn Fn() -> bool) -> T,
) -> Result<T> {
    let local = if super::gicv3::active() {
        super::gicv3::idle_registers()?
    } else if super::gic::active() {
        super::gic::idle_registers()
    } else {
        return Err(Error::new(EOPNOTSUPP));
    };
    if !(16..32).contains(&ppi) || wake.is_some_and(|irq| !(32..local.lines.min(1020)).contains(&irq)) {
        return Err(Error::new(EINVAL));
    }
    let priority = local.priority(ppi);
    let mask = local.mask();
    if read(local.private, ENABLE) & (1 << ppi) == 0 || u32::from(priority) >= mask {
        return Err(Error::new(EIO));
    }
    let mut result = Err(Error::new(EIO));
    if local.set_priority(ppi, TIMER_PRIORITY) {
        local.set_mask(IDLE_MASK);
        if local.mask() == IDLE_MASK {
            result = Ok(wait(&|| wake.is_some_and(|spi| local.signalled(spi))));
        }
        local.set_mask(mask);
    }
    if !local.set_priority(ppi, priority) || local.mask() != mask {
        return Err(Error::new(EIO));
    }
    result
}
