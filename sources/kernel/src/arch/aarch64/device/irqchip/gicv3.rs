use alloc::vec::Vec;
use core::{
    ptr::{read_volatile, write_volatile},
    sync::atomic::Ordering,
};
use spin::Once;

use super::{
    gicv3_cpu,
    gicv3_regs::{RegisterIo, Registers, MPIDR_AFFINITY_MASK},
    gicv3_sgi, InterruptController,
};
use crate::{
    arch::device::cpu::registers::control_regs,
    dtb::{
        irqchip::{InterruptHandler, IrqCell, IrqDesc},
        translate_mmio_address, Fdt,
    },
    sync::CleanLockToken,
};
use syscall::{
    error::{Error, EINVAL, ENODEV},
    Result,
};

#[derive(Debug)]
struct Mmio;

impl RegisterIo for Mmio {
    fn read32(&self, address: usize) -> u32 {
        unsafe { read_volatile(address as *const u32) }
    }
    fn read64(&self, address: usize) -> u64 {
        unsafe { read_volatile(address as *const u64) }
    }
    fn write32(&self, address: usize, value: u32) {
        unsafe { write_volatile(address as *mut u32, value) }
    }
    fn write64(&self, address: usize, value: u64) {
        unsafe { write_volatile(address as *mut u64, value) }
    }
    fn barrier(&self) {
        unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) }
    }
}

struct Shared {
    distributor: (usize, usize),
    redistributors: Vec<(usize, usize)>,
    stride: Option<usize>,
    irq_base: usize,
    irq_count: u32,
    rss: bool,
}

// Immutable controller geometry. Interrupt acknowledge/EOI and per-CPU
// initialization must not borrow the BSP's mutable IRQ_CHIP trait object.
static SHARED: Once<Shared> = Once::new();

/// Route a shared peripheral interrupt (hardware INTID >= 32) to one CPU.
pub(crate) fn route_spi(hwirq: u32, mpidr: u64) -> Result<()> {
    let shared = SHARED.get().ok_or(Error::new(ENODEV))?;
    if hwirq < 32 || hwirq >= shared.irq_count {
        return Err(Error::new(EINVAL));
    }
    let address = shared.distributor.0 + 0x6000 + hwirq as usize * 8;
    unsafe { write_volatile(address as *mut u64, mpidr & 0xff_00ff_ffff) };
    Ok(())
}

pub(crate) fn active() -> bool {
    SHARED.get().is_some()
}

fn discover_cpu(mpidr: u64) -> Result<Registers<Mmio>> {
    let shared = SHARED.get().ok_or(Error::new(ENODEV))?;
    Registers::discover(
        Mmio,
        shared.distributor,
        &shared.redistributors,
        shared.stride,
        mpidr,
    )
    .map_err(|_| Error::new(EINVAL))
}

pub(crate) fn check_cpu(mpidr: u64) -> Result<()> {
    discover_cpu(mpidr)?;
    let shared = SHARED.get().ok_or(Error::new(ENODEV))?;
    gicv3_sgi::encode(
        0,
        Some(mpidr),
        shared.rss && gicv3_cpu::supports_range_selector(),
    )
    .map(|_| ())
    .map_err(|_| Error::new(EINVAL))
}

fn publish_local(registers: &Registers<Mmio>, mpidr: u64) {
    let misc = &crate::percpu::PercpuBlock::current().misc_arch_info;
    misc.gic_affinity
        .store(mpidr & MPIDR_AFFINITY_MASK, Ordering::Release);
    misc.gic_redistributor
        .store(registers.redistributor, Ordering::Release);
}

pub(crate) fn target_for(cpu: &crate::percpu::PercpuBlock) -> Option<u64> {
    (cpu.misc_arch_info.gic_redistributor.load(Ordering::Acquire) != 0)
        .then(|| cpu.misc_arch_info.gic_affinity.load(Ordering::Acquire))
}

fn local_registers() -> Result<Registers<Mmio>> {
    let shared = SHARED.get().ok_or(Error::new(ENODEV))?;
    let base = crate::percpu::PercpuBlock::current()
        .misc_arch_info
        .gic_redistributor
        .load(Ordering::Acquire);
    if base == 0 {
        return Err(Error::new(ENODEV));
    }
    // publish_local validated this address against GICR_TYPER on this PE.
    Ok(unsafe { Registers::from_local(Mmio, shared.distributor.0, base, shared.irq_count) })
}

pub(crate) fn init_current_cpu() -> Result<()> {
    unsafe {
        gicv3_cpu::enable_system_registers().map_err(|_| Error::new(EINVAL))?;
    }
    let mpidr = unsafe { control_regs::mpidr() };
    let registers = discover_cpu(mpidr)?;
    registers
        .init_redistributor()
        .map_err(|_| Error::new(EINVAL))?;
    unsafe {
        gicv3_cpu::init();
    }
    // Wakeup, TLB and Park IPIs.
    for sgi in 0..3 {
        registers
            .set_enabled(sgi, true)
            .map_err(|_| Error::new(EINVAL))?;
    }
    publish_local(&registers, mpidr);
    Ok(())
}

pub(super) fn idle_registers() -> Result<super::idle::Local> {
    let regs = local_registers()?;
    Ok(super::idle::Local {
        dist: regs.distributor,
        lines: regs.irq_count,
        private: regs.redistributor + super::gicv3_regs::FRAME_SIZE,
        interface: super::idle::Interface::V3 { redistributor: regs.redistributor },
    })
}

pub(crate) fn enable_local_irq(hwirq: u32) -> Result<()> {
    if hwirq >= 32 {
        return Err(Error::new(EINVAL));
    }
    local_registers()?
        .set_enabled(hwirq, true)
        .map_err(|_| Error::new(EINVAL))
}

pub(crate) fn virq_for(hwirq: u32) -> Option<usize> {
    let shared = SHARED.get()?;
    (hwirq < shared.irq_count).then_some(shared.irq_base + hwirq as usize)
}

pub(crate) fn send_sgi(sgi: u8, target: Option<u64>) -> Result<()> {
    let shared = SHARED.get().ok_or(Error::new(ENODEV))?;
    let value = gicv3_sgi::encode(
        sgi,
        target,
        shared.rss && gicv3_cpu::supports_range_selector(),
    )
    .map_err(|_| Error::new(EINVAL))?;
    gicv3_cpu::send_sgi(value);
    Ok(())
}

#[derive(Debug)]
pub struct GicV3 {
    distributor: (usize, usize),
    redistributors: Vec<(usize, usize)>,
    stride: Option<usize>,
    registers: Option<Registers<Mmio>>,
    irq_range: (usize, usize),
}

impl GicV3 {
    pub fn new() -> Self {
        Self::with_regions((0, 0), Vec::new())
    }

    // ACPI callers provide ranges mapped with device attributes. DT callers
    // use the physmap, whose controller ranges are registered during startup.
    pub(crate) fn with_regions(
        distributor: (usize, usize),
        redistributors: Vec<(usize, usize)>,
    ) -> Self {
        Self {
            distributor,
            redistributors,
            stride: None,
            registers: None,
            irq_range: (0, 0),
        }
    }

    fn parse(&mut self, fdt: &Fdt) -> Result<()> {
        let node = fdt
            .all_compatible(&["arm,gic-v3"])
            .next()
            .ok_or(Error::new(EINVAL))?;
        let count = match node.raw_property("#redistributor-regions") {
            Some(p) => p.as_value::<u32>().map_err(|_| Error::new(EINVAL))? as usize,
            None => 1,
        };
        if count == 0 {
            return Err(Error::new(EINVAL));
        }
        self.stride = match node.raw_property("redistributor-stride") {
            Some(p) => Some(
                usize::try_from(p.as_value::<u64>().map_err(|_| Error::new(EINVAL))?)
                    .map_err(|_| Error::new(EINVAL))?,
            ),
            None => None,
        };
        let reg = node.reg().ok_or(Error::new(EINVAL))?;
        // Consume one iterator: the distributor is first, followed by each
        // redistributor region. Optional GICC/GICH/GICV ranges come last.
        let mut ranges = reg.iter::<usize, usize>();
        let mut next_range = || -> Result<(usize, usize)> {
            let region = ranges
                .next()
                .ok_or(Error::new(EINVAL))?
                .map_err(|_| Error::new(EINVAL))?;
            let physical = translate_mmio_address(fdt, &node, &region).ok_or(Error::new(EINVAL))?;
            let address = crate::PHYS_OFFSET
                .checked_add(physical)
                .ok_or(Error::new(EINVAL))?;
            address.checked_add(region.len).ok_or(Error::new(EINVAL))?;
            Ok((address, region.len))
        };
        self.distributor = next_range()?;
        self.redistributors.clear();
        for _ in 0..count {
            self.redistributors.push(next_range()?);
        }
        Ok(())
    }

    fn registers(&self) -> &Registers<Mmio> {
        self.registers
            .as_ref()
            .expect("GICv3 has not been initialized")
    }
}

impl InterruptHandler for GicV3 {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {}
}

impl InterruptController for GicV3 {
    fn irq_init(
        &mut self,
        fdt: Option<&Fdt>,
        desc: &mut [IrqDesc; 1024],
        chip: usize,
        next: &mut usize,
    ) -> Result<()> {
        if let Some(fdt) = fdt {
            self.parse(fdt)?;
        }
        let mpidr = unsafe { control_regs::mpidr() };
        let registers = Registers::discover(
            Mmio,
            self.distributor,
            &self.redistributors,
            self.stride,
            mpidr,
        )
        .map_err(|err| {
            error!("GICv3 discovery failed: {:?}", err);
            Error::new(EINVAL)
        })?;
        let end = next
            .checked_add(registers.irq_count as usize)
            .filter(|&end| end <= desc.len())
            .ok_or(Error::new(EINVAL))?;
        // Check SRE before issuing any other ICC system-register accesses.
        unsafe {
            gicv3_cpu::enable_system_registers().map_err(|()| {
                error!("GICv3 system register interface blocked by firmware");
                Error::new(EINVAL)
            })?;
        }
        registers
            .init_distributor(mpidr)
            .and_then(|()| registers.init_redistributor())
            .map_err(|err| {
                error!("GICv3 register initialization failed: {:?}", err);
                Error::new(EINVAL)
            })?;
        unsafe {
            gicv3_cpu::init();
        }
        // Wakeup, TLB and Park IPIs.
    for sgi in 0..3 {
            registers
                .set_enabled(sgi, true)
                .map_err(|_| Error::new(EINVAL))?;
        }
        for (hwirq, entry) in desc[*next..end].iter_mut().enumerate() {
            entry.basic.ic_idx = chip;
            entry.basic.ic_irq = hwirq as u32;
            entry.basic.used = true;
        }
        info!(
            "GICv3: {} IRQs, boot MPIDR={:#x}, GICR={:#x}, irq_range=({}, {})",
            registers.irq_count, mpidr, registers.redistributor, *next, end
        );
        self.irq_range = (*next, end);
        SHARED.call_once(|| Shared {
            distributor: self.distributor,
            redistributors: self.redistributors.clone(),
            stride: self.stride,
            irq_base: *next,
            irq_count: registers.irq_count,
            rss: Mmio.read32(self.distributor.0 + 4) & (1 << 26) != 0,
        });
        publish_local(&registers, mpidr);
        self.registers = Some(registers);
        *next = end;
        Ok(())
    }

    fn irq_ack(&mut self) -> u32 {
        gicv3_cpu::acknowledge()
    }
    fn irq_eoi(&mut self, irq: u32) {
        gicv3_cpu::end(irq);
    }

    fn irq_priority_drop(&mut self, irq: u32) {
        gicv3_cpu::priority_drop(irq);
    }

    fn irq_user_ack(&mut self, irq: u32) {
        gicv3_cpu::deactivate(irq);
    }

    fn irq_enable(&mut self, irq: u32) {
        self.registers()
            .set_enabled(irq, true)
            .expect("invalid GICv3 enable");
    }
    fn irq_disable(&mut self, irq: u32) {
        self.registers()
            .set_enabled(irq, false)
            .expect("invalid GICv3 disable");
    }
    fn irq_configure(&mut self, irq: IrqCell) -> Result<()> {
        let (kind, id, flags) = irq.gic_v3().ok_or(Error::new(EINVAL))?;
        let offset = match kind {
            0 if id < 988 => 32,
            1 if id < 16 => 16,
            _ => return Err(Error::new(EINVAL)),
        };
        self.registers()
            .configure(id + offset, flags)
            .map_err(|_| Error::new(EINVAL))
    }
    fn irq_xlate(&self, irq: IrqCell) -> Result<usize> {
        let (kind, id, _) = irq.gic_v3().ok_or(Error::new(EINVAL))?;
        let hwirq = match kind {
            0 if id < 988 => id + 32,
            1 if id < 16 => id + 16,
            _ => return Err(Error::new(EINVAL)),
        };
        self.irq_to_virq(hwirq).ok_or(Error::new(EINVAL))
    }
    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        (hwirq < self.registers().irq_count).then_some(self.irq_range.0 + hwirq as usize)
    }
}
