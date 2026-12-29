//! Validate RK3399 wiring before mapping the SoC registers.
use std::io;

use fdt::properties::PHandle;

use super::{Fdt, FdtParser};

type Node<'a> = fdt::nodes::Node<'a, FdtParser<'a>>;

// Region zero covers configuration. The following outbound regions
// use these identity-mapped memory addresses on the CPU and PCI sides.
pub(super) const MEM_BASE: u32 = 0xfa00_0000;
pub(super) const MEM_SIZE: u32 = 0x01e0_0000;
pub(super) const GIC_SPI: u32 = 0;
pub(super) const IRQ_LEVEL_HIGH: u32 = 4;

#[derive(Debug)]
pub(super) struct Config {
    pub axi: usize,
    pub apb: usize,
    pub gpio: usize,
    pub perst_pin: u32,
    pub active_low: bool,
    pub lanes: u32,
    pub gen2: bool,
    pub no_l0s: bool,
    pub gic_phandle: u32,
    pub legacy_spi: u32,
    pub scan_delay_ms: u64,
}

impl Config {
    /// The "ep" GPIO's logical 1 releases the device. Apply the DT
    /// polarity once, leaving every other pin untouched.
    pub fn reset_level(&self, old: u32, release: bool) -> u32 {
        let bit = 1 << self.perst_pin;
        if release ^ self.active_low {
            old | bit
        } else {
            old & !bit
        }
    }
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn enabled(node: &Node<'_>) -> bool {
    node.raw_property("status")
        .is_none_or(|p| matches!(p.value, b"okay\0" | b"ok\0"))
}

fn cells(node: &Node<'_>, name: &'static str) -> io::Result<Vec<u32>> {
    let prop = node.raw_property(name).ok_or_else(|| invalid(name))?;
    if prop.value.len() % 4 != 0 {
        return Err(invalid(name));
    }
    Ok(prop
        .value
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
        .collect())
}

fn cell(node: &Node<'_>, name: &'static str) -> io::Result<Option<u32>> {
    node.raw_property(name)
        .map(|prop| {
            let bytes = prop.value.try_into().map_err(|_| invalid(name))?;
            Ok(u32::from_be_bytes(bytes))
        })
        .transpose()
}

fn index(node: &Node<'_>, names: &'static str, name: &[u8]) -> Option<usize> {
    node.raw_property(names)?
        .value
        .split(|&b| b == 0)
        .position(|n| n == name)
}

pub(super) fn parse(dt: &Fdt<'_>) -> io::Result<Option<Config>> {
    let Some(node) = dt.all_compatible(&["rockchip,rk3399-pcie"]).find(enabled) else {
        return Ok(None);
    };
    let regs = cells(&node, "reg")?;
    let region = |name: &[u8], address: u32, len: u32| {
        let i = index(&node, "reg-names", name).ok_or_else(|| invalid("PCIe reg-names"))?;
        if regs.len() % 4 != 0 || regs.chunks_exact(4).nth(i) != Some(&[0, address, 0, len][..]) {
            return Err(invalid("unsupported PCIe register layout"));
        }
        Ok(address as usize)
    };
    let axi = region(b"axi-base", 0xf800_0000, 0x0200_0000)?;
    let apb = region(b"apb-base", 0xfd00_0000, 0x0100_0000)?;

    let ranges = cells(&node, "ranges")?;
    if ranges.len() % 7 != 0
        || !ranges.chunks_exact(7).any(|r| {
            r[0] & 0x4300_0000 == 0x0200_0000
                && r[1..6] == [0, MEM_BASE, 0, MEM_BASE, 0]
                && r[6] >= MEM_SIZE
        })
    {
        return Err(invalid("missing identity-mapped PCIe memory window"));
    }
    if node.raw_property("bus-range").is_some()
        && !matches!(cells(&node, "bus-range")?.as_slice(), [0, 1..=255])
    {
        return Err(invalid("PCIe bus-range must include buses 0 and 1"));
    }

    let ep = cells(&node, "ep-gpios")?;
    let [phandle, perst_pin @ 0..=31, flags @ 0..=1] = ep[..] else {
        return Err(invalid("unsupported ep-gpios specifier"));
    };
    let bank = dt
        .root()
        .resolve_phandle(PHandle::new(phandle))
        .ok_or_else(|| invalid("missing reset GPIO bank"))?;
    let reg = cells(&bank, "reg")?;
    let [0, gpio, 0, 8..=u32::MAX] = reg[..] else {
        return Err(invalid("reset GPIO bank range"));
    };
    if !enabled(&bank)
        || index(&bank, "compatible", b"rockchip,gpio-bank").is_none()
        || bank.raw_property("gpio-controller").is_none()
        || cell(&bank, "#gpio-cells")? != Some(2)
        || !matches!(
            gpio,
            0xff72_0000 | 0xff73_0000 | 0xff78_0000 | 0xff78_8000 | 0xff79_0000
        )
    {
        return Err(invalid("unsupported reset GPIO bank"));
    }
    let lanes = cell(&node, "num-lanes")?.unwrap_or(1);
    if !matches!(lanes, 1 | 2 | 4) {
        return Err(invalid("invalid PCIe lane count"));
    }
    let gen2 = match cell(&node, "max-link-speed")?.unwrap_or(1) {
        1 => false,
        2 => true,
        _ => return Err(invalid("unsupported max-link-speed")),
    };

    let legacy_idx = index(&node, "interrupt-names", b"legacy")
        .ok_or_else(|| invalid("missing legacy interrupt"))?;
    let root = dt.find_node("/").ok_or_else(|| invalid("root node"))?;
    let gic_phandle = cell(&node, "interrupt-parent")?
        .or(cell(&root, "interrupt-parent")?)
        .ok_or_else(|| invalid("missing interrupt-parent"))?;
    let gic = dt
        .root()
        .resolve_phandle(PHandle::new(gic_phandle))
        .ok_or_else(|| invalid("interrupt controller"))?;
    let n = cell(&gic, "#interrupt-cells")?.unwrap_or(0) as usize;
    let ints = cells(&node, "interrupts")?;
    if !enabled(&gic)
        || index(&gic, "compatible", b"arm,gic-v3").is_none()
        || gic.raw_property("interrupt-controller").is_none()
        || !matches!(n, 3 | 4)
        || ints.len() % n != 0
    {
        return Err(invalid("unsupported PCIe interrupt parent or cells"));
    }
    // The fourth GICv3 cell is for PPI partitions. Normalize an SPI
    // to the three cells supported by LegacyInterruptLine only if zero.
    let legacy_spi = match ints.chunks_exact(n).nth(legacy_idx) {
        Some([GIC_SPI, irq, IRQ_LEVEL_HIGH] | [GIC_SPI, irq, IRQ_LEVEL_HIGH, 0]) if *irq < 988 => {
            *irq
        }
        _ => return Err(invalid("expected level-high legacy GIC SPI")),
    };

    Ok(Some(Config {
        axi,
        apb,
        gpio: gpio as usize,
        perst_pin,
        active_low: flags != 0,
        lanes,
        gen2,
        no_l0s: node.raw_property("aspm-no-l0s").is_some(),
        gic_phandle,
        legacy_spi,
        // A slow Optane M10 can stall the host on its first config read.
        scan_delay_ms: u64::from(cell(&node, "bus-scan-delay-ms")?.unwrap_or(1000)),
    }))
}
