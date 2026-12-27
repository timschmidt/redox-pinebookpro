//! Device tree helpers.

type DtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);
pub type Fdt<'a> = fdt::Fdt<'a, DtParser<'a>>;
pub type DtNode<'a> = fdt::nodes::Node<'a, DtParser<'a>>;

/// Information about one controller node we may drive.
#[derive(Clone, Debug)]
pub struct MmcNode {
    pub path_name: String,
    pub reg_addr: usize,
    pub reg_size: usize,
    pub okay: bool,
    pub bus_width: Option<u32>,
    pub fifo_depth: Option<u32>,
    pub max_frequency: Option<u32>,
    pub non_removable: bool,
    pub sdio: bool,
    pub has_phys: bool,
    /// `/scheme/irq/phandle-…` path of the controller's interrupt.
    pub irq: Option<String>,
    /// Card detect line from `cd-gpios`.
    pub cd_gpio: Option<CdGpio>,
    /// `broken-cd`: no card detect, the slot must be polled.
    pub broken_cd: bool,
}

/// A card-detect GPIO: the bank's register base, the pin, and whether a
/// low level means "card present".
#[derive(Clone, Copy, Debug)]
pub struct CdGpio {
    pub bank_base: usize,
    pub pin: u32,
    pub active_low: bool,
}

pub fn read_dtb() -> Option<Vec<u8>> {
    match std::fs::read("/scheme/kernel.dtb") {
        Ok(data) if !data.is_empty() => Some(data),
        Ok(_) => None,
        Err(err) => {
            log::warn!("rk3399-mmcd: cannot read /scheme/kernel.dtb: {err}");
            None
        }
    }
}

fn prop_bytes<'a>(node: &DtNode<'a>, name: &str) -> Option<&'a [u8]> {
    node.raw_property(name).map(|p| p.value)
}

pub fn prop_u32(node: &DtNode<'_>, name: &str) -> Option<u32> {
    let v = prop_bytes(node, name)?;
    if v.len() >= 4 {
        Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    } else {
        None
    }
}

pub fn prop_present(node: &DtNode<'_>, name: &str) -> bool {
    node.raw_property(name).is_some()
}

/// `status` absent or "okay"/"ok" means enabled.
pub fn is_okay(node: &DtNode<'_>) -> bool {
    match prop_bytes(node, "status") {
        None => true,
        Some(v) => {
            let s = v.split(|&b| b == 0).next().unwrap_or(&[]);
            s == b"okay" || s == b"ok"
        }
    }
}

/// First `reg` entry of a node.
///
/// No `ranges` translation is done: RK3399 peripherals sit directly under
/// the root node, whose address space is the CPU physical address space.
pub fn first_reg(node: &DtNode<'_>) -> Option<(usize, usize)> {
    let reg = node.reg()?.iter::<u64, u64>().next()?.ok()?;
    Some((reg.address as usize, reg.len as usize))
}

pub fn find_mmc_nodes(fdt: &Fdt<'_>, compatible: &[&str]) -> Vec<MmcNode> {
    let mut out = Vec::new();
    for node in fdt.all_compatible(compatible) {
        let Some((reg_addr, reg_size)) = first_reg(&node) else {
            log::warn!("rk3399-mmcd: node {} has no usable reg", node.name());
            continue;
        };
        out.push(MmcNode {
            path_name: format!("{}", node.name()),
            reg_addr,
            reg_size,
            okay: is_okay(&node),
            bus_width: prop_u32(&node, "bus-width"),
            fifo_depth: prop_u32(&node, "fifo-depth"),
            max_frequency: prop_u32(&node, "max-frequency"),
            non_removable: prop_present(&node, "non-removable"),
            sdio: prop_present(&node, "cap-sdio-irq") || prop_present(&node, "mmc-pwrseq"),
            has_phys: prop_present(&node, "phys"),
            irq: irq_path(fdt, &node),
            cd_gpio: cd_gpio(fdt, &node),
            broken_cd: prop_present(&node, "broken-cd"),
        });
    }
    out
}

/// Physical base of the first enabled node with the given compatible.
pub fn find_reg_by_compatible(fdt: &Fdt<'_>, compatible: &str) -> Option<(usize, usize)> {
    fdt.all_compatible(&[compatible])
        .filter(is_okay)
        .find_map(|n| first_reg(&n))
}

/// Default RK3399 GRF base and eMMC PHY offset (rk3399.dtsi).
const RK3399_GRF_BASE: usize = 0xff77_0000;
const RK3399_EMMC_PHY_OFFSET: usize = 0xf780;

/// Physical address of the RK3399 eMMC PHY registers. The PHY node is a
/// child of the GRF syscon node and its `reg` is an offset into the GRF.
pub fn find_emmc_phy(fdt: &Fdt<'_>) -> Option<usize> {
    let node = fdt
        .all_compatible(&["rockchip,rk3399-emmc-phy"])
        .find(is_okay)?;
    let offset = first_reg(&node).map_or(RK3399_EMMC_PHY_OFFSET, |r| r.0);
    let grf_base =
        find_reg_by_compatible(fdt, "rockchip,rk3399-grf").map_or(RK3399_GRF_BASE, |r| r.0);
    if offset >= 0x10000 {
        log::warn!("rk3399-mmcd: unexpected eMMC PHY reg {offset:#x}, using default");
        return Some(RK3399_GRF_BASE + RK3399_EMMC_PHY_OFFSET);
    }
    Some(grf_base + offset)
}

/// The kernel IRQ scheme path for a node's first interrupt: its `interrupts`
/// cells under the `interrupt-parent` phandle (the node's own or the root's).
pub fn irq_path(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Option<String> {
    let be32 = |b: &[u8]| -> Vec<u32> {
        b.chunks_exact(4)
            .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    };
    let cells = be32(node.raw_property("interrupts")?.value);
    let parent = node
        .raw_property("interrupt-parent")
        .or_else(|| fdt.find_node("/")?.raw_property("interrupt-parent"))
        .map(|p| be32(p.value))?;
    let parent = *parent.first()?;
    let ic = fdt.all_nodes().map(|(_, n)| n).find(|n| {
        n.raw_property("phandle")
            .is_some_and(|p| be32(p.value).first() == Some(&parent))
    })?;
    let ncells = ic
        .raw_property("#interrupt-cells")
        .and_then(|p| be32(p.value).first().copied())? as usize;
    if ncells == 0 || cells.len() < ncells {
        return None;
    }
    let addr: Vec<String> = cells[..ncells].iter().map(u32::to_string).collect();
    Some(format!("/scheme/irq/phandle-{parent}/{}", addr.join(",")))
}

/// Resolve `cd-gpios = <&gpioN pin flags>` to the GPIO bank's registers.
pub fn cd_gpio(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Option<CdGpio> {
    let v = node.raw_property("cd-gpios")?.value;
    let cells: Vec<u32> = v
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let (&phandle, &pin) = (cells.first()?, cells.get(1)?);
    let flags = cells.get(2).copied().unwrap_or(0);
    let bank = fdt.all_nodes().map(|(_, n)| n).find(|n| {
        n.raw_property("phandle")
            .is_some_and(|p| p.value.len() >= 4 && u32::from_be_bytes([p.value[0], p.value[1], p.value[2], p.value[3]]) == phandle)
    })?;
    let (bank_base, _) = first_reg(&bank)?;
    Some(CdGpio {
        bank_base,
        pin,
        // GPIO_ACTIVE_LOW
        active_low: flags & 1 != 0,
    })
}
