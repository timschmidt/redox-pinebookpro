//! Device tree lookup, clocks, pin muxing and power sequencing of the SDIO
//! Wi-Fi module.
//!
//! The Pinebook Pro's AP6256 (BCM43456) sits on SDIO0 (`mmc@fe310000`,
//! `mmc-pwrseq` -> `mmc-pwrseq-simple` with `reset-gpios` = WL_REG_ON on
//! GPIO0_B2, active low, and the RK808 CLKOUT2 32 kHz clock, which
//! rk3399-powerd switches on).
//!
//! References: Linux drivers/mmc/core/pwrseq_simple.c,
//! drivers/clk/rockchip/clk-rk3399.c (clk_sdio: CLKSEL_CON15 mux [10:8],
//! div [6:0], gate CLKGATE_CON6 bit 0; hclk_sdio: CLKGATE_CON34 bit 4),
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
const CRU_CLKSEL_CON15: usize = 0x100 + 4 * 15;
const CRU_CLKGATE_CON6: usize = 0x300 + 4 * 6;
const CRU_CLKGATE_CON34: usize = 0x300 + 4 * 34;
const CRU_GPLL_CON0: usize = 0x80;
const CRU_SDIO_CON0: usize = 0x588;
const CRU_SDIO_CON1: usize = 0x58c;
const CLK_SDIO_MUX_GPLL: u32 = 1;
const CLK_SDIO_MUX_XIN24M: u32 = 5;
const XIN24M_HZ: u64 = 24_000_000;

const GRF_BASE: usize = 0xff77_0000;
const GRF_IOMUX: usize = 0xe000;
const PMUGRF_BASE: usize = 0xff32_0000;

const GPIO_SWPORTA_DR: usize = 0x00;
const GPIO_SWPORTA_DDR: usize = 0x04;
const GPIO_EXT_PORTA: usize = 0x50;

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

fn has_compatible(node: &DtNode<'_>, compatible: &str) -> bool {
    prop_bytes(node, "compatible").is_some_and(|v| {
        v.split(|&b| b == 0)
            .any(|s| !s.is_empty() && s == compatible.as_bytes())
    })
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

#[derive(Debug)]
pub struct WifiNode {
    pub name: String,
    pub reg: usize,
    pub size: usize,
    pub fifo_depth: usize,
    pub bus_width: u32,
    pub high_speed: bool,
    /// Kernel interrupt file of the controller interrupt.
    pub irq: Option<String>,
    pub pins: Vec<PinMux>,
    pub reset: Option<Gpio>,
    pub reset_pins: Vec<PinMux>,
    pub post_power_on_ms: u64,
}

/// Find the enabled RK3399 dw_mshc node that has an `mmc-pwrseq` (the SDIO
/// Wi-Fi slot).
pub fn find_wifi(fdt: &Fdt<'_>) -> Option<WifiNode> {
    let node = fdt
        .all_compatible(&["rockchip,rk3399-dw-mshc"])
        .filter(is_okay)
        .find(|n| n.raw_property("mmc-pwrseq").is_some())?;
    let (reg, size) = top_reg(&node)?;
    let mut wifi = WifiNode {
        name: format!("{}", node.name()),
        reg,
        size,
        fifo_depth: prop_u32(&node, "fifo-depth").map_or(0x100, |d| d as usize),
        bus_width: prop_u32(&node, "bus-width").unwrap_or(1),
        high_speed: node.raw_property("cap-sd-highspeed").is_some(),
        irq: irq_path(fdt, &node),
        pins: pinctrl_pins(fdt, &node),
        reset: None,
        reset_pins: Vec::new(),
        post_power_on_ms: 0,
    };
    let pwrseq = prop_u32(&node, "mmc-pwrseq").and_then(|ph| find_by_phandle(fdt, ph));
    if let Some(p) = pwrseq.filter(|p| has_compatible(p, "mmc-pwrseq-simple")) {
        let g = prop_u32s(&p, "reset-gpios");
        if g.len() >= 3 {
            if let Some((base, _)) = find_by_phandle(fdt, g[0]).and_then(|c| top_reg(&c)) {
                wifi.reset = Some(Gpio {
                    base,
                    pin: g[1],
                    active_low: g[2] & 1 != 0,
                });
            }
        }
        wifi.reset_pins = pinctrl_pins(fdt, &p);
        wifi.post_power_on_ms = u64::from(prop_u32(&p, "post-power-on-delay-ms").unwrap_or(0));
    }
    Some(wifi)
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

/// Read a CRU PLL's output rate (integer and fractional mode).
fn pll_rate(cru: &Mmio, off: usize) -> Option<u64> {
    let con0 = cru.r32(off);
    let con1 = cru.r32(off + 4);
    let con2 = cru.r32(off + 8);
    let con3 = cru.r32(off + 12);
    let fbdiv = u64::from(con0 & 0xfff);
    let refdiv = u64::from(con1 & 0x3f);
    let postdiv1 = u64::from((con1 >> 8) & 7);
    let postdiv2 = u64::from((con1 >> 12) & 7);
    match (con3 >> 8) & 3 {
        0 => Some(XIN24M_HZ),
        1 if con3 & 1 == 0 && fbdiv != 0 && refdiv != 0 && postdiv1 != 0 && postdiv2 != 0 => {
            let mut rate = XIN24M_HZ * fbdiv / refdiv;
            if (con3 >> 3) & 1 == 0 {
                rate += ((XIN24M_HZ * u64::from(con2 & 0xff_ffff)) / refdiv) >> 24;
            }
            Some(rate / postdiv1 / postdiv2)
        }
        _ => None,
    }
}

/// Set up `clk_sdio` for a card clock of at most `card_hz` (like Linux,
/// the controller input is twice the card clock and the controller divider
/// is bypassed), ungate it and its AHB clock, and set the drive/sample
/// phases Linux uses for default/high-speed timing (90 and 0 degrees).
/// Returns the CIU rate as the controller sees it, after the RK3288+
/// internal divide-by-two.
pub fn setup_clocks(card_hz: u64) -> Result<u64, String> {
    let cru = Mmio::map(CRU_BASE, 0x600, true)?;
    let before = cru.r32(CRU_CLKSEL_CON15);
    let want = 2 * card_hz;
    let gpll = pll_rate(&cru, CRU_GPLL_CON0).filter(|_| want > XIN24M_HZ);
    let (mux, div, rate) = match gpll {
        Some(gpll) => {
            let div = gpll.div_ceil(want).clamp(1, 128);
            (CLK_SDIO_MUX_GPLL, div, gpll / div)
        }
        None => (CLK_SDIO_MUX_XIN24M, 1, XIN24M_HZ),
    };
    cru.w32(
        CRU_CLKSEL_CON15,
        hiword_update(mux, 7, 8) | hiword_update(div as u32 - 1, 0x7f, 0),
    );
    cru.w32(CRU_CLKGATE_CON6, hiword_update(0, 1, 0));
    cru.w32(CRU_CLKGATE_CON34, hiword_update(0, 1, 4));
    // Phase registers: degrees / 90 in bits [2:1], no fine delay.
    cru.w32(CRU_SDIO_CON0, hiword_update(1, 0x7ff, 1));
    cru.w32(CRU_SDIO_CON1, hiword_update(0, 0x7ff, 1));
    info!(
        "clk_sdio: CLKSEL_CON15 {before:#010x} -> {:#010x} ({} / {div} = {rate} Hz), SDIO_CON0/1 {:#x}/{:#x}",
        cru.r32(CRU_CLKSEL_CON15),
        if mux == CLK_SDIO_MUX_GPLL { "GPLL" } else { "xin24m" },
        cru.r32(CRU_SDIO_CON0),
        cru.r32(CRU_SDIO_CON1),
    );
    Ok(rate / 2)
}

/// Drive a GPIO output to the given logical level.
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

/// mmc-pwrseq-simple: hold the module in reset, then release it and wait
/// the post-power-on delay. `off_ms` is how long it stays in reset, so a
/// module left running by an earlier instance restarts from scratch.
pub fn power_cycle(wifi: &WifiNode, off_ms: u64) -> Result<(), String> {
    let Some(reset) = wifi.reset.as_ref() else {
        warn!("no pwrseq reset GPIO; assuming the module is powered");
        return Ok(());
    };
    gpio_set(reset, true)?;
    sleep_ms(off_ms);
    gpio_set(reset, false)?;
    sleep_ms(wifi.post_power_on_ms.max(10));
    Ok(())
}
