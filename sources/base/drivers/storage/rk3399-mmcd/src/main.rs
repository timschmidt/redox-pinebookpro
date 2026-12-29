//! Rockchip RK3399 block storage driver.
//!
//! `rk3399-mmcd sd [--no-high-speed] [--pio] [--max-khz N] [--bus-width 1|4]`
//!     (`--max-khz` replaces the device tree's `max-frequency`)
//!     Drives the SD card slot (Synopsys DesignWare MSHC, compatible
//!     "rockchip,rk3399-dw-mshc"/"rockchip,rk3288-dw-mshc"), read/write,
//!     and registers the `disk.sdmmc` scheme. Cards are hot-pluggable: the
//!     card-detect line (`cd-gpios`, else the controller's own) is polled,
//!     a card appears as `disk.sdmmc/N` (and its partitions) once
//!     initialized, and disappears when removed; handles opened on a removed
//!     card fail with ENODEV.
//!
//! `rk3399-mmcd emmc [--rw] [--pio] [--no-high-speed] [--max-khz N] [--bus-width 1|4|8] [--no-phy]`
//!     Drives the eMMC (Arasan SDHCI 5.1, compatible
//!     "rockchip,rk3399-sdhci-5.1") and registers the `disk.emmc` scheme.
//!     Read-only unless `--rw`; blocks 34..65535 (the boot loader) are
//!     never written.
//!
//! Controllers are found in the device tree from `/scheme/kernel.dtb`.
//! If no matching enabled controller (or, for the eMMC, no device) is found,
//! the daemon signals readiness and exits with status 0.

use std::process;

use driver_block::{Disk, DiskScheme, ExecutorTrait, TrivialExecutor};
use dt::Fdt;
use event::{EventFlags, RawEventQueue};
use log::{error, info, warn};

mod card;
mod cru;
mod dt;
mod dwmmc;
mod phase;
mod hw;
mod media;
mod sdhci;

const SD_COMPATIBLE: &[&str] = &["rockchip,rk3399-dw-mshc", "rockchip,rk3288-dw-mshc"];
const EMMC_COMPATIBLE: &[&str] = &["rockchip,rk3399-sdhci-5.1"];
/// The RK3399 SD card slot controller; its CIU clock is clk_sdmmc.
const RK3399_SDMMC_BASE: usize = 0xfe32_0000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Sd,
    Emmc,
}

struct Args {
    mode: Mode,
    high_speed: bool,
    pio: bool,
    max_hz: Option<u32>,
    bus_width: Option<u32>,
    no_phy: bool,
    writable: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mode = match it.next().as_deref() {
        Some("sd") => Mode::Sd,
        Some("emmc") => Mode::Emmc,
        other => return Err(format!("expected 'sd' or 'emmc', got {other:?}")),
    };
    let mut args = Args {
        mode,
        high_speed: true,
        pio: false,
        max_hz: None,
        bus_width: None,
        no_phy: false,
        writable: false,
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--high-speed" => args.high_speed = true,
            "--no-high-speed" => args.high_speed = false,
            "--pio" => args.pio = true,
            "--rw" => args.writable = true,
            "--no-phy" => args.no_phy = true,
            "--max-khz" => {
                let v: u32 = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--max-khz needs a number")?;
                args.max_hz = Some(v.saturating_mul(1000).max(100_000));
            }
            "--bus-width" => {
                let v: u32 = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--bus-width needs 1, 4 or 8")?;
                if ![1, 4, 8].contains(&v) {
                    return Err("--bus-width needs 1, 4 or 8".to_string());
                }
                args.bus_width = Some(v);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(args)
}

fn main() {
    daemon::Daemon::new(daemon_main);
}

fn exit_quietly(daemon: daemon::Daemon) -> ! {
    daemon.ready();
    process::exit(0);
}

fn daemon_main(daemon: daemon::Daemon) -> ! {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("rk3399-mmcd: {err}");
            exit_quietly(daemon);
        }
    };
    let logname = match args.mode {
        Mode::Sd => "rk3399-sdmmc",
        Mode::Emmc => "rk3399-emmc",
    };
    common::setup_logging(
        "disk",
        "mmc",
        logname,
        common::output_level(),
        common::file_level(),
    );
    common::init();

    let Some(dtb) = dt::read_dtb() else {
        info!("{logname}: no device tree, exiting");
        exit_quietly(daemon);
    };
    let fdt = match Fdt::new_unaligned(&dtb) {
        Ok(fdt) => fdt,
        Err(err) => {
            error!("{logname}: failed to parse device tree: {err}");
            exit_quietly(daemon);
        }
    };

    let cru = if fdt
        .all_compatible(&["rockchip,rk3399-cru"])
        .next()
        .is_some()
    {
        let cru_base = dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-cru")
            .map_or(cru::CRU_DEFAULT_BASE, |r| r.0);
        let pmucru_base = dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-pmucru")
            .map_or(cru::PMUCRU_DEFAULT_BASE, |r| r.0);
        // clk_sdmmc and clk_emmc are reprogrammed (like Linux does) unless
        // the eMMC is accessed read-only.
        match cru::Cru::new(cru_base, Some(pmucru_base), args.mode == Mode::Sd || args.writable) {
            Ok(c) => Some(std::rc::Rc::new(c)),
            Err(err) => {
                warn!("{logname}: cannot map CRU: {err}");
                None
            }
        }
    } else {
        warn!("{logname}: no rockchip,rk3399-cru in device tree, controller clock rates unknown");
        None
    };

    match args.mode {
        Mode::Sd => {
            let mut slots = Vec::new();
            for node in dt::find_mmc_nodes(&fdt, SD_COMPATIBLE) {
                let desc = format!("{} ({:#x})", node.path_name, node.reg_addr);
                if !node.okay {
                    info!("{logname}: skipping disabled controller {desc}");
                    continue;
                }
                if node.sdio {
                    info!("{logname}: skipping SDIO controller {desc}");
                    continue;
                }
                if node.non_removable {
                    // Never touch an embedded device (eMMC) with the
                    // read/write SD driver.
                    info!("{logname}: skipping non-removable controller {desc}");
                    continue;
                }
                // Like Linux: clk_sdmmc at twice the fastest card clock
                // (the controller divides it by two internally), 90° drive
                // and 0° sample phase for default and high speed.
                if let Some(c) = cru.as_ref().filter(|_| node.reg_addr == RK3399_SDMMC_BASE) {
                    c.set_clk_sdmmc(2 * u64::from(dwmmc::HS_CLOCK_HZ));
                    c.set_sdmmc_phases(90, 0);
                }
                let ciu_hz = match cru.as_ref() {
                    Some(c) if node.reg_addr == RK3399_SDMMC_BASE => match c.clk_sdmmc_hz() {
                        // dw_mshc on Rockchip divides clk_sdmmc by 2
                        // internally (Linux RK3288_CLKGEN_DIV).
                        Some(hz) if (200_000..=400_000_000).contains(&(hz / 2)) => hz / 2,
                        Some(hz) => {
                            warn!("{logname}: implausible clk_sdmmc {hz} Hz, assuming worst case");
                            dwmmc::CIU_HZ_FALLBACK
                        }
                        None => dwmmc::CIU_HZ_FALLBACK,
                    },
                    _ => dwmmc::CIU_HZ_FALLBACK,
                };
                if ciu_hz == dwmmc::CIU_HZ_FALLBACK {
                    warn!(
                        "{logname}: {desc}: CIU clock unknown, assuming {} Hz (card clock may end up slower than intended)",
                        dwmmc::CIU_HZ_FALLBACK
                    );
                }
                info!(
                    "{logname}: {desc}: device tree max-frequency {:?}, --max-khz {:?}",
                    node.max_frequency,
                    args.max_hz.map(|hz| hz / 1000)
                );
                let opts = dwmmc::Options {
                    pio: args.pio,
                    high_speed: args.high_speed,
                    // An explicit --max-khz overrides the device tree: U-Boot's
                    // tree for the Pinebook Pro caps the slot at 20 MHz, below
                    // high speed, while Linux's allows 150 MHz.
                    max_hz: args.max_hz.or(node.max_frequency),
                    bus_width: args.bus_width.unwrap_or(node.bus_width.unwrap_or(4)).min(4),
                    fifo_depth: node.fifo_depth,
                    sample_phase: cru
                        .clone()
                        .filter(|_| node.reg_addr == RK3399_SDMMC_BASE),
                };
                let name = format!("sdmmc{}", slots.len());
                match dwmmc::DwMmc::new(node.reg_addr, node.reg_size, ciu_hz, &opts, name.clone()) {
                    Ok(mut host) => {
                        match node.irq.as_deref().map(hw::IrqWaiter::open) {
                            Some(Ok(irq)) if host.has_dma() => {
                                info!("{logname}: {desc}: DMA completion interrupt {}", node.irq.as_deref().unwrap());
                                host.set_irq(irq);
                            }
                            Some(Err(err)) => {
                                warn!("{logname}: {desc}: cannot open interrupt: {err}; polling")
                            }
                            _ => {}
                        }
                        match common::resume::ResumeWatch::open() {
                            Ok(watch) => host.set_resume_watch(watch),
                            Err(err) => info!("{logname}: no resume notification: {err}"),
                        }
                        let detect = CardDetect::new(&node, logname, &desc);
                        slots.push(Slot {
                            id: slots.len() as u32,
                            host: Some(host),
                            detect,
                            seen: 0,
                            failed: false,
                        });
                    }
                    Err(err) => error!("{logname}: {desc}: initialization failed: {err}"),
                }
            }
            run_sd_scheme(daemon, slots, logname);
        }
        Mode::Emmc => {
            let mut disks = Vec::new();
            for node in dt::find_mmc_nodes(&fdt, EMMC_COMPATIBLE) {
                let desc = format!("{} ({:#x})", node.path_name, node.reg_addr);
                if !node.okay {
                    info!("{logname}: skipping disabled controller {desc}");
                    continue;
                }
                let base_hz = match cru.as_ref() {
                    Some(c) if args.writable => c.set_clk_emmc(200_000_000),
                    Some(c) => c.clk_emmc_hz(),
                    None => None,
                };
                info!(
                    "{logname}: {desc}: device tree max-frequency {:?}, --max-khz {:?}",
                    node.max_frequency,
                    args.max_hz.map(|hz| hz / 1000)
                );
                let phy = if args.no_phy || !node.has_phys {
                    info!("{logname}: not managing the eMMC PHY");
                    None
                } else {
                    match dt::find_emmc_phy(&fdt) {
                        Some(addr) => match sdhci::EmmcPhy::new(addr) {
                            Ok(phy) => Some(phy),
                            Err(err) => {
                                warn!("{logname}: cannot map eMMC PHY: {err}");
                                None
                            }
                        },
                        None => {
                            warn!("{logname}: no rockchip,rk3399-emmc-phy node found");
                            None
                        }
                    }
                };
                let opts = sdhci::Options {
                    bus_width: args.bus_width.unwrap_or(node.bus_width.unwrap_or(1)),
                    // As for SD, --max-khz overrides the device tree (U-Boot's
                    // tree caps the eMMC far below what Linux uses).
                    max_hz: args.max_hz.or(node.max_frequency).map(|hz| if args.high_speed { hz } else { hz.min(26_000_000) }),
                    writable: args.writable,
                    pio: args.pio,
                };
                let name = format!("emmc{}", disks.len());
                match sdhci::Sdhci::new(node.reg_addr, node.reg_size, base_hz, phy, &opts, name) {
                    Ok(mut host) => {
                        match node.irq.as_deref().map(hw::IrqWaiter::open) {
                            Some(Ok(irq)) if host.has_dma() => {
                                info!(
                                    "{logname}: {desc}: DMA completion interrupt {}",
                                    node.irq.as_deref().unwrap()
                                );
                                host.set_irq(irq);
                            }
                            Some(Err(err)) => {
                                warn!("{logname}: {desc}: cannot open interrupt: {err}; polling")
                            }
                            _ => {}
                        }
                        info!(
                            "{logname}: {desc}: eMMC ready ({}) as disk.emmc/{}: {} ({} bytes), clock {} Hz",
                            if args.writable { "read/write" } else { "read-only" },
                            disks.len(),
                            card::size_string(host.size() / card::BLOCK_SIZE as u64),
                            host.size(),
                            host.clock_hz()
                        );
                        match common::resume::ResumeWatch::open() {
                            Ok(watch) => host.set_resume_watch(watch),
                            Err(err) => info!("{logname}: no resume notification: {err}"),
                        }
                        disks.push(host);
                    }
                    Err(err) => error!("{logname}: {desc}: initialization failed: {err}"),
                }
            }
            run_scheme(daemon, "disk.emmc", disks, logname);
        }
    }
}

fn run_scheme<T: Disk>(
    daemon: daemon::Daemon,
    scheme_name: &str,
    disks: Vec<T>,
    logname: &str,
) -> ! {
    if disks.is_empty() {
        info!("{logname}: no usable devices, exiting");
        exit_quietly(daemon);
    }

    let mut scheme = DiskScheme::new(
        Some(daemon),
        scheme_name.to_string(),
        disks
            .into_iter()
            .enumerate()
            .map(|(i, disk)| (i as u32, disk))
            .collect(),
        &TrivialExecutor,
    );
    info!("{logname}: registered {scheme_name}");

    let event_queue = RawEventQueue::new().expect("rk3399-mmcd: failed to open event queue");
    event_queue
        .subscribe(scheme.event_handle().raw(), 0, EventFlags::READ)
        .expect("rk3399-mmcd: failed to subscribe to scheme events");

    libredox::call::setrens(0, 0).expect("rk3399-mmcd: failed to enter null namespace");

    for event in event_queue {
        let event = event.expect("rk3399-mmcd: event queue error");
        if event.fd == scheme.event_handle().raw() {
            if let Err(err) = TrivialExecutor.block_on(scheme.tick()) {
                error!("{logname}: scheme error: {err}");
            }
        }
    }
    process::exit(0);
}

/// Where a slot's card-detect state comes from.
enum CardDetect {
    /// A GPIO input (`cd-gpios`).
    Gpio { regs: hw::Mmio, pin: u32, active_low: bool },
    /// The controller's CDETECT input (bit 0, active low), through a
    /// mapping of its own: the controller itself lives in the scheme while
    /// a card is in.
    Controller { regs: hw::Mmio },
    /// `broken-cd`: keep trying to initialize a card while there is none.
    Poll,
}

impl CardDetect {
    fn new(node: &dt::MmcNode, logname: &str, desc: &str) -> Self {
        if node.broken_cd {
            info!("{logname}: {desc}: broken-cd, polling for cards");
            return Self::Poll;
        }
        if let Some(cd) = node.cd_gpio {
            match hw::Mmio::map(cd.bank_base, 0x100, false) {
                Ok(regs) => {
                    info!(
                        "{logname}: {desc}: card detect on GPIO {:#x} pin {} (active {})",
                        cd.bank_base,
                        cd.pin,
                        if cd.active_low { "low" } else { "high" }
                    );
                    return Self::Gpio { regs, pin: cd.pin, active_low: cd.active_low };
                }
                Err(err) => warn!("{logname}: {desc}: cannot map card-detect GPIO: {err}"),
            }
        }
        match hw::Mmio::map(node.reg_addr, 0x1000, false) {
            Ok(regs) => {
                info!("{logname}: {desc}: card detect from the controller");
                Self::Controller { regs }
            }
            Err(err) => {
                warn!("{logname}: {desc}: cannot map controller for card detect ({err}); polling");
                Self::Poll
            }
        }
    }

    /// `None` when the slot cannot tell (Poll).
    fn present(&self) -> Option<bool> {
        const GPIO_EXT_PORTA: usize = 0x50;
        const CDETECT: usize = 0x50;
        match self {
            Self::Gpio { regs, pin, active_low } => {
                let high = regs.r32(GPIO_EXT_PORTA) & (1 << pin) != 0;
                Some(high != *active_low)
            }
            Self::Controller { regs } => Some(regs.r32(CDETECT) & 1 == 0),
            Self::Poll => None,
        }
    }
}

struct Slot {
    id: u32,
    /// The controller while no card is in the scheme.
    host: Option<dwmmc::DwMmc>,
    detect: CardDetect,
    /// Consecutive polls that saw a card (debounce).
    seen: u32,
    /// The current card failed to initialize; wait for it to be removed.
    failed: bool,
}

/// Polls per second for card detect.
const DETECT_POLL_MS: i64 = 250;
/// Polls a card must be seen before it is initialized (contacts settle).
const DETECT_DEBOUNCE: u32 = 2;

fn update_slot(slot: &mut Slot, scheme: &mut DiskScheme<dwmmc::DwMmc>, logname: &str) {
    let disk = scheme.disk(slot.id);
    let inserted = disk.is_some();
    // A card can be exchanged during sleep without a visible GPIO
    // transition. Invalidate handles before debouncing the new card.
    let present = if disk.is_some_and(|d| d.replaced()) {
        Some(false)
    } else {
        slot.detect.present()
    };
    match present {
        Some(false) => {
            slot.seen = 0;
            slot.failed = false;
            if inserted {
                info!("{logname}: card removed from slot {}", slot.id);
                if let Some(mut host) = scheme.remove_disk(slot.id) {
                    host.remove_card();
                    slot.host = Some(host);
                }
            }
        }
        Some(true) | None => {
            if inserted || slot.failed {
                return;
            }
            slot.seen = slot.seen.wrapping_add(1);
            match present {
                Some(_) if slot.seen < DETECT_DEBOUNCE => return,
                // Without a detect line, try every 2 s (a failed attempt
                // takes up to 2 s itself).
                None if slot.seen % 8 != 1 && slot.seen != DETECT_DEBOUNCE + 1 => return,
                _ => {}
            }
            let Some(mut host) = slot.host.take() else {
                return;
            };
            match host.insert_card() {
                Ok(()) => {
                    info!(
                        "{logname}: SD card ready as disk.sdmmc/{}: {} ({} bytes), clock {} Hz",
                        slot.id,
                        card::size_string(host.size() / card::BLOCK_SIZE as u64),
                        host.size(),
                        host.clock_hz()
                    );
                    scheme.insert_disk(slot.id, host, &TrivialExecutor);
                }
                Err(err) => {
                    // With a detect line, retry only after the card has
                    // been taken out; when polling, retry every few seconds.
                    if present.is_some() {
                        warn!("{logname}: card in slot {} failed to initialize: {err}", slot.id);
                        slot.failed = true;
                    } else if slot.seen <= DETECT_DEBOUNCE + 1 {
                        info!("{logname}: no usable card in slot {}: {err}", slot.id);
                    }
                    host.remove_card();
                    slot.host = Some(host);
                }
            }
        }
    }
}

fn run_sd_scheme(daemon: daemon::Daemon, mut slots: Vec<Slot>, logname: &str) -> ! {
    if slots.is_empty() {
        info!("{logname}: no usable SD controllers, exiting");
        exit_quietly(daemon);
    }
    let mut scheme = DiskScheme::new(
        Some(daemon),
        "disk.sdmmc".to_string(),
        std::collections::BTreeMap::new(),
        &TrivialExecutor,
    );
    info!("{logname}: registered disk.sdmmc");
    for slot in &mut slots {
        // A card present at boot is set up at once.
        slot.seen = DETECT_DEBOUNCE;
        update_slot(slot, &mut scheme, logname);
    }

    let timer = libredox::Fd::open(
        &format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC),
        libredox::flag::O_CLOEXEC | libredox::flag::O_RDWR | libredox::flag::O_NONBLOCK,
        0,
    )
    .expect("rk3399-mmcd: no timer");
    let arm = |fd: &libredox::Fd| {
        let mut t = syscall::data::TimeSpec::default();
        if fd.read(&mut t).is_ok() {
            let ns = i64::from(t.tv_nsec) + DETECT_POLL_MS * 1_000_000;
            t.tv_sec += ns / 1_000_000_000;
            t.tv_nsec = (ns % 1_000_000_000) as i32;
            let _ = fd.write(&t);
        }
    };
    let event_queue = RawEventQueue::new().expect("rk3399-mmcd: failed to open event queue");
    event_queue
        .subscribe(scheme.event_handle().raw(), 0, EventFlags::READ)
        .expect("rk3399-mmcd: failed to subscribe to scheme events");
    event_queue
        .subscribe(timer.raw(), 1, EventFlags::READ)
        .expect("rk3399-mmcd: failed to subscribe to the timer");
    arm(&timer);

    libredox::call::setrens(0, 0).expect("rk3399-mmcd: failed to enter null namespace");

    for event in event_queue {
        let event = event.expect("rk3399-mmcd: event queue error");
        if event.user_data == 1 {
            arm(&timer);
            for slot in &mut slots {
                update_slot(slot, &mut scheme, logname);
            }
        }
        if let Err(err) = TrivialExecutor.block_on(scheme.tick()) {
            error!("{logname}: scheme error: {err}");
        }
        scheme.rescan_partitions(&TrivialExecutor);
    }
    process::exit(0);
}
