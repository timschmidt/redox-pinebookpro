//! Device tree platform mode: xHCI controllers inside Synopsys DWC3 cores
//! (`snps,dwc3`), as on the RK3399.
//!
//! Usage: `xhcid --dt [<controller physical address in hex>]`
//!
//! Without an address the first enabled `snps,dwc3` node with `dr_mode =
//! "host"` is driven by this process and one child `xhcid --dt <address>`
//! is started for every further one. The scheme is `usb.<address>_xhci`.
//!
//! The DWC3 core is put into host mode here (Linux drivers/usb/dwc3/core.c,
//! U-Boot drivers/usb/host/xhci-dwc3.c). On the RK3399 the SuperSpeed lanes
//! go through a Type-C PHY: the USB-A port's PHY is brought up in USB 3 mode
//! (`tcphy`); other controllers are switched to USB 2.0 only (Linux
//! phy-rockchip-typec.c tcphy_cfg_usb3_to_usb2_only). `DRIVER_DISABLE=
//! xhcid-usb3` keeps every port at USB 2.0.

use std::env;
use std::process;
use std::thread;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use fdt::Fdt;
use log::{info, warn};

#[derive(Clone, Debug)]
pub struct Controller {
    pub phys: usize,
    pub size: usize,
    rk3399: bool,
    /// `/scheme/irq/phandle-…` path of the controller's interrupt.
    pub irq: Option<String>,
}

/// The xHCI registers are the first 32 KiB; the DWC3 globals follow at 0xc100.
pub const MAP_SIZE: usize = 0x10000;

const GCTL: usize = 0xc110;
const GCTL_CORESOFTRESET: u32 = 1 << 11;
const GCTL_PRTCAPDIR_MASK: u32 = 3 << 12;
const GCTL_PRTCAPDIR_HOST: u32 = 1 << 12;
const GUCTL1: usize = 0xc11c;
const GUCTL1_TX_IPGAP_LINECHECK_DIS: u32 = 1 << 28;
const GSNPSID: usize = 0xc120;
const GUSB2PHYCFG0: usize = 0xc200;
const GUSB2PHYCFG_PHYSOFTRST: u32 = 1 << 31;
const GUSB2PHYCFG_U2_FREECLK_EXISTS: u32 = 1 << 30;
const GUSB2PHYCFG_USBTRDTIM_MASK: u32 = 0xf << 10;
const GUSB2PHYCFG_ENBLSLPM: u32 = 1 << 8;
const GUSB2PHYCFG_SUSPHY: u32 = 1 << 6;
const GUSB2PHYCFG_PHYIF: u32 = 1 << 3;
const GUSB3PIPECTL0: usize = 0xc2c0;
const GUSB3PIPECTL_PHYSOFTRST: u32 = 1 << 31;
const GUSB3PIPECTL_DEPOCHANGE: u32 = 1 << 18;
const GUSB3PIPECTL_SUSPHY: u32 = 1 << 17;

const RK3399_GRF: usize = 0xff77_0000;
const RK3399_CRU: usize = 0xff76_0000;
const RK3399_CRU_CLKGATE_CON6: usize = 0x318;

/// Per-controller RK3399 GRF registers (Linux rk3399_usb3phy_port_cfgs and
/// rk3399_phy_cfgs): (USB3OTG CON1, Type-C PHY CON0, USB2 PHY OTG phy_sus,
/// USB2 PHY reference clock gate bit).
fn rk3399_grf(phys: usize) -> Option<(usize, usize, usize, u32)> {
    match phys {
        0xfe80_0000 => Some((0x2434, 0xe580, 0xe454, 5)),
        0xfe90_0000 => Some((0x2444, 0xe58c, 0xe464, 6)),
        _ => None,
    }
}

pub(crate) struct Mmio(common::PhysBorrowed);

impl Mmio {
    pub(crate) fn map(phys: usize, size: usize) -> Result<Self, String> {
        common::PhysBorrowed::map(phys, size, common::Prot::RW, common::MemoryType::DeviceMemory)
            .map(Mmio)
            .map_err(|err| format!("failed to map {phys:#x}: {err}"))
    }
    fn reg(&self, off: usize) -> *mut u32 {
        assert!(off % 4 == 0 && off <= self.0.mapped_len() - 4);
        self.0.as_ptr().cast::<u8>().wrapping_add(off).cast()
    }
    pub(crate) fn r32(&self, off: usize) -> u32 {
        unsafe { self.reg(off).read_volatile() }
    }
    pub(crate) fn w32(&self, off: usize, val: u32) {
        unsafe { self.reg(off).write_volatile(val) }
    }
    fn modify(&self, off: usize, clear: u32, set: u32) {
        self.w32(off, (self.r32(off) & !clear) | set);
    }
}

/// GRF-style write: the upper half-word is the write enable mask.
pub(crate) fn hiword(val: u32, mask: u32, shift: u32) -> u32 {
    (mask << (shift + 16)) | ((val & mask) << shift)
}

pub fn find_controllers() -> Result<Vec<Controller>, String> {
    let dtb = std::fs::read("/scheme/kernel.dtb")
        .map_err(|err| format!("failed to read device tree: {err}"))?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("failed to parse device tree: {err}"))?;
    let rk3399 = fdt.root().compatible().all().any(|c| c == "rockchip,rk3399");

    let mut controllers = Vec::new();
    for node in fdt.all_compatible(&["snps,dwc3"]) {
        let name = node.name();
        let okay = node
            .property::<fdt::properties::Status>()
            .is_none_or(|status| status.is_okay())
            && node
                .parent()
                .and_then(|p| p.property::<fdt::properties::Status>())
                .is_none_or(|status| status.is_okay());
        let dr_mode = node
            .raw_property("dr_mode")
            .and_then(|p| core::str::from_utf8(p.value).ok())
            .map(|s| s.trim_end_matches('\0').to_string())
            .unwrap_or_else(|| "otg".to_string());
        let Some(Ok(entry)) = node.reg().and_then(|r| r.iter::<usize, usize>().next()) else {
            eprintln!("xhcid: {name:?} has no usable reg property");
            continue;
        };
        println!(
            "xhcid: found {name:?} at {:#x} (size {:#x}), dr_mode {dr_mode}, {}",
            entry.address,
            entry.len,
            if okay { "enabled" } else { "disabled" }
        );
        if okay && dr_mode != "peripheral" {
            controllers.push(Controller {
                phys: entry.address,
                size: entry.len,
                rk3399,
                irq: irq_path(&fdt, &node),
            });
        }
    }
    Ok(controllers)
}

type DtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);

/// The kernel IRQ scheme path for a node's first interrupt: its `interrupts`
/// cells under the `interrupt-parent` phandle (the node's own or the root's).
fn irq_path<'a>(
    fdt: &Fdt<'a, DtParser<'a>>,
    node: &fdt::nodes::Node<'a, DtParser<'a>>,
) -> Option<String> {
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

/// Pick this process's controller; start children for the others.
pub fn select_controller() -> Option<Controller> {
    let controllers = match find_controllers() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("xhcid: {err}");
            Vec::new()
        }
    };
    if let Some(arg) = env::args().nth(2) {
        let phys = match usize::from_str_radix(arg.trim_start_matches("0x"), 16) {
            Ok(phys) => phys,
            Err(err) => {
                eprintln!("xhcid: invalid controller address {arg:?}: {err}");
                process::exit(1);
            }
        };
        return Some(
            controllers
                .iter()
                .find(|c| c.phys == phys)
                .cloned()
                .unwrap_or(Controller {
                    phys,
                    size: MAP_SIZE,
                    rk3399: false,
                    irq: None,
                }),
        );
    }
    let first = controllers.first().cloned()?;
    let exe = env::args()
        .next()
        .filter(|a| a.starts_with('/'))
        .unwrap_or_else(|| "/usr/lib/drivers/xhcid".to_string());
    for other in controllers.iter().skip(1) {
        let mut cmd = process::Command::new(&exe);
        cmd.arg("--dt").arg(format!("{:x}", other.phys));
        println!("xhcid: starting {cmd:?}");
        #[allow(deprecated, reason = "no other way to start a sibling daemon yet")]
        daemon::Daemon::spawn(cmd);
    }
    Some(first)
}

/// RK3399: USB2 PHY OTG port and reference clock on, SuperSpeed off.
fn rk3399_setup(phys: usize) -> Result<(), String> {
    let Some((usb3otg_con1, tcphy_con0, phy_sus, ref_gate)) = rk3399_grf(phys) else {
        return Ok(());
    };
    let cru = Mmio::map(RK3399_CRU, 0x1000)?;
    if cru.r32(RK3399_CRU_CLKGATE_CON6) & (1 << ref_gate) != 0 {
        cru.w32(RK3399_CRU_CLKGATE_CON6, hiword(0, 1, ref_gate));
        info!("USB2 PHY reference clock ungated");
    }
    let grf = Mmio::map(RK3399_GRF, 0x10000)?;
    // phy_sus [1:0]: 1 = suspend, 2 = normal.
    grf.w32(phy_sus, hiword(2, 3, 0));
    // SuperSpeed needs the Type-C PHY set up for the plug orientation. On
    // the Pinebook Pro the controller behind PHY 1 is the USB-A port (fixed
    // orientation); the one behind PHY 0 is the USB-C port, whose
    // orientation rk3399-powerd reads from the FUSB302. A device plugged
    // into the USB-C port later stays at USB 2.0.
    let (tcphy, flip) = match phys {
        0xfe90_0000 => (Some(1), false),
        // Nothing attached: assume the normal orientation; the watcher
        // (`watch_typec`) corrects it when a device turns up the other way.
        0xfe80_0000 => (Some(0), typec_orientation().unwrap_or(false)),
        _ => (None, false),
    };
    let superspeed = tcphy.is_some()
        && !common::driver_disabled("xhcid-usb3")
        && (1..=3).any(|attempt| match crate::tcphy::usb3_power_on(tcphy.unwrap(), flip) {
            Ok(()) => true,
            // The PIPE interface occasionally never comes up (about one
            // boot in five); a full reset and re-init brings it up.
            Err(err) if attempt < 3 => {
                warn!("Type-C PHY{}: {err}; retrying (attempt {attempt})", tcphy.unwrap());
                false
            }
            Err(err) => {
                warn!("Type-C PHY{}: {err}; using USB 2.0 only", tcphy.unwrap());
                false
            }
        });
    if superspeed && tcphy == Some(0) {
        TYPEC_PHY0.store(if flip { PHY0_REVERSE } else { PHY0_NORMAL }, Ordering::Relaxed);
    }
    if !superspeed {
        // usb3tousb2_en, usb3_host_disable on; usb3_host_port off.
        grf.w32(tcphy_con0, hiword(1, 1, 3));
        grf.w32(usb3otg_con1, hiword(1, 1, 0) | hiword(0, 1, 12));
    }
    info!(
        "RK3399 GRF: USB2 PHY OTG {:#06x}, Type-C PHY CON0 {:#06x}, USB3OTG CON1 {:#06x} ({})",
        grf.r32(phy_sus) & 0xffff,
        grf.r32(tcphy_con0) & 0xffff,
        grf.r32(usb3otg_con1) & 0xffff,
        if superspeed { "SuperSpeed" } else { "USB 2.0 only" }
    );
    thread::sleep(Duration::from_millis(2));
    Ok(())
}

/// How Type-C PHY 0 (the USB-C port) is set up.
static TYPEC_PHY0: AtomicU8 = AtomicU8::new(PHY0_USB2);
const PHY0_USB2: u8 = 0;
const PHY0_NORMAL: u8 = 1;
const PHY0_REVERSE: u8 = 2;

/// The plug orientation rk3399-powerd reports for the USB-C port (`true`:
/// reversed), or `None` when nothing is attached or powerd is not running.
fn read_typec_orientation() -> Option<bool> {
    let text = std::fs::read_to_string("/scheme/power/typec").ok()?;
    let o = text.lines().find_map(|l| l.strip_prefix("orientation="))?;
    Some(o.trim() == "reverse")
}

/// Like `read_typec_orientation`, giving the FUSB302 a moment to settle
/// after boot.
fn typec_orientation() -> Option<bool> {
    for _ in 0..10 {
        if let Some(reverse) = read_typec_orientation() {
            info!("USB-C: {} plug orientation", if reverse { "reverse" } else { "normal" });
            return Some(reverse);
        }
        thread::sleep(Duration::from_millis(50));
    }
    info!("USB-C: nothing attached yet, assuming the normal orientation");
    None
}

/// Keep Type-C PHY 0 matched to the plug: when a device turns up in the
/// other orientation, set the PHY up again and have rk3399-powerd replug
/// the port, so the device trains its SuperSpeed link on the right lanes
/// (some, like the RTL8156, never fall back to USB 2.0).
pub fn watch_typec(controller: &Controller) {
    if !controller.rk3399 || controller.phys != 0xfe80_0000 {
        return;
    }
    let spawned = thread::Builder::new().name("typec".into()).spawn(|| loop {
        thread::sleep(Duration::from_millis(500));
        let current = TYPEC_PHY0.load(Ordering::Relaxed);
        if current == PHY0_USB2 {
            continue;
        }
        let Some(reverse) = read_typec_orientation() else { continue };
        if (current == PHY0_REVERSE) == reverse {
            continue;
        }
        info!(
            "USB-C: device attached in the {} orientation, setting up Type-C PHY0 again",
            if reverse { "reverse" } else { "normal" }
        );
        match crate::tcphy::usb3_power_on(0, reverse) {
            Ok(()) => {
                TYPEC_PHY0.store(if reverse { PHY0_REVERSE } else { PHY0_NORMAL }, Ordering::Relaxed);
            }
            Err(err) => {
                warn!("Type-C PHY0: {err}");
                continue;
            }
        }
        if let Err(err) = std::fs::write("/scheme/power/typec", "replug") {
            warn!("USB-C: cannot replug the port: {err}");
        }
    });
    if let Err(err) = spawned {
        warn!("USB-C: cannot start the orientation watcher: {err}");
    }
}

/// Reset the DWC3 core and put it in host mode. Returns the mapped base.
pub fn dwc3_host_init(controller: &Controller) -> Result<common::PhysBorrowed, String> {
    if controller.rk3399 {
        rk3399_setup(controller.phys)?;
    }
    let regs = Mmio::map(controller.phys, MAP_SIZE)?;
    let id = regs.r32(GSNPSID);
    if id & 0xffff_0000 != 0x5533_0000 {
        return Err(format!("GSNPSID {id:#010x} is not a DWC3 USB3 core"));
    }
    info!(
        "DWC3 {:x}.{:03x} at {:#x}: GCTL {:#010x} GUSB2PHYCFG {:#010x} GUSB3PIPECTL {:#010x}",
        (id >> 12) & 0xf,
        id & 0xfff,
        controller.phys,
        regs.r32(GCTL),
        regs.r32(GUSB2PHYCFG0),
        regs.r32(GUSB3PIPECTL0)
    );

    // Core and PHY interface soft reset.
    regs.modify(GCTL, 0, GCTL_CORESOFTRESET);
    regs.modify(GUSB3PIPECTL0, 0, GUSB3PIPECTL_PHYSOFTRST);
    regs.modify(GUSB2PHYCFG0, 0, GUSB2PHYCFG_PHYSOFTRST);
    thread::sleep(Duration::from_millis(100));
    regs.modify(GUSB3PIPECTL0, GUSB3PIPECTL_PHYSOFTRST, 0);
    regs.modify(GUSB2PHYCFG0, GUSB2PHYCFG_PHYSOFTRST, 0);
    thread::sleep(Duration::from_millis(100));
    regs.modify(GCTL, GCTL_CORESOFTRESET, 0);

    // PHY setup for phy_type "utmi_wide" and the RK3399 DT quirks:
    // dis_u2_susphy, dis_enblslpm, dis-u2-freeclk-exists,
    // dis-del-phy-power-chg.
    regs.modify(
        GUSB2PHYCFG0,
        GUSB2PHYCFG_USBTRDTIM_MASK
            | GUSB2PHYCFG_SUSPHY
            | GUSB2PHYCFG_ENBLSLPM
            | GUSB2PHYCFG_U2_FREECLK_EXISTS,
        GUSB2PHYCFG_PHYIF | (5 << 10),
    );
    regs.modify(GUSB3PIPECTL0, GUSB3PIPECTL_DEPOCHANGE | GUSB3PIPECTL_SUSPHY, 0);
    if id & 0xffff >= 0x250a {
        regs.modify(GUCTL1, 0, GUCTL1_TX_IPGAP_LINECHECK_DIS);
    }
    regs.modify(GCTL, GCTL_PRTCAPDIR_MASK, GCTL_PRTCAPDIR_HOST);
    thread::sleep(Duration::from_millis(10));
    info!(
        "DWC3 host mode: GCTL {:#010x} GUSB2PHYCFG {:#010x} GUSB3PIPECTL {:#010x}",
        regs.r32(GCTL),
        regs.r32(GUSB2PHYCFG0),
        regs.r32(GUSB3PIPECTL0)
    );
    if controller.size < MAP_SIZE {
        warn!("reg size {:#x} is smaller than the DWC3 register window", controller.size);
    }
    Ok(regs.0)
}
