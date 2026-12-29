//! `rk3399-spinord`: the SPI NOR flash of RK3399 boards (on the Pinebook
//! Pro a 16 MiB GigaDevice GD25Q128 on SPI1, where U-Boot can live: the
//! boot ROM tries SPI flash before the eMMC and SD card).
//!
//! Finds a `jedec,spi-nor` child of a `rockchip,rk3399-spi` controller in
//! the device tree, sets up its clock (SPI1: clk_spi1 from GPLL, about
//! 100 MHz) and pins, and serves `/scheme/spinor` (see `scheme.rs`).
//!
//! `rk3399-spinord --probe` prints the flash's identity and exits.
//!
//! References: Linux drivers/clk/rockchip/clk-rk3399.c (clk_spi1:
//! CLKSEL_CON59 [15] GPLL, [14:8] divider, gate CLKGATE_CON9 bit 13;
//! pclk_spi1: CLKGATE_CON23 bit 11), rk3399.dtsi (spi1 pins GPIO1_A7,
//! B0-B2, function 2; PMUGRF iomux).

mod hw;
mod nor;
mod scheme;
mod spi;

use std::process;

use log::{error, info, warn};
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::Blocking;

use crate::hw::{hiword_update, Mmio};

type DtParser<'a> = (fdt::parsing::unaligned::UnalignedParser<'a>, fdt::parsing::Panic);
type Fdt<'a> = fdt::Fdt<'a, DtParser<'a>>;
type DtNode<'a> = fdt::nodes::Node<'a, DtParser<'a>>;

const SPI1_BASE: usize = 0xff1d_0000;
const CRU_BASE: usize = 0xff76_0000;
const CRU_GPLL_CON0: usize = 0x80;
const CRU_CLKSEL_CON59: usize = 0x100 + 4 * 59;
const CRU_CLKGATE_CON9: usize = 0x300 + 4 * 9;
const CRU_CLKGATE_CON23: usize = 0x300 + 4 * 23;
const PMUGRF_BASE: usize = 0xff32_0000;
const PMUGRF_GPIO1A_IOMUX: usize = 0x10;
const PMUGRF_GPIO1B_IOMUX: usize = 0x14;
/// clk_spi1 target rate.
const SPI_CLOCK_HZ: u64 = 100_000_000;
/// Bus clock when the device tree gives none.
const DEFAULT_MAX_HZ: u32 = 10_000_000;

struct FlashNode {
    base: usize,
    cs: u8,
    max_hz: u32,
}

fn prop_u32s(node: &DtNode<'_>, name: &str) -> Vec<u32> {
    node.raw_property(name)
        .map(|p| p.value.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect())
        .unwrap_or_default()
}

fn compatibles<'a>(node: &DtNode<'a>) -> Vec<&'a str> {
    node.raw_property("compatible")
        .map(|p| p.value.split(|&b| b == 0).filter(|s| !s.is_empty()).filter_map(|s| std::str::from_utf8(s).ok()).collect())
        .unwrap_or_default()
}

fn is_okay(node: &DtNode<'_>) -> bool {
    match node.raw_property("status") {
        None => true,
        Some(p) => {
            let s = p.value.split(|&b| b == 0).next().unwrap_or(&[]);
            s == b"okay" || s == b"ok"
        }
    }
}

fn find_flash() -> Result<FlashNode, String> {
    let dtb = std::fs::read("/scheme/kernel.dtb").map_err(|err| format!("no device tree: {err}"))?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("bad device tree: {err:?}"))?;
    for (_depth, node) in fdt.all_nodes() {
        if !compatibles(&node).contains(&"jedec,spi-nor") || !is_okay(&node) {
            continue;
        }
        let Some(ctrl) = node.parent() else { continue };
        if !compatibles(&ctrl).iter().any(|c| *c == "rockchip,rk3399-spi" || *c == "rockchip,rk3066-spi") || !is_okay(&ctrl) {
            continue;
        }
        let reg = prop_u32s(&ctrl, "reg");
        let base = match reg.len() {
            n if n >= 4 => ((u64::from(reg[0]) << 32) | u64::from(reg[1])) as usize,
            2 => reg[0] as usize,
            _ => continue,
        };
        let cs = prop_u32s(&node, "reg").first().copied().unwrap_or(0);
        if cs != 0 {
            warn!("flash on chip select {cs}: unsupported");
            continue;
        }
        let max_hz = prop_u32s(&node, "spi-max-frequency").first().copied().unwrap_or(DEFAULT_MAX_HZ);
        return Ok(FlashNode { base, cs: cs as u8, max_hz });
    }
    Err("no SPI NOR flash on a Rockchip SPI controller in the device tree".into())
}

fn gpll_hz(cru: &Mmio) -> u64 {
    let con0 = cru.r32(CRU_GPLL_CON0);
    let con1 = cru.r32(CRU_GPLL_CON0 + 4);
    let fbdiv = u64::from(con0 & 0xfff);
    let refdiv = u64::from(con1 & 0x3f).max(1);
    let post1 = u64::from((con1 >> 8) & 7).max(1);
    let post2 = u64::from((con1 >> 12) & 7).max(1);
    24_000_000 * fbdiv / refdiv / post1 / post2
}

/// Clock and pins for SPI1; returns the controller's input clock.
fn setup_spi1() -> Result<u32, String> {
    let cru = Mmio::map(CRU_BASE, 0x400, true)?;
    let gpll = gpll_hz(&cru);
    if gpll < SPI_CLOCK_HZ {
        return Err(format!("GPLL reads {gpll} Hz"));
    }
    let div = (gpll.div_ceil(SPI_CLOCK_HZ) - 1).min(0x7f) as u32;
    cru.w32(CRU_CLKSEL_CON59, hiword_update(1, 1, 15) | hiword_update(div, 0x7f, 8));
    cru.w32(CRU_CLKGATE_CON9, hiword_update(0, 1, 13));
    cru.w32(CRU_CLKGATE_CON23, hiword_update(0, 1, 11));
    let pmugrf = Mmio::map(PMUGRF_BASE, 0x20, true)?;
    // GPIO1_A7 (rxd), GPIO1_B0 (txd), B1 (clk), B2 (csn0): function 2.
    pmugrf.w32(PMUGRF_GPIO1A_IOMUX, hiword_update(2, 3, 14));
    pmugrf.w32(PMUGRF_GPIO1B_IOMUX, hiword_update(2, 3, 0) | hiword_update(2, 3, 2) | hiword_update(2, 3, 4));
    Ok((gpll / u64::from(div + 1)) as u32)
}

fn open_flash() -> Result<nor::Nor, String> {
    let node = find_flash()?;
    if node.base != SPI1_BASE {
        return Err(format!("flash on the SPI controller at {:#x}: only SPI1 is supported", node.base));
    }
    nor::Nor::probe(node.cs, || {
        let input = setup_spi1()?;
        let spi = spi::Spi::new(node.base, input, node.max_hz)?;
        info!(
            "SPI1 at {:#x}: input {} MHz, bus {} kHz (limit {} kHz), FIFO {}",
            node.base,
            input / 1_000_000,
            spi.hz / 1000,
            node.max_hz / 1000,
            spi.fifo_depth()
        );
        Ok(spi)
    })
}

fn daemon_main(daemon: daemon::Daemon) -> ! {
    common::init();
    common::setup_logging("storage", "spi", "rk3399-spinord", common::output_level(), common::file_level());
    let nor = match open_flash() {
        Ok(nor) => nor,
        Err(err) => {
            info!("rk3399-spinord: {err}, exiting");
            daemon.ready();
            process::exit(0);
        }
    };
    info!("SPI NOR: {}", nor.describe().lines().take(3).collect::<Vec<_>>().join(", "));
    let mut scheme = scheme::SpiNorScheme::new(nor);
    let socket = match Socket::create() {
        Ok(s) => s,
        Err(err) => {
            error!("rk3399-spinord: failed to create scheme socket: {err}");
            process::exit(1);
        }
    };
    if let Err(err) = register_sync_scheme(&socket, "spinor", &mut scheme) {
        error!("rk3399-spinord: failed to register the spinor scheme: {err}");
        process::exit(1);
    }
    daemon.ready();
    if let Err(err) = libredox::call::setrens(0, 0) {
        warn!("rk3399-spinord: cannot enter the null namespace: {err}");
    }
    let Err(err) = Blocking::new(&socket, 1).process_requests_blocking(scheme);
    error!("rk3399-spinord: scheme error: {err}");
    process::exit(1);
}

fn main() {
    // An active scheme owns the controller. Never reset it from a
    // second probe while a flash command may be in progress.
    let probe = std::env::args().nth(1).as_deref() == Some("--probe");
    match std::fs::read_to_string("/scheme/spinor/info") {
        Ok(info) if probe => {
            print!("{info}");
            return;
        }
        Ok(_) => {
            eprintln!("rk3399-spinord: spinor is already running");
            process::exit(1);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
            || err.raw_os_error() == Some(syscall::error::ENODEV) => {}
        Err(err) => {
            eprintln!("rk3399-spinord: cannot check spinor scheme: {err}");
            process::exit(1);
        }
    }
    if probe {
        common::init();
        common::setup_logging("storage", "spi", "rk3399-spinord", common::output_level(), common::file_level());
        match open_flash() {
            Ok(nor) => print!("{}", nor.describe()),
            Err(err) => {
                println!("probe failed: {err}");
                process::exit(1);
            }
        }
        return;
    }
    daemon::Daemon::new(daemon_main);
}
