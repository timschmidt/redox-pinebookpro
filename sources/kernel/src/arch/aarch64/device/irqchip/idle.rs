//! Admit the architected timer and an optional local wake SPI during WFI.
//! Keep interrupts masked in DAIF. Drivers retain responsibility for
//! acknowledging and completing every peripheral interrupt.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use syscall::{Error, Result, EINVAL, EIO, EOPNOTSUPP};

const ENABLE: usize = 0x100;
const DISABLE: usize = 0x180;
const PENDING: usize = 0x200;
const ACTIVE: usize = 0x300;
const PRIORITY: usize = 0x400;

// Both drivers initialize all priorities to 0xa0.
const WAKE_PRIORITY: u8 = 0x40;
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

    fn bank(&self, irq: u32) -> usize {
        if irq < 32 { self.private } else { self.dist }
    }

    fn enabled(&self, irq: u32) -> bool {
        let offset = ENABLE + (irq / 32) as usize * 4;
        read(self.bank(irq), offset) & (1 << (irq % 32)) != 0
    }

    fn priority(&self, irq: u32) -> u8 {
        unsafe { read_volatile((self.bank(irq) + PRIORITY + irq as usize) as *const u8) }
    }

    fn set_priority(&self, irq: u32, priority: u8) -> bool {
        // Only used for enabled interrupts. Changing the priority of
        // an enabled, already pending interrupt can leave it unchanged.
        let base = self.bank(irq);
        let offset = (irq / 32) as usize * 4;
        let bit = 1 << (irq % 32);
        unsafe { write_volatile((base + DISABLE + offset) as *mut u32, bit) };
        sync();
        let ready = match self.interface {
            Interface::V2 { .. } => true,
            Interface::V3 { redistributor } => {
                // GICR_CTLR and GICD_CTLR use different RWP bits.
                let (ctlr, rwp) = if irq < 32 { (redistributor, 3) } else { (self.dist, 31) };
                (0..100_000).any(|_| read(ctlr, 0) & (1 << rwp) == 0)
            }
        };
        let disabled = ready && !self.enabled(irq);
        if disabled {
            unsafe { write_volatile((base + PRIORITY + irq as usize) as *mut u8, priority) };
            sync();
        }
        unsafe { write_volatile((base + ENABLE + offset) as *mut u32, bit) };
        sync();
        disabled && self.priority(irq) == priority && self.enabled(irq)
    }

    /// Leave disabled, edge-triggered, active and remotely routed lines
    /// untouched. Those can still be observed by polling pending state.
    fn local_wake(&self, spi: u32) -> bool {
        let config = read(self.dist, 0xc00 + (spi / 16) as usize * 4);
        if !self.enabled(spi) || self.signalled(spi) || config & (2 << ((spi % 16) * 2)) != 0 {
            return false;
        }
        match self.interface {
            Interface::V2 { .. } => {
                let address = self.dist + 0x800 + spi as usize;
                let targets = unsafe { read_volatile(address as *const u8) };
                super::gic::current_cpu_target_mask() == Some(targets)
            }
            Interface::V3 { .. } => {
                let address = self.dist + 0x6000 + spi as usize * 8;
                let route = unsafe { read_volatile(address as *const u64) };
                // Include IRM. One-of-N routing cannot guarantee this CPU.
                let mask = super::gicv3_regs::MPIDR_AFFINITY_MASK | (1 << 31);
                super::gicv3::target_for(crate::percpu::PercpuBlock::current()) == Some(route & mask)
            }
        }
    }

    fn signalled(&self, spi: u32) -> bool {
        let offset = (spi / 32) as usize * 4;
        let state = read(self.dist, PENDING + offset) | read(self.dist, ACTIVE + offset);
        state & (1 << (spi % 32)) != 0
    }
}

/// Prioritize the current timer and, where possible, a selected SPI.
/// The callback receives the pending test and whether polling is needed.
pub(crate) fn with_timer<T>(
    ppi: u32,
    wake: Option<u32>,
    wait: impl FnOnce(&dyn Fn() -> bool, bool) -> T,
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
    if !local.enabled(ppi) || u32::from(priority) >= mask {
        return Err(Error::new(EIO));
    }
    let mut result = Err(Error::new(EIO));
    let mut restored = true;
    if local.set_priority(ppi, WAKE_PRIORITY) {
        let direct = wake.filter(|&spi| local.local_wake(spi))
            .map(|spi| (spi, local.priority(spi)));
        if direct.is_none_or(|(spi, _)| local.set_priority(spi, WAKE_PRIORITY)) {
            local.set_mask(IDLE_MASK);
            if local.mask() == IDLE_MASK {
                result = Ok(wait(
                    &|| wake.is_some_and(|spi| local.signalled(spi)),
                    wake.is_some() && direct.is_none(),
                ));
            }
            local.set_mask(mask);
        }
        if let Some((spi, priority)) = direct {
            restored = local.set_priority(spi, priority);
        }
    }
    if !local.set_priority(ppi, priority) || !restored || local.mask() != mask {
        return Err(Error::new(EIO));
    }
    result
}
