use crate::dtb::{
    irqchip::{InterruptController, IRQ_CHIP},
    Fdt, FdtNode,
};
use alloc::boxed::Box;
use fdt::properties::PHandle;

pub(crate) mod gic;
pub(crate) mod gicv3;
mod gicv3_cpu;
mod gicv3_regs;
mod gicv3_sgi;
pub(crate) mod idle;
mod irq_bcm2835;
mod irq_bcm2836;
mod null;

pub(crate) fn new_irqchip(ic_str: &str) -> Option<Box<dyn InterruptController>> {
    if ic_str.contains("arm,gic-v3") {
        Some(Box::new(gicv3::GicV3::new()))
    } else if ic_str.contains("arm,cortex-a15-gic") || ic_str.contains("arm,gic-400") {
        Some(Box::new(gic::GenericInterruptController::new()))
    } else if ic_str.contains("brcm,bcm2836-l1-intc") {
        Some(Box::new(irq_bcm2836::Bcm2836ArmInterruptController::new()))
    } else if ic_str.contains("brcm,bcm2836-armctrl-ic") {
        Some(Box::new(irq_bcm2835::Bcm2835ArmInterruptController::new()))
    } else {
        warn!("no driver for interrupt controller {:?}", ic_str);
        //TODO: return None and handle it properly
        Some(Box::new(null::Null))
    }
}

pub(crate) fn ic_for_chip<'a>(fdt: &Fdt<'a>, node: &FdtNode<'a>, index: usize) -> Option<usize> {
    let (parent, _) = crate::dtb::interrupts::get(fdt, *node, index)?;
    let phandle = parent.property::<PHandle>()?;
    unsafe { IRQ_CHIP.phandle_to_ic_idx(phandle) }
}

pub(crate) fn init_ap() -> syscall::Result<()> {
    if gicv3::active() {
        gicv3::init_current_cpu()
    } else if gic::active() {
        gic::init_current_cpu()?;
        gic::current_cpu_target_mask()
            .map(|_| ())
            .ok_or_else(|| syscall::Error::new(syscall::error::EINVAL))
    } else {
        Err(syscall::Error::new(syscall::error::ENODEV))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CpuTarget {
    GicV2(u8),
    GicV3(u64),
}

pub(crate) fn target_for(cpu: &crate::percpu::PercpuBlock) -> Option<CpuTarget> {
    if gicv3::active() {
        gicv3::target_for(cpu).map(CpuTarget::GicV3)
    } else if gic::active() {
        let mask = cpu
            .misc_arch_info
            .gic_target_mask
            .load(core::sync::atomic::Ordering::Acquire);
        (mask != 0).then_some(CpuTarget::GicV2(mask))
    } else {
        None
    }
}

pub(crate) fn validate_cpus(cpus: impl Iterator<Item = u64>) -> syscall::Result<()> {
    use syscall::{
        error::{EINVAL, ENODEV},
        Error,
    };
    if gicv3::active() {
        for mpidr in cpus {
            gicv3::check_cpu(mpidr)?;
        }
        Ok(())
    } else {
        let capacity = gic::cpu_capacity().ok_or(Error::new(ENODEV))?;
        if cpus.count() > capacity || gic::current_cpu_target_mask().is_none() {
            return Err(Error::new(EINVAL));
        }
        Ok(())
    }
}

pub(crate) fn enable_local_irq(hwirq: u32) -> syscall::Result<()> {
    if gicv3::active() {
        gicv3::enable_local_irq(hwirq)
    } else if gic::active() {
        gic::enable_local_irq(hwirq)
    } else {
        Err(syscall::Error::new(syscall::error::ENODEV))
    }
}

pub(crate) fn acknowledge_root() -> (u32, u32, Option<usize>) {
    if gicv3::active() {
        let hwirq = gicv3_cpu::acknowledge();
        return (hwirq, hwirq, gicv3::virq_for(hwirq));
    }
    if let Some(raw) = gic::acknowledge_local() {
        let hwirq = raw & 0x3ff;
        return (raw, hwirq, gic::virq_for(raw));
    }

    unsafe {
        let ic = &mut IRQ_CHIP.irq_chip_list.chips
            [super::ROOT_IC_IDX.load(core::sync::atomic::Ordering::Acquire)]
        .ic;
        let raw = ic.irq_ack();
        (raw, raw, ic.irq_to_virq(raw))
    }
}

pub(crate) fn end_root(raw_iar: u32) {
    if gicv3::active() {
        gicv3_cpu::end(raw_iar);
        return;
    }
    if gic::end_local(raw_iar) {
        return;
    }
    unsafe {
        IRQ_CHIP.irq_chip_list.chips
            [super::ROOT_IC_IDX.load(core::sync::atomic::Ordering::Acquire)]
        .ic
        .irq_eoi(raw_iar);
    }
}

pub(crate) fn send_sgi(sgi: u8, target: Option<CpuTarget>) -> syscall::Result<()> {
    use syscall::{
        error::{EINVAL, ENODEV},
        Error,
    };
    if sgi >= 16 {
        return Err(Error::new(EINVAL));
    }
    if gicv3::active() {
        match target {
            Some(CpuTarget::GicV3(mpidr)) => gicv3::send_sgi(sgi, Some(mpidr)),
            Some(CpuTarget::GicV2(_)) => Err(Error::new(EINVAL)),
            None => {
                // Address only published CPUs. IRM=1 would also hit a PE
                // still polling its boot SGI/timer self-test.
                let online = crate::cpu_count();
                for id in 0..online {
                    let id = crate::cpu_set::LogicalCpuId::new(id);
                    if id == crate::cpu_id() {
                        continue;
                    }
                    let cpu = crate::percpu::get_percpu_block(id).ok_or(Error::new(ENODEV))?;
                    let mpidr = gicv3::target_for(cpu).ok_or(Error::new(ENODEV))?;
                    gicv3::send_sgi(sgi, Some(mpidr))?;
                }
                Ok(())
            }
        }
    } else {
        match target {
            Some(CpuTarget::GicV2(mask)) => gic::send_sgi(sgi, Some(mask)),
            Some(CpuTarget::GicV3(_)) => Err(Error::new(EINVAL)),
            None => gic::send_sgi(sgi, None),
        }
    }
}
