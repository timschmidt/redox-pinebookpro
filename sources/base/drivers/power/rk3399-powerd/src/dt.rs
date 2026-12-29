//! Device tree lookups.
//!
//! Only raw property accessors are used: the fdt crate's `Node::reg()` and
//! `Node::parent()` can panic on some nodes of the RK3399 device trees, and
//! the children of I2C buses have `#size-cells = 0`, which `reg()` would have
//! to interpret through the parent node.

use log::warn;

type DtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);
pub type Fdt<'a> = fdt::Fdt<'a, DtParser<'a>>;
pub type DtNode<'a> = fdt::nodes::Node<'a, DtParser<'a>>;

/// RK3399 GPIO bank base addresses (rk3399.dtsi), indexed by bank number.
pub const RK3399_GPIO_BASES: [usize; 5] = [
    0xff72_0000,
    0xff73_0000,
    0xff78_0000,
    0xff78_8000,
    0xff79_0000,
];

pub fn read_dtb() -> Option<Vec<u8>> {
    match std::fs::read("/scheme/kernel.dtb") {
        Ok(data) if !data.is_empty() => Some(data),
        Ok(_) => None,
        Err(err) => {
            warn!("cannot read /scheme/kernel.dtb: {err}");
            None
        }
    }
}

fn prop_bytes<'a>(node: &DtNode<'a>, name: &str) -> Option<&'a [u8]> {
    node.raw_property(name).map(|p| p.value)
}

pub fn prop_u32s(node: &DtNode<'_>, name: &str) -> Vec<u32> {
    prop_bytes(node, name)
        .map(|v| {
            v.chunks_exact(4)
                .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        })
        .unwrap_or_default()
}

pub fn prop_u32(node: &DtNode<'_>, name: &str) -> Option<u32> {
    prop_u32s(node, name).first().copied()
}

pub fn has_compatible(node: &DtNode<'_>, compatible: &[&str]) -> bool {
    prop_bytes(node, "compatible").is_some_and(|v| {
        v.split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .any(|s| compatible.iter().any(|c| c.as_bytes() == s))
    })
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

pub fn node_name(node: &DtNode<'_>) -> String {
    format!("{}", node.name())
}

/// First address of a top-level RK3399 node (`#address-cells` is 2 at the
/// root, 1 in some trees); parsed from the raw `reg` bytes.
fn top_level_reg_addr(node: &DtNode<'_>) -> Option<usize> {
    let cells = prop_u32s(node, "reg");
    match cells.len() {
        // <addr-hi addr-lo size-hi size-lo>
        4 => Some(((u64::from(cells[0]) << 32) | u64::from(cells[1])) as usize),
        // <addr size>
        2 => Some(cells[0] as usize),
        n if n >= 4 && n.is_multiple_of(4) => {
            Some(((u64::from(cells[0]) << 32) | u64::from(cells[1])) as usize)
        }
        _ => None,
    }
}

pub fn find_by_phandle<'a>(fdt: &Fdt<'a>, phandle: u32) -> Option<DtNode<'a>> {
    fdt.all_nodes().map(|(_depth, n)| n).find(|n| {
        prop_u32(n, "phandle") == Some(phandle) || prop_u32(n, "linux,phandle") == Some(phandle)
    })
}

/// One `rockchip,pins` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinMux {
    pub bank: u32,
    pub pin: u32,
    pub func: u32,
}

/// An enabled-or-not rk3x I2C controller node.
#[derive(Clone, Debug)]
pub struct I2cBus {
    pub name: String,
    pub base: usize,
    pub okay: bool,
    pub bus_hz: Option<u32>,
    pub rise_ns: Option<u32>,
    pub fall_ns: Option<u32>,
    /// Pin muxing from `pinctrl-0`; `None` if it could not be resolved.
    pub pins: Option<Vec<PinMux>>,
}

/// A device on an I2C bus.
#[derive(Clone, Debug)]
pub struct I2cDevice {
    pub bus: I2cBus,
    pub addr: u8,
    pub okay: bool,
}

fn resolve_pinctrl(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Option<Vec<PinMux>> {
    let phandles = prop_u32s(node, "pinctrl-0");
    if phandles.is_empty() {
        return None;
    }
    let mut pins = Vec::new();
    for ph in phandles {
        let cfg = find_by_phandle(fdt, ph)?;
        let quads = prop_u32s(&cfg, "rockchip,pins");
        if quads.is_empty() || !quads.len().is_multiple_of(4) {
            return None;
        }
        for q in quads.chunks_exact(4) {
            pins.push(PinMux {
                bank: q[0],
                pin: q[1],
                func: q[2],
            });
        }
    }
    Some(pins)
}

fn i2c_bus(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Option<I2cBus> {
    Some(I2cBus {
        name: node_name(node),
        base: top_level_reg_addr(node)?,
        okay: is_okay(node),
        bus_hz: prop_u32(node, "clock-frequency"),
        rise_ns: prop_u32(node, "i2c-scl-rising-time-ns"),
        fall_ns: prop_u32(node, "i2c-scl-falling-time-ns"),
        pins: resolve_pinctrl(fdt, node),
    })
}

/// Look up an rk3x I2C controller node by its register base.
pub fn find_i2c_bus(fdt: &Fdt<'_>, base: usize) -> Option<I2cBus> {
    fdt.all_compatible(&["rockchip,rk3399-i2c"])
        .filter_map(|n| i2c_bus(fdt, &n))
        .find(|b| b.base == base)
}

/// Find the first device with one of the given compatibles that is a child
/// of an rk3x I2C controller.
pub fn find_i2c_device(fdt: &Fdt<'_>, compatible: &[&str]) -> Option<I2cDevice> {
    for bus_node in fdt.all_compatible(&["rockchip,rk3399-i2c"]) {
        for child in bus_node.children().iter() {
            if !has_compatible(&child, compatible) {
                continue;
            }
            let Some(addr) = prop_u32(&child, "reg") else {
                warn!("I2C device {} has no reg", node_name(&child));
                continue;
            };
            let Some(bus) = i2c_bus(fdt, &bus_node) else {
                warn!("I2C bus {} has no usable reg", node_name(&bus_node));
                continue;
            };
            if addr > 0x7f {
                warn!(
                    "I2C device {} has a 10-bit address {addr:#x}",
                    node_name(&child)
                );
                continue;
            }
            return Some(I2cDevice {
                bus,
                addr: addr as u8,
                okay: is_okay(&child),
            });
        }
    }
    None
}

/// Resolve one unambiguous port on the controller we actually drive.
fn typec_connector<'a>(
    fdt: &Fdt<'a>, base: usize, addr: u8,
) -> Option<(DtNode<'a>, DtNode<'a>)> {
    let mut buses = fdt
        .all_compatible(&["rockchip,rk3399-i2c"])
        .filter(|n| is_okay(n) && top_level_reg_addr(n) == Some(base));
    let bus = buses.next()?;
    let devices = bus.children();
    let mut controllers = devices.iter().filter(|n| {
        is_okay(n)
            && has_compatible(n, &["fcs,fusb302"])
            && prop_bytes(n, "reg") == Some(&u32::from(addr).to_be_bytes())
    });
    let controller = controllers.next()?;
    let children = controller.children();
    let mut ports = children.iter().filter(|n| is_okay(n) && has_compatible(n, &["usb-c-connector"]));
    let connector = ports.next()?;
    if buses.next().is_some()
        || controllers.next().is_some()
        || ports.next().is_some()
        || prop_bytes(&connector, "pd-disable").is_some()
    {
        return None;
    }
    Some((controller, connector))
}

fn single_cell(node: &DtNode<'_>, name: &str) -> Option<u32> {
    Some(u32::from_be_bytes(prop_bytes(node, name)?.try_into().ok()?))
}

/// Single sink PDO and operating power of the connector on this FUSB302.
pub fn typec_sink(fdt: &Fdt<'_>, base: usize, addr: u8) -> Option<(u32, u32)> {
    let (_, connector) = typec_connector(fdt, base, addr)?;
    if !matches!(prop_bytes(&connector, "power-role")?, b"dual\0" | b"sink\0") {
        return None;
    }
    Some((single_cell(&connector, "sink-pdos")?, single_cell(&connector, "op-sink-microwatt")?))
}

/// Only the Pinebook Pro's fixed 5 V rail on GPIO1_A3 can be switched
/// by this driver. The policy must also validate the returned source PDO.
pub fn typec_source(fdt: &Fdt<'_>, base: usize, addr: u8) -> Option<u32> {
    let (controller, connector) = typec_connector(fdt, base, addr)?;
    if !matches!(prop_bytes(&connector, "power-role")?, b"dual\0" | b"source\0")
        || !matches!(prop_bytes(&connector, "data-role")?, b"dual\0" | b"host\0")
    {
        return None;
    }
    let rail = find_by_phandle(fdt, single_cell(&controller, "vbus-supply")?)?;
    if !is_okay(&rail)
        || !has_compatible(&rail, &["regulator-fixed"])
        || !prop_bytes(&rail, "enable-active-high")?.is_empty()
        || prop_bytes(&rail, "regulator-always-on").is_some()
        || single_cell(&rail, "regulator-min-microvolt")? != 5_000_000
        || single_cell(&rail, "regulator-max-microvolt")? != 5_000_000
        || prop_bytes(&rail, "gpio")?.len() != 12
    {
        return None;
    }
    let spec = prop_u32s(&rail, "gpio");
    let bank = find_by_phandle(fdt, spec[0])?;
    if spec[1..] != [3, 0]
        || !is_okay(&bank)
        || !has_compatible(&bank, &["rockchip,gpio-bank"])
        || prop_bytes(&bank, "gpio-controller").is_none()
        || single_cell(&bank, "#gpio-cells")? != 2
        || top_level_reg_addr(&bank) != Some(RK3399_GPIO_BASES[1])
    {
        return None;
    }
    single_cell(&connector, "source-pdos")
}

/// Use the battery linked to this gauge, not another battery in the tree.
pub fn battery_max_design_uv(fdt: &Fdt<'_>, base: usize, addr: u8) -> Option<u32> {
    let bus = fdt
        .all_compatible(&["rockchip,rk3399-i2c"])
        .find(|n| is_okay(n) && top_level_reg_addr(n) == Some(base))?;
    let gauge = bus.children().iter().find(|n| {
        is_okay(n)
            && has_compatible(n, &["cellwise,cw2015"])
            && prop_u32(n, "reg") == Some(u32::from(addr))
    })?;
    let phandle = prop_u32(&gauge, "monitored-battery")?;
    let battery = find_by_phandle(fdt, phandle)?;
    if !is_okay(&battery) || !has_compatible(&battery, &["simple-battery"]) {
        return None;
    }
    prop_u32(&battery, "voltage-max-design-microvolt").filter(|&uv| uv > 0)
}

/// A GPIO line.
#[derive(Clone, Copy, Debug)]
pub struct GpioLine {
    pub bank: usize,
    pub base: usize,
    pub pin: u32,
    pub active_low: bool,
}

/// The `gpio-charger` (DC-in detect) line, if described.
pub fn find_dc_charger(fdt: &Fdt<'_>) -> Option<GpioLine> {
    let node = fdt.all_compatible(&["gpio-charger"]).find(is_okay)?;
    let mut spec = prop_u32s(&node, "gpios");
    if spec.is_empty() {
        spec = prop_u32s(&node, "charger-detect-gpios");
    }
    if spec.len() < 3 {
        warn!(
            "gpio-charger {}: unsupported gpios property {spec:?}",
            node_name(&node)
        );
        return None;
    }
    gpio_line(fdt, &spec)
}

/// Resolve a `<&gpioN pin flags>` specifier to an RK3399 GPIO line.
fn gpio_line(fdt: &Fdt<'_>, spec: &[u32]) -> Option<GpioLine> {
    if spec.len() < 3 || spec[1] >= 32 {
        return None;
    }
    let ctrl = find_by_phandle(fdt, spec[0])?;
    let base = top_level_reg_addr(&ctrl)?;
    let bank = RK3399_GPIO_BASES.iter().position(|&b| b == base)?;
    Some(GpioLine {
        bank,
        base,
        pin: spec[1],
        // GPIO_ACTIVE_LOW = 1
        active_low: spec[2] & 1 != 0,
    })
}

/// Linux input event types used by `gpio-keys`.
pub const EV_KEY: u32 = 1;
pub const EV_SW: u32 = 5;

/// One key or switch of a `gpio-keys` node.
#[derive(Clone, Debug)]
pub struct GpioKey {
    pub label: String,
    pub line: GpioLine,
    /// `linux,input-type` (EV_KEY unless given) and `linux,code`.
    pub input_type: u32,
    pub code: u32,
    /// Pin muxing of the parent `gpio-keys` node.
    pub pins: Option<Vec<PinMux>>,
}

/// All keys and switches of the enabled `gpio-keys` nodes.
pub fn find_gpio_keys(fdt: &Fdt<'_>) -> Vec<GpioKey> {
    let mut keys = Vec::new();
    for node in fdt.all_compatible(&["gpio-keys"]).filter(is_okay) {
        let pins = resolve_pinctrl(fdt, &node);
        for child in node.children().iter() {
            let Some(code) = prop_u32(&child, "linux,code") else { continue };
            let label = prop_bytes(&child, "label")
                .map(|b| String::from_utf8_lossy(b).trim_end_matches('\0').to_string())
                .unwrap_or_else(|| node_name(&child));
            let Some(line) = gpio_line(fdt, &prop_u32s(&child, "gpios")) else {
                warn!("gpio-keys {label}: unsupported gpios property");
                continue;
            };
            keys.push(GpioKey {
                label,
                line,
                input_type: prop_u32(&child, "linux,input-type").unwrap_or(EV_KEY),
                code,
                pins: pins.clone(),
            });
        }
    }
    keys
}

/// Register base of the first enabled top-level node with the compatible.
pub fn find_reg_by_compatible(fdt: &Fdt<'_>, compatible: &str) -> Option<usize> {
    fdt.all_compatible(&[compatible])
        .filter(is_okay)
        .find_map(|n| top_level_reg_addr(&n))
}

/// IRQ scheme path for a GPIO bank and, for a direct GIC connection,
/// the shared interrupt ID the kernel can observe in light sleep.
pub fn gpio_bank_irq(fdt: &Fdt<'_>, base: usize) -> Option<(String, Option<u32>)> {
    let node = fdt.all_compatible(&["rockchip,gpio-bank"]).filter(is_okay).find(|n| {
        let reg = prop_u32s(n, "reg");
        reg.len() >= 2 && ((u64::from(reg[0]) << 32) | u64::from(reg[1])) == base as u64
    })?;
    let cells = prop_u32s(&node, "interrupts");
    let parent = prop_u32(&node, "interrupt-parent")
        .or_else(|| fdt.find_node("/").and_then(|r| prop_u32(&r, "interrupt-parent")))?;
    let controller = find_by_phandle(fdt, parent)?;
    let ncells = prop_u32(&controller, "#interrupt-cells")? as usize;
    if !is_okay(&controller) || ncells == 0 || cells.len() < ncells {
        return None;
    }
    let spi = if has_compatible(&controller, &["arm,gic-v3", "arm,gic-400", "arm,cortex-a15-gic"])
        && matches!(ncells, 3 | 4) && cells[0] == 0 && cells[1] < 988
    {
        Some(32 + cells[1])
    } else {
        None
    };
    let addr: Vec<String> = cells[..ncells].iter().map(u32::to_string).collect();
    Some((format!("/scheme/irq/phandle-{parent}/{}", addr.join(",")), spi))
}

/// Does the root node carry one of the given compatibles?
pub fn machine_is(fdt: &Fdt<'_>, compatible: &[&str]) -> bool {
    fdt.find_node("/")
        .is_some_and(|root| has_compatible(&root, compatible))
}

/// An RK808 LDO the device tree marks `regulator-always-on`.
#[derive(Clone, Debug)]
pub struct AlwaysOnLdo {
    /// LDO number 1-8 (or switch number 1-2).
    pub num: u8,
    pub name: String,
    /// The voltage, if the node fixes it (min == max).
    pub microvolts: Option<u32>,
}

/// The always-on LDOs of the first RK808 (`regulators/LDO_REGn` nodes).
pub fn rk808_always_on_ldos(fdt: &Fdt<'_>, compatible: &[&str]) -> Vec<AlwaysOnLdo> {
    rk808_always_on(fdt, compatible, "LDO_REG", 8)
}

/// The always-on load switches of the first RK808 (`SWITCH_REGn`, 1-2).
pub fn rk808_always_on_switches(fdt: &Fdt<'_>, compatible: &[&str]) -> Vec<AlwaysOnLdo> {
    rk808_always_on(fdt, compatible, "SWITCH_REG", 2)
}

fn rk808_always_on(fdt: &Fdt<'_>, compatible: &[&str], prefix: &str, max: u8) -> Vec<AlwaysOnLdo> {
    let mut out = Vec::new();
    let Some(pmic) = fdt.all_compatible(compatible).next() else {
        return out;
    };
    for regulators in pmic.children().iter() {
        if node_name(&regulators) != "regulators" {
            continue;
        }
        for reg in regulators.children().iter() {
            let node = node_name(&reg);
            let Some(num) = node
                .strip_prefix(prefix)
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| (1..=max).contains(n))
            else {
                continue;
            };
            if reg.raw_property("regulator-always-on").is_none() {
                continue;
            }
            let name = prop_bytes(&reg, "regulator-name")
                .and_then(|v| v.split(|&b| b == 0).next())
                .map(|v| String::from_utf8_lossy(v).into_owned())
                .unwrap_or_else(|| node.clone());
            let min = prop_u32(&reg, "regulator-min-microvolt");
            let max = prop_u32(&reg, "regulator-max-microvolt");
            out.push(AlwaysOnLdo {
                num,
                name,
                microvolts: min.filter(|_| min == max),
            });
        }
    }
    out
}

/// Names of the enabled nodes whose `clocks` list uses output `index` of the
/// first RK808 (index 1 is CLKOUT2, the 32 kHz clock of the Wi-Fi/Bluetooth
/// module on the Pinebook Pro).
pub fn rk808_clock_consumers(fdt: &Fdt<'_>, compatible: &[&str], index: u32) -> Vec<String> {
    let mut out = Vec::new();
    let Some(pmic) = fdt.all_compatible(compatible).next() else {
        return out;
    };
    let Some(pmic_phandle) = prop_u32(&pmic, "phandle") else {
        return out;
    };
    // #clock-cells of each provider, looked up once per phandle.
    let mut clock_cells = std::collections::BTreeMap::new();
    for (_depth, node) in fdt.all_nodes() {
        if !is_okay(&node) {
            continue;
        }
        let cells = prop_u32s(&node, "clocks");
        let mut i = 0;
        while i < cells.len() {
            let phandle = cells[i];
            let n = *clock_cells.entry(phandle).or_insert_with(|| {
                find_by_phandle(fdt, phandle).and_then(|p| prop_u32(&p, "#clock-cells"))
            });
            let Some(n) = n else {
                // Unknown provider: the rest of the list can't be parsed.
                break;
            };
            if phandle == pmic_phandle && n == 1 && cells.get(i + 1) == Some(&index) {
                out.push(node_name(&node));
                break;
            }
            i += 1 + n as usize;
        }
    }
    out
}

/// The power scheme pulses three resets and borrows the clock tree, so
/// require the enabled Pinebook Pro wiring, including provider phandles.
/// In particular, a disabled controller in a generic DT is not consent
/// to probe the APB window.
pub fn pinebook_dptx(fdt: &Fdt<'_>) -> bool {
    fn wiring(fdt: &Fdt<'_>) -> Option<bool> {
        let node = |path: &str| fdt.find_node(path).filter(is_okay);
        let phandle = |path: &str| prop_u32(&node(path)?, "phandle").filter(|p| *p != 0);
        let dp = node("/dp@fec00000")?;
        let cru = phandle("/clock-controller@ff760000")?;
        let grf = phandle("/syscon@ff770000")?;
        let domain = phandle("/power-management@ff310000/power-controller")?;
        let phy = phandle("/phy@ff7c0000/dp-port")?;
        Some(machine_is(fdt, &["pine64,pinebook-pro"])
            && machine_is(fdt, &["rockchip,rk3399"])
            && has_compatible(&dp, &["rockchip,rk3399-cdn-dp"])
            && prop_u32s(&dp, "reg") == [0, 0xfec00000, 0, 0x100000]
            && find_reg_by_compatible(fdt, "rockchip,rk3399-cru") == Some(0xff760000)
            && find_reg_by_compatible(fdt, "rockchip,rk3399-grf") == Some(0xff770000)
            && find_reg_by_compatible(fdt, "rockchip,rk3399-pmu") == Some(0xff310000)
            && prop_u32s(&node("/phy@ff7c0000")?, "reg") == [0, 0xff7c0000, 0, 0x40000]
            && prop_u32(&dp, "phys") == Some(phy)
            && prop_u32s(&dp, "rockchip,grf") == [grf]
            && prop_u32s(&dp, "power-domains") == [domain, 21]
            && prop_u32s(&dp, "clocks") == [cru, 114, cru, 373, cru, 161, cru, 367]
            && prop_u32s(&dp, "assigned-clocks").starts_with(&[cru, 114])
            && prop_u32(&dp, "assigned-clock-rates") == Some(100_000_000)
            && prop_u32s(&dp, "resets") == [cru, 259, cru, 328, cru, 330, cru, 253])
    }
    wiring(fdt).unwrap_or(false)
}
