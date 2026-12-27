//! Resolve inherited interrupt parents without the pinned fdt parser's
//! immediate-parent fallback. Root-level RK3399/QEMU devices inherit the
//! root's interrupt-parent property, not the root node as their controller.
use super::{irqcell::IrqCell, Fdt, FdtNode};
use fdt::properties::PHandle;

pub(crate) fn parent<'a>(fdt: &Fdt<'a>, node: FdtNode<'a>) -> Option<FdtNode<'a>> {
    let mut current = node;
    loop {
        if let Some(property) = current.raw_property("interrupt-parent") {
            let handle = property.as_value::<u32>().ok()?;
            return fdt.root().resolve_phandle(PHandle::new(handle));
        }
        current = current.parent()?;
        if current.raw_property("interrupt-controller").is_some() {
            return Some(current);
        }
    }
}

fn cell_count(node: FdtNode<'_>) -> Option<usize> {
    let count = node
        .raw_property("#interrupt-cells")?
        .as_value::<u32>()
        .ok()?;
    (1..=4).contains(&count).then_some(count as usize)
}

pub(crate) fn get<'a>(
    fdt: &Fdt<'a>,
    node: FdtNode<'a>,
    index: usize,
) -> Option<(FdtNode<'a>, IrqCell)> {
    // interrupts-extended takes precedence and names each parent explicitly.
    if let Some(property) = node.raw_property("interrupts-extended") {
        if property.value.len() % 4 != 0 {
            return None;
        }
        let mut cells = property
            .value
            .chunks_exact(4)
            .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
        let mut current = 0;
        while let Some(handle) = cells.next() {
            let parent = fdt.root().resolve_phandle(PHandle::new(handle))?;
            let count = cell_count(parent)?;
            if cells.len() < count {
                return None;
            }
            let irq = IrqCell::from_cells(cells.by_ref().take(count))?;
            if current == index {
                return Some((parent, irq));
            }
            current += 1;
        }
        return None;
    }
    let property = node.raw_property("interrupts")?;
    let parent = parent(fdt, node)?;
    let stride = cell_count(parent)? * 4;
    if property.value.len() % stride != 0 {
        return None;
    }
    let start = index.checked_mul(stride)?;
    let bytes = property.value.get(start..start.checked_add(stride)?)?;
    let cells = bytes
        .chunks_exact(4)
        .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
    Some((parent, IrqCell::from_cells(cells)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> std::vec::Vec<u32> {
        include_bytes!("testdata/interrupts.dtb")
            .chunks_exact(4)
            .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap()))
            .collect()
    }

    #[test]
    fn root_level_uart_and_timer_inherit_root_interrupt_parent() {
        let data = fixture();
        let fdt = Fdt::new(&data).unwrap();
        let uart = fdt.find_node("/serial@ff1a0000").unwrap();
        let timer = fdt.find_node("/timer").unwrap();
        let gic = fdt.find_node("/interrupt-controller@fee00000").unwrap();
        let (controller, irq) = get(&fdt, uart, 0).unwrap();
        assert_eq!(controller.id(), gic.id());
        assert_eq!(irq, IrqCell::L4(0, 100, 4, 0));
        assert_eq!(get(&fdt, timer, 2).unwrap().1, IrqCell::L4(1, 11, 8, 0));
        assert!(get(&fdt, timer, 4).is_none());
    }

    #[test]
    fn nested_bus_override_and_extended_interrupts_use_correct_controller() {
        let data = fixture();
        let fdt = Fdt::new(&data).unwrap();
        let gpio = fdt.find_node("/gpio").unwrap();
        let nested = fdt.find_node("/bus/device").unwrap();
        let (controller, irq) = get(&fdt, nested, 0).unwrap();
        assert_eq!(controller.id(), gpio.id());
        assert_eq!(irq, IrqCell::L2(7, 4));
        let extended = fdt.find_node("/extended").unwrap();
        assert_eq!(get(&fdt, extended, 0).unwrap().1, IrqCell::L4(0, 100, 4, 0));
        let (controller, irq) = get(&fdt, extended, 1).unwrap();
        assert_eq!(controller.id(), gpio.id());
        assert_eq!(irq, IrqCell::L2(8, 1));
    }

    #[test]
    fn maintenance_ppi_resolves_to_self_and_malformed_specifier_is_rejected() {
        let data = fixture();
        let fdt = Fdt::new(&data).unwrap();
        let gic = fdt.find_node("/interrupt-controller@fee00000").unwrap();
        assert_eq!(get(&fdt, gic, 0).unwrap().0.id(), gic.id());
        assert!(get(&fdt, fdt.find_node("/truncated").unwrap(), 0).is_none());
        assert!(get(&fdt, fdt.find_node("/truncated-extended").unwrap(), 0).is_none());
    }
}
