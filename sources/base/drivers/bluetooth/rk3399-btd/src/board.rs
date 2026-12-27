//! Device tree lookup, clock, pin muxing and power sequencing of the
//! Bluetooth part of the AP6256 module.
//!
//! On the Pinebook Pro the BCM4345C5 is a `brcm,bcm4345c5` child of UART0
//! (`serial@ff180000`, `uart-has-rtscts`) with `shutdown-gpios` = BT_REG_ON
//! on GPIO0_B1, `device-wakeup-gpios` on GPIO2_D3, `host-wakeup-gpios` on
//! GPIO0_A4 and the RK808 CLKOUT2 32 kHz clock as its LPO (rk3399-powerd
//! switches that on).
//!
//! References: Linux drivers/bluetooth/hci_bcm.c (power sequencing),
//! drivers/clk/rockchip/clk-rk3399.c (clk_uart0: CLKSEL_CON33 mux [9:8],
//! 2 = xin24m; pclk_uart0: CLKGATE_CON22 bit 10),
//! drivers/pinctrl/pinctrl-rockchip.c (rk3399 iomux layout).

use log::{info, warn};

use crate::hw::{hiword_update, sleep_ms, Mmio};

type DtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);
pub type Fdt<'a> = fdt::Fdt<'a, DtParser<'a>>;
pub type DtNode<'a> = fdt::nodes::Node<'a, DtParser<'a>>;

const CRU_BASE: usize = 0xff76_0000;
const CRU_CLKSEL_CON33: usize = 0x100 + 4 * 33;
const CRU_CLKGATE_CON22: usize = 0x300 + 4 * 22;
/// UART input clock: xin24m, selected directly by the clk_uartN mux.
pub const UART_CLOCK_HZ: u32 = 24_000_000;

const GRF_BASE: usize = 0xff77_0000;
const GRF_IOMUX: usize = 0xe000;
const PMUGRF_BASE: usize = 0xff32_0000;

const GPIO_SWPORTA_DR: usize = 0x00;
const GPIO_SWPORTA_DDR: usize = 0x04;
const GPIO_EXT_PORTA: usize = 0x50;

/// UARTs whose clocks this driver knows how to set up (UART0-3 share the
/// CLKSEL_CON33..36 and CLKGATE_CON22 bit 10..13 layout).
const UART_BASES: [usize; 4] = [0xff18_0000, 0xff19_0000, 0xff1a_0000, 0xff1b_0000];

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

fn prop_u32s(node: &DtNode<'_>, name: &str) -> Vec<u32> {
    prop_bytes(node, name)
        .map(|v| {
            v.chunks_exact(4)
                .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        })
        .unwrap_or_default()
}

fn prop_u32(node: &DtNode<'_>, name: &str) -> Option<u32> {
    prop_u32s(node, name).first().copied()
}

fn is_okay(node: &DtNode<'_>) -> bool {
    match prop_bytes(node, "status") {
        None => true,
        Some(v) => {
            let s = v.split(|&b| b == 0).next().unwrap_or(&[]);
            s == b"okay" || s == b"ok"
        }
    }
}

fn compatibles<'a>(node: &DtNode<'a>) -> Vec<&'a str> {
    prop_bytes(node, "compatible")
        .map(|v| {
            v.split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .filter_map(|s| core::str::from_utf8(s).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// First `reg` address of a top-level node (`#address-cells` = 2).
fn top_reg(node: &DtNode<'_>) -> Option<(usize, usize)> {
    let c = prop_u32s(node, "reg");
    match c.len() {
        2 => Some((c[0] as usize, c[1] as usize)),
        n if n >= 4 => Some((
            ((u64::from(c[0]) << 32) | u64::from(c[1])) as usize,
            ((u64::from(c[2]) << 32) | u64::from(c[3])) as usize,
        )),
        _ => None,
    }
}

fn find_by_phandle<'a>(fdt: &Fdt<'a>, phandle: u32) -> Option<DtNode<'a>> {
    fdt.all_nodes()
        .map(|(_depth, n)| n)
        .find(|n| prop_u32(n, "phandle") == Some(phandle))
}

/// `/scheme/irq/phandle-<controller>/<cells>` for a node's first
/// interrupt (the interrupt parent may be inherited from the root).
fn irq_path(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Option<String> {
    let cells = prop_u32s(node, "interrupts");
    let parent = prop_u32(node, "interrupt-parent").or_else(|| {
        fdt.find_node("/")
            .and_then(|r| prop_u32(&r, "interrupt-parent"))
    })?;
    let ncells = prop_u32(&find_by_phandle(fdt, parent)?, "#interrupt-cells")? as usize;
    if ncells == 0 || cells.len() < ncells {
        return None;
    }
    let addr: Vec<String> = cells[..ncells].iter().map(u32::to_string).collect();
    Some(format!("/scheme/irq/phandle-{parent}/{}", addr.join(",")))
}

#[derive(Clone, Copy, Debug)]
pub struct PinMux {
    pub bank: u32,
    pub pin: u32,
    pub func: u32,
}

/// `rockchip,pins` entries of all groups in a `pinctrl-0` list.
fn pinctrl_pins(fdt: &Fdt<'_>, node: &DtNode<'_>) -> Vec<PinMux> {
    let mut out = Vec::new();
    for ph in prop_u32s(node, "pinctrl-0") {
        let Some(group) = find_by_phandle(fdt, ph) else {
            continue;
        };
        for q in prop_u32s(&group, "rockchip,pins").chunks_exact(4) {
            out.push(PinMux {
                bank: q[0],
                pin: q[1],
                func: q[2],
            });
        }
    }
    out
}

#[derive(Clone, Copy, Debug)]
pub struct Gpio {
    pub base: usize,
    pub pin: u32,
    pub active_low: bool,
}

fn gpio_prop(fdt: &Fdt<'_>, node: &DtNode<'_>, name: &str) -> Option<Gpio> {
    let g = prop_u32s(node, name);
    if g.len() < 3 {
        return None;
    }
    let (base, _) = find_by_phandle(fdt, g[0]).and_then(|c| top_reg(&c))?;
    Some(Gpio {
        base,
        pin: g[1],
        active_low: g[2] & 1 != 0,
    })
}

#[derive(Debug)]
pub struct BtNode {
    pub compatible: String,
    /// UART register base and size.
    pub uart: usize,
    pub uart_size: usize,
    /// Index of the UART (0..=3) for the clock setup.
    pub uart_index: usize,
    /// Kernel interrupt file of the UART interrupt.
    pub irq: Option<String>,
    pub max_speed: u32,
    pub pins: Vec<PinMux>,
    pub shutdown: Option<Gpio>,
    pub device_wakeup: Option<Gpio>,
    pub host_wakeup: Option<Gpio>,
}

/// Find an enabled Broadcom Bluetooth node on a Rockchip UART.
pub fn find_bt(fdt: &Fdt<'_>) -> Option<BtNode> {
    for (_depth, node) in fdt.all_nodes() {
        let compat = compatibles(&node);
        let Some(compatible) = compat
            .iter()
            .find(|c| c.starts_with("brcm,bcm43") || c.starts_with("brcm,bcm20"))
        else {
            continue;
        };
        let Some(uart) = node.parent() else {
            continue;
        };
        if !is_okay(&node) || !is_okay(&uart) {
            continue;
        }
        if !compatibles(&uart).contains(&"snps,dw-apb-uart") {
            warn!("{compatible} is not on a DesignWare UART");
            continue;
        }
        let (reg, size) = top_reg(&uart)?;
        let Some(uart_index) = UART_BASES.iter().position(|&b| b == reg) else {
            warn!("{compatible}: unsupported UART at {reg:#x}");
            continue;
        };
        if prop_u32(&uart, "reg-shift").unwrap_or(0) != 2 {
            warn!("{compatible}: UART reg-shift is not 2");
            continue;
        }
        let mut pins = pinctrl_pins(fdt, &uart);
        pins.extend(pinctrl_pins(fdt, &node));
        return Some(BtNode {
            compatible: compatible.to_string(),
            uart: reg,
            uart_size: size,
            uart_index,
            irq: irq_path(fdt, &uart),
            max_speed: prop_u32(&node, "max-speed").unwrap_or(115_200),
            pins,
            shutdown: gpio_prop(fdt, &node, "shutdown-gpios"),
            device_wakeup: gpio_prop(fdt, &node, "device-wakeup-gpios"),
            host_wakeup: gpio_prop(fdt, &node, "host-wakeup-gpios"),
        });
    }
    None
}

/// Set iomux functions (2 bits per pin, hiword masked).
pub fn apply_pinmux(pins: &[PinMux]) -> Result<(), String> {
    let grf = Mmio::map(GRF_BASE + GRF_IOMUX, 0x40, true)?;
    let pmugrf = Mmio::map(PMUGRF_BASE, 0x20, true)?;
    for p in pins {
        if p.pin >= 32 || p.func > 3 {
            warn!("pinmux: unsupported {p:?}");
            continue;
        }
        let group = (p.pin / 8) as usize * 4;
        let (regs, off) = match p.bank {
            0 | 1 => (&pmugrf, p.bank as usize * 0x10 + group),
            2..=4 => (&grf, (p.bank as usize - 2) * 0x10 + group),
            _ => continue,
        };
        let shift = (p.pin % 8) * 2;
        let before = regs.r32(off);
        if (before >> shift) & 3 != p.func {
            regs.w32(off, hiword_update(p.func, 3, shift));
            info!(
                "pinmux: GPIO{}_{}{} -> function {} ({before:#010x} -> {:#010x})",
                p.bank,
                ['A', 'B', 'C', 'D'][(p.pin / 8) as usize % 4],
                p.pin % 8,
                p.func,
                regs.r32(off)
            );
        }
    }
    Ok(())
}

/// Clock the UART from xin24m (1.5 Mbaud with divisor 1) and ungate its
/// APB clock.
pub fn setup_uart_clock(index: usize) -> Result<(), String> {
    let cru = Mmio::map(CRU_BASE, 0x400, true)?;
    let sel = CRU_CLKSEL_CON33 + 4 * index;
    let before = cru.r32(sel);
    cru.w32(sel, hiword_update(2, 3, 8));
    cru.w32(CRU_CLKGATE_CON22, hiword_update(0, 1, 10 + index as u32));
    info!(
        "clk_uart{index}: CLKSEL_CON{} {before:#010x} -> {:#010x} (xin24m)",
        33 + index,
        cru.r32(sel)
    );
    Ok(())
}

/// Drive a GPIO output to the given logical level.
///
/// The bank's data register is shared with other drivers (GPIO0 also holds
/// the Wi-Fi WL_REG_ON), so this only runs at startup, after rk3399-wifid.
pub fn gpio_set(g: &Gpio, asserted: bool) -> Result<(), String> {
    let regs = Mmio::map(g.base, 0x100, true)?;
    let bit = 1u32 << g.pin;
    let high = asserted != g.active_low;
    let dr = regs.r32(GPIO_SWPORTA_DR);
    regs.w32(GPIO_SWPORTA_DR, if high { dr | bit } else { dr & !bit });
    let ddr = regs.r32(GPIO_SWPORTA_DDR);
    regs.w32(GPIO_SWPORTA_DDR, ddr | bit);
    info!(
        "gpio {:#x}.{}: {} (level {}, pin reads {})",
        g.base,
        g.pin,
        if asserted { "asserted" } else { "deasserted" },
        u8::from(high),
        (regs.r32(GPIO_EXT_PORTA) >> g.pin) & 1
    );
    Ok(())
}

/// Read a GPIO input's logical level.
pub fn gpio_get(g: &Gpio) -> Result<bool, String> {
    let regs = Mmio::map(g.base, 0x100, false)?;
    let high = (regs.r32(GPIO_EXT_PORTA) >> g.pin) & 1 != 0;
    Ok(high != g.active_low)
}

/// hci_bcm power sequence: BT_REG_ON off, then on with the device kept
/// awake, and give the controller time to boot its ROM.
pub fn power_cycle(bt: &BtNode, off_ms: u64) -> Result<(), String> {
    if let Some(wake) = bt.device_wakeup.as_ref() {
        gpio_set(wake, true)?;
    }
    let Some(shutdown) = bt.shutdown.as_ref() else {
        warn!("no shutdown GPIO; assuming the controller is powered");
        return Ok(());
    };
    gpio_set(shutdown, false)?;
    sleep_ms(off_ms);
    gpio_set(shutdown, true)?;
    sleep_ms(100);
    Ok(())
}

/// Switch the controller off (BT_REG_ON low).
pub fn power_off(bt: &BtNode) -> Result<(), String> {
    match bt.shutdown.as_ref() {
        Some(shutdown) => gpio_set(shutdown, false),
        None => Ok(()),
    }
}
