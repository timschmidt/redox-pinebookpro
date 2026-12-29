//! RK3399 PCIe root complex ("rockchip,rk3399-pcie").
//!
//! No firmware sets this controller up, so pcid does: it enables the clocks,
//! runs the reset and PHY sequence, trains the link, programs the address
//! translation windows, sets up the root port as a bridge to bus 1 and gives
//! the endpoint's BARs addresses in the memory window. Configuration space is
//! then served the way the hardware allows:
//!
//! - bus 0 device 0 is the root port's own configuration space (APB);
//! - bus 1 device 0 is reached through outbound region 0 of the AXI window
//!   (type 0 configuration requests at `bus << 20 | devfn << 12`);
//! - everything else reads as absent. The controller turns a configuration
//!   request that nobody answers into an external abort, so pcid must never
//!   probe a device number other than 0 behind the root port, and waits
//!   (`bus-scan-delay-ms`, 1 s by default) before the first request.
//!
//! INTA..INTD arrive on the controller's "legacy" interrupt (a level GIC
//! SPI that follows the INTx state), which is handed to drivers directly.
//! The controller has no MSI support of its own (MSIs would go to the GIC
//! ITS, which the kernel does not drive).

use std::cell::Cell;
use std::fs;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{MemoryType, PhysBorrowed, Prot};
use fdt::properties::PHandle;
use pci_types::PciAddress;
use pcid_interface::PciBar;

mod endpoint;
use endpoint::{Endpoint, Error, Function, Port};

use super::{Fdt, InterruptMap};

const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;

// CRU (clock gates and soft resets, write-masked).
const CLKGATE_CON6: usize = 0x318; // bit 2 clk_pcie_pm, bit 3 clk_pcie_core_cru
const CLKGATE_CON12: usize = 0x330; // bit 6 clk_pciephy_ref100m
const CLKGATE_CON20: usize = 0x350; // bits 2, 10, 11: aclk_perf_pcie, aclk_pcie, pclk_pcie
const SOFTRST_CON8: usize = 0x420;
const RST_ACLK: u32 = 1 << 0;
const RST_PCLK: u32 = 1 << 1;
const RST_CORE: u32 = 1 << 2;
const RST_MGMT: u32 = 1 << 3;
const RST_MGMT_STICKY: u32 = 1 << 4;
const RST_PIPE: u32 = 1 << 5;
const RST_PM: u32 = 1 << 6;
const RST_PHY: u32 = 1 << 7;

// GRF: PCIe PHY configuration interface.
const GRF_PHY_CONF: usize = 0xe220;
const GRF_PHY_STATUS: usize = 0xe2a4;
const GRF_PHY_LANEOFF: usize = 0xe214;
const PHY_CFG_PLL_LOCK: u32 = 0x10;
const PHY_CFG_CLK_TEST: u32 = 0x10;
const PHY_CFG_CLK_SCC: u32 = 0x12;
const PHY_CFG_SEPE_RATE: u32 = 1 << 3;
const PHY_CFG_PLL_100M: u32 = 1 << 3;
const PHY_PLL_LOCKED: u32 = 1 << 9;
const PHY_PLL_OUTPUT: u32 = 1 << 10;

// APB: client registers (write-masked).
const CLIENT_CONFIG: usize = 0x00;
const CONF_ENABLE: u32 = 0x0001;
const LINK_TRAIN_ENABLE: u32 = 0x0002;
const ARI_ENABLE: u32 = 0x0008;
const MODE_RC: u32 = 0x0040;
const GEN_SEL_2: u32 = 0x0080;
const CLIENT_SIDE_BAND_STATUS: usize = 0x20;
const CLIENT_PHY_ST: u32 = 1 << 12;
const CLIENT_BASIC_STATUS1: usize = 0x48;
const CLIENT_DEBUG_OUT_0: usize = 0x3c;
const LTSSM_L0: u32 = 0x10;
const CLIENT_INT_MASK: usize = 0x4c;
const CLIENT_INTX: u32 = 0xf << 5;

// APB: core management and root port registers.
const CORE_CTRL: usize = 0x90_0000;
const CORE_CTRL_PLC1: usize = 0x90_0004;
const CORE_CONFIG_VENDOR: usize = 0x90_0044;
const CORE_LANE_MAP: usize = 0x90_0200;
const RC_BAR_CONF: usize = 0x90_0300;
const RC_CONFIG_NORMAL_BASE: usize = 0x80_0000;
const RC_CONFIG_RID_CCR: usize = 0xa0_0008;
const RC_CONFIG_CR: usize = 0xa0_00c0; // PCIe capability
const RC_CONFIG_THP_CAP: usize = 0xa0_0274;
const EXP_LNKCAP: usize = 0x0c;
const EXP_LNKCTL: usize = 0x10;
const EXP_LNKCTL2: usize = 0x30;
const EXP_RTCTL: usize = 0x1c; // Root Control; Root Capabilities in the upper half
const RTCTL_CRSSVE: u32 = 1 << 4;
const RTCAP_CRSVIS: u32 = 1 << 16;
const EXP_DEVCAP2: usize = 0x24;
const EXP_DEVCTL2: usize = 0x28;

// APB: address translation.
const OB_REGION_BASE: usize = 0xc0_0000; // + region << 5: ADDR0, ADDR1, DESC0, DESC1
const IB_REGION_BASE: usize = 0xc0_0800; // + region << 3: ADDR0, ADDR1
const AXI_TYPE0_CFG: u32 = 0xa;
const AXI_MEM_WRITE: u32 = 0x2;
const OB_DESC_HARDCODED_RID: u32 = 1 << 23;

/// Memory window of `ranges` (identity mapped CPU <-> PCI).
const MEM_BASE: u32 = 0xfa00_0000;
const MEM_SIZE: u32 = 0x01e0_0000;

const GIC_SPI: u32 = 0;
const IRQ_LEVEL_HIGH: u32 = 4;

fn hiword(mask: u32, val: u32) -> u32 {
    (mask << 16) | (val & mask)
}

struct Mmio(PhysBorrowed);

impl Mmio {
    fn map(addr: usize, len: usize) -> io::Result<Self> {
        PhysBorrowed::map(addr, len, Prot::RW, MemoryType::DeviceMemory)
            .map(Self)
            .map_err(|err| io::Error::other(format!("failed to map {addr:#x}: {err}")))
    }
    fn read(&self, off: usize) -> u32 {
        unsafe { self.0.as_ptr().cast::<u8>().add(off).cast::<u32>().read_volatile() }
    }
    fn write(&self, off: usize, val: u32) {
        unsafe {
            self.0
                .as_ptr()
                .cast::<u8>()
                .add(off)
                .cast::<u32>()
                .write_volatile(val)
        }
    }
    fn modify(&self, off: usize, f: impl FnOnce(u32) -> u32) {
        self.write(off, f(self.read(off)));
    }
}

fn poll(what: &str, timeout_ms: u64, mut done: impl FnMut() -> bool) -> io::Result<()> {
    let start = Instant::now();
    loop {
        if done() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_millis(timeout_ms) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{what}: timeout")));
        }
        sleep(Duration::from_millis(1));
    }
}

pub struct Rk3399Pcie {
    apb: Mmio,
    axi: Mmio,
    functions: [Option<Function>; 8],
    guard: Option<ProbeGuard>,
    interrupted: Cell<bool>,
}

struct Config {
    axi: usize,
    apb: usize,
    gpio: usize,
    perst_pin: u32,
    lanes: u32,
    gen2: bool,
    no_l0s: bool,
    gic_phandle: u32,
    legacy_spi: u32,
    scan_delay_ms: u64,
}

fn cells(prop: &[u8]) -> Vec<u32> {
    prop.chunks_exact(4)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn parse(dt: &Fdt<'_>) -> io::Result<Option<Config>> {
    let not_found = |what: &str| io::Error::new(io::ErrorKind::NotFound, what.to_string());
    let Some(node) = dt.all_compatible(&["rockchip,rk3399-pcie"]).next() else {
        return Ok(None);
    };
    if node
        .raw_property("status")
        .is_some_and(|s| !s.value.starts_with(b"okay") && !s.value.starts_with(b"ok\0"))
    {
        return Ok(None);
    }
    let names = node.raw_property("reg-names").map(|p| p.value).unwrap_or(&[]);
    let names: Vec<&[u8]> = names.split(|&b| b == 0).collect();
    let regs: Vec<u64> = node
        .reg()
        .ok_or_else(|| not_found("pcie reg"))?
        .iter::<u64, u64>()
        .filter_map(|r| r.ok().map(|r| r.address))
        .collect();
    let reg_named = |name: &[u8]| {
        names
            .iter()
            .position(|n| *n == name)
            .and_then(|i| regs.get(i).copied())
            .map(|a| a as usize)
    };
    let axi = reg_named(b"axi-base").ok_or_else(|| not_found("axi-base"))?;
    let apb = reg_named(b"apb-base").ok_or_else(|| not_found("apb-base"))?;

    let ep = cells(node.raw_property("ep-gpios").ok_or_else(|| not_found("ep-gpios"))?.value);
    let [gpio_phandle, perst_pin, ..] = ep[..] else {
        return Err(not_found("ep-gpios cells"));
    };
    let gpio_node = dt
        .root()
        .resolve_phandle(PHandle::new(gpio_phandle))
        .ok_or_else(|| not_found("ep-gpios controller"))?;
    let gpio = gpio_node
        .reg()
        .and_then(|r| r.iter::<u64, u64>().next())
        .and_then(|r| r.ok())
        .ok_or_else(|| not_found("gpio reg"))?
        .address as usize;

    let lanes = node
        .raw_property("num-lanes")
        .and_then(|p| cells(p.value).first().copied())
        .unwrap_or(1);
    let gen2 = node
        .raw_property("max-link-speed")
        .and_then(|p| cells(p.value).first().copied())
        .is_some_and(|s| s >= 2);
    let no_l0s = node.raw_property("aspm-no-l0s").is_some();
    // Some NVMe drives (seen with an Optane M10 on the Pinebook Pro) do not
    // answer configuration requests for a while after the link comes up,
    // and the controller reports the failed request as an SError, which is
    // fatal. Downstream Pinebook Pro kernels wait 1 s ("bus-scan-delay-ms").
    let scan_delay_ms = node
        .raw_property("bus-scan-delay-ms")
        .and_then(|p| cells(p.value).first().copied())
        .map_or(1000, u64::from);

    let int_names = node.raw_property("interrupt-names").map(|p| p.value).unwrap_or(&[]);
    let legacy_idx = int_names
        .split(|&b| b == 0)
        .position(|n| n == b"legacy")
        .ok_or_else(|| not_found("legacy interrupt"))?;
    let root = dt.find_node("/").ok_or_else(|| not_found("root node"))?;
    let gic_phandle = node
        .raw_property("interrupt-parent")
        .or_else(|| root.raw_property("interrupt-parent"))
        .and_then(|p| cells(p.value).first().copied())
        .ok_or_else(|| not_found("interrupt-parent"))?;
    let gic = dt
        .root()
        .resolve_phandle(PHandle::new(gic_phandle))
        .ok_or_else(|| not_found("interrupt controller"))?;
    let gic_cells = gic
        .raw_property("#interrupt-cells")
        .and_then(|p| cells(p.value).first().copied())
        .unwrap_or(3) as usize;
    let ints = cells(node.raw_property("interrupts").ok_or_else(|| not_found("interrupts"))?.value);
    let legacy = ints
        .chunks_exact(gic_cells.max(1))
        .nth(legacy_idx)
        .ok_or_else(|| not_found("legacy interrupt cells"))?;
    if legacy.len() < 2 || legacy[0] != GIC_SPI {
        return Err(not_found("legacy interrupt is not a GIC SPI"));
    }

    Ok(Some(Config {
        axi,
        apb,
        gpio,
        perst_pin,
        lanes,
        gen2,
        no_l0s,
        gic_phandle,
        legacy_spi: legacy[1],
        scan_delay_ms,
    }))
}

/// Marks the first requests to the device behind the root port. The
/// controller never times out a request the device does not answer, so a
/// wedged device stalls the CPU for good; "probing" left in the file tells
/// the next boot to skip the device once.
const PROBE_GUARD: &str = "/var/lib/pcid/rk3399-probe";

pub(crate) struct ProbeGuard(Option<&'static str>);

/// Replaces the file's contents and waits until they are on disk (a removal
/// or an unsynced write can be lost when the system then stalls).
fn write_synced(path: &str, state: &str) -> io::Result<()> {
    use std::io::Write;
    let mut f = fs::File::create(path)?;
    f.write_all(state.as_bytes())?;
    f.sync_all()
}

impl ProbeGuard {
    /// `None` when the previous probe did not finish. Where the marker cannot
    /// be written (the initfs), probing goes ahead unguarded.
    pub(crate) fn enter(path: &'static str) -> Option<Self> {
        if fs::read(path).is_ok_and(|s| s == b"probing") {
            let _ = write_synced(path, "skipped");
            return None;
        }
        let dir = std::path::Path::new(path).parent()?;
        let written = fs::create_dir_all(dir).and_then(|()| write_synced(path, "probing"));
        Some(Self(written.is_ok().then_some(path)))
    }

    fn leave(self, complete: bool) {
        if let Some(path) = self.0 {
            let _ = write_synced(path, if complete { "ok" } else { "failed" });
        }
    }
}

impl Rk3399Pcie {
    /// Finds and brings up the controller. `Ok(None)` without one.
    pub fn probe() -> io::Result<Option<(Self, Vec<InterruptMap>, [u32; 4])>> {
        let dtb = fs::read("/scheme/kernel.dtb")?;
        let dt = Fdt::new_unaligned(&dtb)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("{err:?}")))?;
        let Some(cfg) = parse(&dt)? else {
            return Ok(None);
        };
        let mut pcie = Self {
            apb: Mmio::map(cfg.apb, 0x100_0000)?,
            axi: Mmio::map(cfg.axi, 0x200_0000)?,
            functions: [None; 8],
            guard: None,
            interrupted: Cell::new(false),
        };
        match pcie.bring_up(&cfg) {
            Ok(()) => {
                sleep(Duration::from_millis(cfg.scan_delay_ms));
                match ProbeGuard::enter(PROBE_GUARD) {
                    Some(guard) => {
                        log::info!("rk3399 pcie: reading the endpoint's configuration");
                        match pcie.setup_bridge_and_endpoint() {
                            Ok(()) => pcie.guard = Some(guard),
                            Err(err) => {
                                log::warn!("rk3399 pcie: leaving endpoint offline: {err:?}");
                                pcie.functions = [None; 8];
                                guard.leave(false);
                            }
                        }
                    }
                    None => {
                        log::warn!(
                            "rk3399 pcie: the last boot's probe of the PCIe device never \
                             finished (the device stopped answering and stalled the CPU); \
                             leaving it alone this boot, the next boot tries again"
                        );
                    }
                }
            }
            Err(err) => log::warn!("rk3399 pcie: no link ({err}); no PCIe devices"),
        }
        // INTA..INTD of the device behind the root port all arrive on the
        // legacy line.
        let map = (1..=4)
            .map(|pin| InterruptMap {
                addr: [0, 0, 0],
                interrupt: pin,
                parent_phandle: cfg.gic_phandle,
                parent_interrupt: [GIC_SPI, cfg.legacy_spi, IRQ_LEVEL_HIGH],
                parent_interrupt_cells: 3,
            })
            .collect();
        Ok(Some((pcie, map, [0, 0, 0, 7])))
    }

    fn bring_up(&self, cfg: &Config) -> io::Result<()> {
        let cru = Mmio::map(CRU, 0x1000)?;
        let grf = Mmio::map(GRF + 0xe000, 0x1000)?;
        let gpio = Mmio::map(cfg.gpio, 0x1000)?;
        let grf_off = |off: usize| off - 0xe000;
        let apb = &self.apb;

        // Clocks on.
        cru.write(CLKGATE_CON20, hiword((1 << 2) | (1 << 10) | (1 << 11), 0));
        cru.write(CLKGATE_CON6, hiword((1 << 2) | (1 << 3), 0));
        cru.write(CLKGATE_CON12, hiword(1 << 6, 0));

        // PERST# asserted (ep-gpios is active high: 1 releases the device).
        let perst = 1u32 << cfg.perst_pin;
        gpio.modify(0x00, |v| v & !perst);
        gpio.modify(0x04, |v| v | perst);
        // Hold the device in reset for a while: it may have been running
        // when the SoC reset (PERST# then floats with the reset GPIO).
        sleep(Duration::from_millis(500));

        let assert = |bits: u32| cru.write(SOFTRST_CON8, hiword(bits, bits));
        let deassert = |bits: u32| cru.write(SOFTRST_CON8, hiword(bits, 0));
        assert(RST_ACLK | RST_PCLK | RST_PM);
        assert(RST_PHY);
        assert(RST_CORE | RST_MGMT | RST_MGMT_STICKY | RST_PIPE);
        sleep(Duration::from_micros(10));
        deassert(RST_PM);
        deassert(RST_ACLK);
        deassert(RST_PCLK);

        let lanes_field = ((cfg.lanes >> 1) & 3) << 4;
        apb.write(CLIENT_CONFIG, hiword(GEN_SEL_2, if cfg.gen2 { GEN_SEL_2 } else { 0 }));
        let mask = LINK_TRAIN_ENABLE | ARI_ENABLE | 0x30 | CONF_ENABLE | MODE_RC;
        apb.write(
            CLIENT_CONFIG,
            hiword(mask, LINK_TRAIN_ENABLE | ARI_ENABLE | lanes_field | CONF_ENABLE | MODE_RC),
        );

        // PHY power on (shared by all lanes).
        deassert(RST_PHY);
        let phy_cfg_addr = |addr: u32| hiword(0x3f << 1, addr << 1);
        grf.write(grf_off(GRF_PHY_CONF), phy_cfg_addr(PHY_CFG_PLL_LOCK));
        grf.write(grf_off(GRF_PHY_LANEOFF), hiword(0xf << 3, 0));
        let status = || grf.read(grf_off(GRF_PHY_STATUS));
        poll("PHY PLL lock", 1000, || status() & PHY_PLL_LOCKED != 0)?;
        let phy_wr = |addr: u32, data: u32| {
            grf.write(grf_off(GRF_PHY_CONF), hiword(0xf << 7, data << 7) | phy_cfg_addr(addr));
            sleep(Duration::from_micros(1));
            grf.write(grf_off(GRF_PHY_CONF), hiword(1, 1));
            sleep(Duration::from_micros(1));
            grf.write(grf_off(GRF_PHY_CONF), hiword(1, 0));
        };
        phy_wr(PHY_CFG_CLK_TEST, PHY_CFG_SEPE_RATE);
        phy_wr(PHY_CFG_CLK_SCC, PHY_CFG_PLL_100M);
        poll("PHY PLL output", 1000, || status() & PHY_PLL_OUTPUT == 0)?;
        grf.write(grf_off(GRF_PHY_CONF), phy_cfg_addr(PHY_CFG_PLL_LOCK));
        poll("PHY PLL relock", 1000, || status() & PHY_PLL_LOCKED != 0)?;

        poll("controller PHY status", 1000, || {
            apb.read(CLIENT_SIDE_BAND_STATUS) & CLIENT_PHY_ST == 0
        })?;
        // This order is required.
        deassert(RST_MGMT_STICKY);
        deassert(RST_CORE);
        deassert(RST_MGMT);
        deassert(RST_PIPE);

        // Transmitted FTS count for leaving L0s.
        apb.modify(CORE_CTRL_PLC1, |v| (v & !0x00ff_ff00) | (0xffff << 8));
        // Common clock configuration, read completion boundary 128.
        apb.modify(RC_CONFIG_CR + EXP_LNKCTL, |v| v | (1 << 28));
        apb.modify(RC_CONFIG_CR + EXP_LNKCTL, |v| v | (1 << 3));

        apb.write(CLIENT_CONFIG, hiword(LINK_TRAIN_ENABLE, LINK_TRAIN_ENABLE));
        sleep(Duration::from_millis(100));
        gpio.modify(0x00, |v| v | perst);
        sleep(Duration::from_millis(100));
        poll("link training", 500, || {
            apb.read(CLIENT_BASIC_STATUS1) & 0x0030_0000 == 0x0030_0000
        })?;

        if cfg.gen2 {
            apb.modify(RC_CONFIG_CR + EXP_LNKCTL2, |v| (v & !0xf) | 2);
            apb.modify(RC_CONFIG_CR + EXP_LNKCTL, |v| v | (1 << 5));
            if poll("gen2 retrain", 500, || apb.read(CORE_CTRL) & 0x18 == 0x08).is_err() {
                log::info!("rk3399 pcie: staying at 2.5 GT/s");
            }
        }
        let ctrl = apb.read(CORE_CTRL);
        let width: u32 = 1 << ((ctrl & 0x6) >> 1);
        let speed = if ctrl & 0x18 == 0x08 { "5" } else { "2.5" };
        log::info!("rk3399 pcie: link up, x{width} at {speed} GT/s (lane map {:#x})", apb.read(CORE_LANE_MAP));

        // Idle the lanes the link does not use.
        let lane_map = apb.read(CORE_LANE_MAP);
        let mut used = lane_map & 0xf;
        if lane_map & (1 << 16) != 0 {
            used = (used as u8).reverse_bits() as u32 >> 4;
        }
        // Only when the map agrees with the trained width: idling a lane the
        // link uses takes the link down, and the next request then aborts.
        if used.count_ones() == width {
            for lane in 0..4 {
                if used & (1 << lane) == 0 {
                    grf.write(grf_off(GRF_PHY_LANEOFF), hiword(1 << (3 + lane), 1 << (3 + lane)));
                }
            }
        } else {
            log::warn!("rk3399 pcie: lane map {lane_map:#x} does not match x{width}; leaving all lanes on");
        }

        apb.write(CORE_CONFIG_VENDOR, 0x1d87);
        apb.write(RC_CONFIG_RID_CCR, 0x0604_00 << 8);
        // Drop the L1 substates capability from the root port's list.
        apb.modify(RC_CONFIG_THP_CAP, |v| v & !0xfff0_0000);
        if cfg.no_l0s {
            apb.modify(RC_CONFIG_CR + EXP_LNKCAP, |v| v & !(1 << 10));
        }

        // Outbound region 0: configuration requests (type 0, bus 1 only).
        apb.write(RC_BAR_CONF, 0);
        apb.write(OB_REGION_BASE, 25 - 1);
        apb.write(OB_REGION_BASE + 4, 0);
        apb.modify(OB_REGION_BASE + 8, |v| (v & !0xf) | AXI_TYPE0_CFG | OB_DESC_HARDCODED_RID);
        apb.write(OB_REGION_BASE + 0xc, 0);
        // Outbound regions 1..: the memory window, 1 MiB each, untranslated.
        for i in 0..(MEM_SIZE >> 20) as usize {
            let base = OB_REGION_BASE + ((i + 1) << 5);
            apb.write(base, (20 - 1) | ((MEM_BASE + ((i as u32) << 20)) & !0xff));
            apb.write(base + 4, 0);
            apb.write(base + 8, OB_DESC_HARDCODED_RID | AXI_MEM_WRITE);
            apb.write(base + 0xc, 0);
        }
        // Inbound region 2: device DMA to the low 4 GiB, untranslated.
        apb.write(IB_REGION_BASE + (2 << 3), 32 - 1);
        apb.write(IB_REGION_BASE + (2 << 3) + 4, 0);

        // Let INTx through to the legacy interrupt line.
        apb.write(CLIENT_INT_MASK, hiword(CLIENT_INTX, 0));

        // Longest completion timeout the root port supports: a request the
        // device is slow to answer must not end in an abort (SError).
        let ranges = apb.read(RC_CONFIG_CR + EXP_DEVCAP2) & 0xf;
        let value = if ranges & 0x8 != 0 {
            0xe // range D, 17 s .. 64 s
        } else if ranges & 0x4 != 0 {
            0xa // range C, 4 s .. 13 s
        } else if ranges & 0x2 != 0 {
            0x6 // range B, 65 ms .. 210 ms
        } else {
            0
        };
        apb.modify(RC_CONFIG_CR + EXP_DEVCTL2, |v| (v & !0xf) | value);
        log::info!("rk3399 pcie: completion timeout ranges {ranges:#x}, using {value:#x}");

        // Configuration Request Retry Status visibility: a device that is
        // not ready yet then reads as vendor 0x0001 instead of the root
        // complex retrying until it gives up with an abort.
        let rt = apb.read(RC_CONFIG_CR + EXP_RTCTL);
        if rt & RTCAP_CRSVIS != 0 {
            apb.write(RC_CONFIG_CR + EXP_RTCTL, rt | RTCTL_CRSSVE);
        } else {
            log::warn!("rk3399 pcie: no CRS software visibility");
        }
        Ok(())
    }

    /// Link up and the LTSSM in L0: only then may a request go to the device
    /// (one sent while the link is down ends in an abort or a stalled CPU).
    fn link_l0(&self) -> bool {
        self.apb.read(CLIENT_BASIC_STATUS1) & 0x0030_0000 == 0x0030_0000
            && self.apb.read(CLIENT_DEBUG_OUT_0) & 0x3f == LTSSM_L0
    }

    fn wait_link_l0(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while !self.link_l0() {
            if start.elapsed() > timeout {
                log::warn!(
                    "rk3399 pcie: link not in L0 (status {:#x}, LTSSM {:#x})",
                    self.apb.read(CLIENT_BASIC_STATUS1),
                    self.apb.read(CLIENT_DEBUG_OUT_0) & 0x3f
                );
                return false;
            }
            sleep(Duration::from_millis(1));
        }
        true
    }

    /// Waits until the endpoint stops answering with Configuration Request
    /// Retry Status (vendor ID 0x0001). Only the vendor ID read is safe
    /// before that.
    fn wait_endpoint_ready(&self, ep: &Endpoint<'_, Self>) -> Result<Option<u32>, Error> {
        let start = Instant::now();
        loop {
            if !self.wait_link_l0(Duration::from_millis(100)) {
                return Err(Error::LinkDown);
            }
            let id = ep.read(0)?;
            match id as u16 {
                0 | 0xffff => return Ok(None),
                1 => {}
                _ => return Ok(Some(id)),
            }
            if start.elapsed() > Duration::from_secs(10) {
                log::warn!("rk3399 pcie: endpoint still not ready after 10 s");
                return Err(Error::NoResponse);
            }
            sleep(Duration::from_millis(10));
        }
    }

    fn own_read(&self, off: u16) -> u32 {
        self.apb.read(RC_CONFIG_NORMAL_BASE + usize::from(off))
    }
    fn own_write(&self, off: u16, val: u32) {
        self.apb.write(RC_CONFIG_NORMAL_BASE + usize::from(off), val)
    }

    /// Root port: bridge to bus 1 forwarding the memory window. Endpoint:
    /// BARs placed in the memory window (pcid only reads them).
    fn setup_bridge_and_endpoint(&mut self) -> Result<(), Error> {
        self.own_write(0x18, 0x0001_0100); // primary 0, secondary 1, subordinate 1
        self.own_write(0x1c, 0x0000_00f0); // no I/O window
        let limit = MEM_BASE + MEM_SIZE - 1;
        self.own_write(0x20, ((limit >> 16) & 0xfff0) << 16 | ((MEM_BASE >> 16) & 0xfff0));
        self.own_write(0x24, 0x0000_fff0); // no prefetchable window
        self.own_write(0x28, 0);
        self.own_write(0x2c, 0);
        let cmd = self.own_read(0x04);
        if cmd & 0xffff == 0xffff {
            return Err(Error::NoResponse);
        }
        self.own_write(0x04, (cmd & 0xfffe) | 0x6); // memory, bus master
        log::info!("rk3399 pcie: root port set up as a bridge");

        let mut next = u64::from(MEM_BASE);
        let end = next + u64::from(MEM_SIZE);
        for function in 0..8 {
            let ep = Endpoint { port: &*self, function };
            let Some(id) = self.wait_endpoint_ready(&ep)? else {
                if function == 0 {
                    return Err(Error::NoResponse);
                }
                continue;
            };
            let info = ep.configure(id, &mut next, end)?;
            for (i, bar) in info.windows.iter().enumerate() {
                if let Some(bar) = bar {
                    log::info!(
                        "rk3399 pcie: function {function} BAR {i}: {:#x}, {:#x} bytes",
                        bar.address, bar.size
                    );
                }
            }
            self.functions[usize::from(function)] = Some(info);
            if function == 0 && !info.multifunction {
                break;
            }
        }
        Ok(())
    }

    /// Keep the crash marker through the generic capability and ROM
    /// reads. The published functions must match the devices we configured.
    pub(super) fn finish_enumeration(&mut self, id: impl Fn(PciAddress) -> Option<u32>) -> bool {
        let Some(guard) = self.guard.take() else { return true };
        let complete = !self.interrupted.get() && self.link_l0()
            && self.functions.iter().enumerate().all(|(n, function)| {
                function.is_none_or(|f| id(PciAddress::new(0, 1, 0, n as u8)) == Some(f.id))
            });
        guard.leave(complete);
        if !complete {
            self.functions = [None; 8];
        }
        complete
    }

    fn endpoint(&self, addr: PciAddress) -> Option<Endpoint<'_, Self>> {
        if (addr.segment(), addr.bus(), addr.device()) != (0, 1, 0) {
            return None;
        }
        let function = addr.function();
        self.functions[usize::from(function)]?;
        Some(Endpoint { port: self, function })
    }

    /// Sizing was already done with decoding disabled. Do not write
    /// another round of all-ones probes during generic enumeration.
    pub(super) fn bars(&self, addr: PciAddress) -> Option<[PciBar; 6]> {
        let ep = self.endpoint(addr)?;
        let f = self.functions[usize::from(ep.function)]?;
        Some(f.windows.map(|window| match window {
            Some(w) if w.wide => PciBar::Memory64 {
                addr: u64::from(w.address),
                size: u64::from(w.size),
            },
            Some(w) => PciBar::Memory32 { addr: w.address, size: w.size },
            None => PciBar::None,
        }))
    }

    fn root_register(&self, addr: PciAddress, offset: u16) -> bool {
        self.functions[0].is_some()
            && addr == PciAddress::new(0, 0, 0, 0)
            && offset < 4096
            && offset & 3 == 0
    }

    pub fn read(&self, address: PciAddress, offset: u16) -> u32 {
        if self.root_register(address, offset) {
            return self.own_read(offset);
        }
        self.endpoint(address)
            .and_then(|ep| ep.read(offset).ok())
            .unwrap_or(u32::MAX)
    }

    pub fn write(&self, address: PciAddress, offset: u16, value: u32) {
        if self.root_register(address, offset) {
            self.own_write(offset, value);
        } else if let Some(ep) = self.endpoint(address) {
            // The bridge does not forward port I/O.
            let value = if offset == 4 { value & !1 } else { value };
            let _ = ep.write(offset, value);
        }
    }
}

impl Port for Rk3399Pcie {
    fn in_l0(&self) -> bool {
        if self.interrupted.get() {
            return false;
        }
        let ready = self.link_l0();
        if !ready && self.guard.is_some() {
            // Don't resume a partial scan even if the link recovers.
            self.interrupted.set(true);
        }
        ready
    }

    fn axi_read(&self, address: usize) -> u32 {
        self.axi.read(address)
    }

    fn axi_write(&self, address: usize, value: u32) {
        self.axi.write(address, value)
    }
}
