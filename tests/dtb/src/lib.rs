#![allow(dead_code)]
type Parser<'a> = (
    fdt::parsing::aligned::AlignedParser<'a>,
    fdt::parsing::Panic,
);
type Fdt<'a> = fdt::Fdt<'a, Parser<'a>>;
type FdtNode<'a> = fdt::nodes::Node<'a, Parser<'a>>;
#[path = "../../../sources/kernel/src/dtb/interrupts.rs"]
mod interrupts;

/// Check the platform contract of the actual DTB supplied to U-Boot/UEFI.
pub fn check_board(bytes: &[u8]) -> Result<String, String> {
    use fdt::properties::{Compatible, Status};
    let aligned: Vec<u32> = bytes
        .chunks(4)
        .map(|chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            u32::from_ne_bytes(word)
        })
        .collect();
    let fdt = Fdt::new(&aligned).map_err(|e| format!("invalid DTB: {e:?}"))?;
    if !fdt
        .find_node("/")
        .ok_or("missing root")?
        .property::<Compatible>()
        .is_some_and(|c| c.compatible_with("pine64,pinebook-pro"))
    {
        return Err("DTB does not describe a Pinebook Pro".into());
    }
    let stdout = fdt.root().chosen().stdout().ok_or("missing stdout-path")?;
    let uart = stdout.node;
    let uart_reg = uart
        .reg()
        .ok_or("missing UART range")?
        .iter::<usize, usize>()
        .next()
        .ok_or("empty UART range")?
        .map_err(|e| format!("UART range: {e:?}"))?;
    if uart_reg.address != 0xff1a0000
        || uart_reg.len < 0x80
        || uart
            .raw_property("reg-shift")
            .and_then(|p| p.as_value::<u32>().ok())
            != Some(2)
        || uart
            .raw_property("reg-io-width")
            .and_then(|p| p.as_value::<u32>().ok())
            != Some(4)
        || matches!(uart.property::<Status>(), Some(Status::DISABLED))
    {
        return Err("unsupported UART layout/status".into());
    }
    let gic = fdt
        .all_compatible(&["arm,gic-v3"])
        .next()
        .ok_or("missing GICv3")?;
    let regions = gic.reg().ok_or("missing GIC ranges")?;
    let mut regions = regions.iter::<usize, usize>();
    let dist = regions
        .next()
        .ok_or("missing distributor")?
        .map_err(|e| format!("GICD: {e:?}"))?;
    let redist = regions
        .next()
        .ok_or("missing redistributors")?
        .map_err(|e| format!("GICR: {e:?}"))?;
    if dist.address != 0xfee00000
        || dist.len < 0x10000
        || redist.address != 0xfef00000
        || redist.len < 6 * 0x20000
    {
        return Err("unexpected RK3399 GIC register layout".into());
    }
    let (uart_parent, uart_irq) = interrupts::get(&fdt, uart, 0).ok_or("missing UART interrupt")?;
    if uart_parent.id() != gic.id() || uart_irq.gic_v3() != Some((0, 100, 4)) {
        return Err("wrong UART interrupt controller/specifier".into());
    }
    let timer = fdt
        .all_compatible(&["arm,armv8-timer"])
        .next()
        .ok_or("missing timer")?;
    let (timer_parent, timer_irq) =
        interrupts::get(&fdt, timer, 2).ok_or("missing virtual timer interrupt")?;
    if timer_parent.id() != gic.id() || timer_irq.gic_v3() != Some((1, 11, 8)) {
        return Err("wrong virtual timer interrupt".into());
    }
    let cpus = fdt.find_node("/cpus").ok_or("missing CPU topology")?;
    let mut mpidrs = Vec::new();
    for cpu in cpus.children() {
        if cpu.name().name == "cpu" && !matches!(cpu.property::<Status>(), Some(Status::DISABLED)) {
            let reg = cpu.raw_property("reg").ok_or("missing CPU MPIDR")?;
            let id = reg.as_value::<u64>().map_err(|e| format!("MPIDR: {e:?}"))?;
            mpidrs.push(id);
        }
    }
    mpidrs.sort_unstable();
    if mpidrs != [0, 1, 2, 3, 0x100, 0x101] {
        return Err(format!("unexpected CPU topology: {mpidrs:x?}"));
    }
    Ok(format!(
        "Pinebook Pro: UART2@{:#x} {:?}, GICD@{:#x}, GICR@{:#x}, virtual timer {:?}, 6 CPUs",
        uart_reg.address, stdout.params, dist.address, redist.address, timer_irq
    ))
}
#[path = "../../../sources/kernel/src/dtb/irqcell.rs"]
mod irqcell;
