use alloc::{boxed::Box, vec::Vec};
use fdt::properties::PHandle;

use super::{Madt, MadtEntry};
use crate::{
    arch::device::irqchip::{
        gic::{GenericInterruptController, GicCpuIf, GicDistIf},
        gicv3::GicV3,
    },
    dtb::irqchip::{IrqChipItem, IRQ_CHIP},
    memory::{map_device_memory, PhysicalAddress, PAGE_SIZE},
};

pub(super) fn init(madt: Madt) {
    let mut gicd_opt = None;
    let mut giccs = Vec::new();
    let mut gicrs = Vec::new();
    for madt_entry in madt.iter() {
        debug!("      {:#x?}", madt_entry);
        match madt_entry {
            MadtEntry::Gicc(gicc) => {
                giccs.push(gicc);
            }
            MadtEntry::Gicd(gicd) => {
                if gicd_opt.is_some() {
                    warn!("Only one GICD should be present on a system, ignoring this one");
                } else {
                    gicd_opt = Some(gicd);
                }
            }
            MadtEntry::Gicr(gicr) => gicrs.push(gicr),
            _ => {}
        }
    }
    let Some(gicd) = gicd_opt else {
        warn!("No GICD found");
        return;
    };
    match gicd.gic_version {
        1 | 2 => {
            let mut gic_dist_if = GicDistIf::default();
            unsafe {
                let phys = PhysicalAddress::new(gicd.physical_base_address as usize);
                let virt = map_device_memory(phys, PAGE_SIZE);
                gic_dist_if.init(virt.data());
            }
            #[allow(clippy::never_loop)]
            for gicc in giccs {
                let mut gic_cpu_if = GicCpuIf::default();
                unsafe {
                    let phys = PhysicalAddress::new(gicc.physical_base_address as usize);
                    let virt = map_device_memory(phys, PAGE_SIZE);
                    gic_cpu_if.init(virt.data())
                };
                info!("{:#x?}", gic_cpu_if);
                let gic = GenericInterruptController {
                    gic_dist_if,
                    gic_cpu_if,
                    irq_range: (0, 0),
                };
                let chip = IrqChipItem {
                    phandle: PHandle::new(0),
                    parents: Vec::new(),
                    children: Vec::new(),
                    ic: Box::new(gic),
                };
                unsafe { IRQ_CHIP.irq_chip_list.chips.push(chip) };
                //TODO: support more GICCs
                break;
            }
        }
        3 => {
            // GICv3 needs the complete 64 KiB distributor and both frames
            // of each redistributor. Do not initialize it through GICv2.
            let dist_phys = PhysicalAddress::new(gicd.physical_base_address as usize);
            let distributor = unsafe { map_device_memory(dist_phys, 0x1_0000) };
            let mut regions = Vec::new();
            if !gicrs.is_empty() {
                for gicr in gicrs {
                    let address = gicr.discovery_range_base_address as usize;
                    let size = gicr.discovery_range_length as usize;
                    if address == 0 || size < 0x2_0000 || address.checked_add(size).is_none() {
                        error!("invalid ACPI GIC redistributor range");
                        return;
                    }
                    let virt = unsafe { map_device_memory(PhysicalAddress::new(address), size) };
                    regions.push((virt.data(), size));
                }
            } else {
                // Older firmware can describe a single redistributor per
                // processor in GICC rather than using discovery ranges.
                for gicc in giccs {
                    if gicc.flags & 1 == 0 || gicc.gicr_base_address == 0 {
                        continue;
                    }
                    let phys = PhysicalAddress::new(gicc.gicr_base_address as usize);
                    let virt = unsafe { map_device_memory(phys, 0x2_0000) };
                    regions.push((virt.data(), 0x2_0000));
                }
            }
            let gic = GicV3::with_regions((distributor.data(), 0x1_0000), regions);
            let chip = IrqChipItem {
                phandle: PHandle::new(0),
                parents: Vec::new(),
                children: Vec::new(),
                ic: Box::new(gic),
            };
            unsafe { IRQ_CHIP.irq_chip_list.chips.push(chip) };
        }
        _ => {
            warn!("unsupported GIC version {}", gicd.gic_version);
        }
    }
    unsafe { IRQ_CHIP.init(None) };
}
