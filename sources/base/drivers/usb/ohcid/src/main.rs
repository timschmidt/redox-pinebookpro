//! ohcid: OHCI (USB 1.1) and EHCI (USB 2.0) host controllers on device tree and PCI.
//!
//! Usage: `ohcid [<controller physical address in hex>]`, or `ohcid --pci` via pcid.
//!
//! Controllers are found in `/scheme/kernel.dtb` as nodes compatible with "generic-ohci" or
//! "generic-ehci" whose status is okay (or absent). With an address argument only that
//! controller is driven. Without an argument, one child `ohcid <address>` is started (and
//! waited for until ready) for every controller but the last, which this process drives. EHCI
//! controllers come first: they claim the root ports (CONFIGFLAG) and hand full/low speed
//! devices over to their companion OHCI controllers, which therefore start afterwards.
//! `DRIVER_DISABLE=ehcid` leaves the EHCI controllers alone (everything then runs at full
//! speed on OHCI).
//!
//! Each controller gets a scheme `usb.<address>_ohci` / `usb.<address>_ehci` speaking the
//! xhcid protocol, so the class drivers (usbhidd, usbhubd, usbscsid) from xhcid's drivers.toml
//! are spawned for enumerated devices and work unchanged.

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::process;
use std::time::{Duration, Instant};

use common::resume::{DeviceAccess, DevicePower};
use event::{user_data, EventQueue};
use fdt::Fdt;
use log::{error, info, warn};
use pcid_interface::{PciBar, PciFunctionHandle};
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::ReadinessBased;
use syscall::TimeSpec;

mod drivers;
mod ehci;
mod hc;
mod hcd;
mod ohci;
mod phy;
mod regs;
mod scheme;

/// Only the operational registers (< 0x100) are used.
const MMIO_MAP_SIZE: usize = 0x1000;
/// Root hub ports are checked for connect/disconnect this often.
const ROOT_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Deferred (blocked) transfers are re-checked this often.
const TRANSFER_POLL_INTERVAL: Duration = Duration::from_millis(1);
/// Transfer polling when completions raise an interrupt (a safety net).
const TRANSFER_POLL_FALLBACK: Duration = Duration::from_millis(50);
/// Running isochronous streams are collected at least this often (their rings hold 64 ms).
const ISO_POLL_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Ehci,
    Ohci,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Ehci => "ehci",
            Kind::Ohci => "ohci",
        }
    }
}

#[derive(Clone, Debug)]
struct Controller {
    kind: Kind,
    phys: usize,
    size: usize,
    phy: Option<phy::HostPhy>,
    /// `/scheme/irq/phandle-…` path of the controller's interrupt.
    irq: Option<String>,
}

impl Controller {
    fn power_on(&self, pci: &mut Option<PciFunctionHandle>) -> Result<(), String> {
        if let Some(handle) = pci {
            return handle.verify_dma_bar(0).map_err(|err| err.to_string());
        }
        self.phy.map_or(Ok(()), phy::HostPhy::power_on)
    }
}

fn find_controllers() -> Result<Vec<Controller>, String> {
    let dtb = std::fs::read("/scheme/kernel.dtb")
        .or_else(|_| std::fs::read("kernel.dtb:"))
        .map_err(|err| format!("failed to read device tree: {}", err))?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("failed to parse device tree: {}", err))?;
    let rk3399 = fdt
        .root()
        .compatible()
        .all()
        .any(|c| c == "rockchip,rk3399");

    let mut controllers = Vec::new();
    for (kind, node) in fdt
        .all_compatible(&["generic-ehci"])
        .map(|n| (Kind::Ehci, n))
        .chain(fdt.all_compatible(&["generic-ohci"]).map(|n| (Kind::Ohci, n)))
    {
        let name = node.name();
        let okay = node
            .property::<fdt::properties::Status>()
            .is_none_or(|status| status.is_okay());
        let Some(reg) = node.reg() else {
            eprintln!("ohcid: {:?} has no reg property", name);
            continue;
        };
        let Some(Ok(entry)) = reg.iter::<usize, usize>().next() else {
            eprintln!("ohcid: {:?} has an invalid reg property", name);
            continue;
        };
        let mut phys = entry.address;
        // Translate through the parent bus ranges, if any (not needed on RK3399).
        if let Some(ranges) = node.parent().and_then(|parent| parent.ranges()) {
            if let Some(range) = ranges
                .iter::<usize, usize, usize>()
                .filter_map(|r| r.ok())
                .find(|r| r.child_bus_address <= phys && phys - r.child_bus_address < r.len)
            {
                phys = range.parent_bus_address + (phys - range.child_bus_address);
            }
        }
        println!(
            "ohcid: found {:?} at {:#x} (size {:#x}), {}",
            name,
            phys,
            entry.len,
            if okay { "enabled" } else { "disabled" }
        );
        if kind == Kind::Ehci && common::driver_disabled("ehcid") {
            println!("ohcid: EHCI disabled by DRIVER_DISABLE, leaving {:?} alone", name);
            continue;
        }
        if okay {
            controllers.push(Controller {
                kind,
                phys,
                size: entry.len,
                phy: if rk3399 { phy::HostPhy::rk3399(phys) } else { None },
                irq: irq_path(&fdt, &node),
            });
        }
    }
    Ok(controllers)
}

/// The kernel IRQ scheme path for a node's first interrupt: its
/// `interrupts` cells under the `interrupt-parent` phandle (the node's own
/// or the root's).
type DtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);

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

fn main() {
    if env::args().nth(1).as_deref() == Some("--pci") {
        pcid_interface::pci_daemon(pci_main);
    }
    daemon::Daemon::new(daemon_main);
}

fn pci_main(daemon: daemon::Daemon, handle: PciFunctionHandle) -> ! {
    let func = handle.config().func;
    let id = func.full_device_id;
    let kind = match (id.class, id.subclass, id.interface) {
        (0x0c, 3, 0x10) => Kind::Ohci,
        (0x0c, 3, 0x20) => Kind::Ehci,
        _ => {
            eprintln!("ohcid: unsupported PCI function {}", func.display());
            process::exit(1);
        }
    };
    if common::driver_disabled("ohcid") || (kind == Kind::Ehci && common::driver_disabled("ehcid")) {
        daemon.ready();
        process::exit(0);
    }
    let (phys, size) = match func.bars[0] {
        bar @ (PciBar::Memory32 { .. } | PciBar::Memory64 { .. }) => bar.expect_mem(),
        _ => {
            eprintln!("ohcid: missing memory BAR0");
            process::exit(1);
        }
    };
    if phys == 0 || size < 0x100 {
        eprintln!("ohcid: unusable BAR0 {phys:#x}+{size:#x}");
        process::exit(1);
    }
    let controller = Controller {
        kind,
        phys,
        size,
        phy: None,
        irq: None,
    };
    run(daemon, controller, Some(handle))
}

fn daemon_main(daemon: daemon::Daemon) -> ! {
    common::init();

    if common::driver_disabled("ohcid") {
        println!("ohcid: disabled by DRIVER_DISABLE in the boot environment");
        daemon.ready();
        process::exit(0);
    }

    let arg = env::args().nth(1);
    let mut controllers = match find_controllers() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("ohcid: {}", err);
            Vec::new()
        }
    };

    let controller = match arg {
        Some(arg) => {
            let phys = match usize::from_str_radix(arg.trim_start_matches("0x"), 16) {
                Ok(phys) => phys,
                Err(err) => {
                    eprintln!("ohcid: invalid controller address {:?}: {}", arg, err);
                    process::exit(1);
                }
            };
            match controllers.iter().find(|c| c.phys == phys) {
                Some(c) => c.clone(),
                None => {
                    eprintln!(
                        "ohcid: {:#x} is not an enabled generic-ohci node, using it anyway",
                        phys
                    );
                    Controller {
                        kind: Kind::Ohci,
                        phys,
                        size: MMIO_MAP_SIZE,
                        phy: None,
                        irq: None,
                    }
                }
            }
        }
        None => {
            // EHCI controllers first (see the module documentation).
            controllers.sort_by_key(|c| (c.kind, c.phys));
            let Some(last) = controllers.pop() else {
                eprintln!("ohcid: no enabled generic-ohci/ehci controller in the device tree");
                daemon.ready();
                process::exit(0);
            };
            // One process per controller: start the others as children.
            let exe = env::args()
                .next()
                .filter(|a| a.starts_with('/'))
                .or_else(|| env::current_exe().ok().map(|p| p.display().to_string()))
                .unwrap_or_else(|| "/usr/lib/drivers/ohcid".to_string());
            for other in controllers.iter() {
                let mut cmd = process::Command::new(&exe);
                cmd.arg(format!("{:x}", other.phys));
                println!("ohcid: starting {:?}", cmd);
                #[allow(deprecated, reason = "no other way to start a sibling daemon yet")]
                daemon::Daemon::spawn(cmd);
            }
            last
        }
    };

    run(daemon, controller, None)
}

fn run(daemon: daemon::Daemon, controller: Controller, mut pci: Option<PciFunctionHandle>) -> ! {
    let prefix = match pci.as_ref() {
        Some(handle) => handle.config().func.name(),
        None => format!("{:x}", controller.phys),
    };
    let name = format!("{prefix}_{}", controller.kind.name());
    common::setup_logging(
        "usb",
        "host",
        &name,
        common::output_level(),
        common::file_level(),
    );
    info!(
        "{} controller at {:#x} (reg size {:#x})",
        controller.kind.name().to_uppercase(),
        controller.phys,
        controller.size
    );

    let power = DevicePower::open().unwrap_or_else(|err| {
        error!("cannot monitor controller power: {err}");
        process::exit(1)
    });
    let startup = power.acquire().unwrap_or_else(|err| {
        error!("cannot acquire controller: {err}");
        process::exit(1)
    });
    if let Err(err) = controller.power_on(&mut pci) {
        error!("cannot prepare the controller: {err}");
        process::exit(1);
    }

    // Retain the pcid channel or physical mapping through the controller
    // loop, including every reset. Both transports use device memory.
    let registers;
    let base = if let Some(handle) = &mut pci {
        // SAFETY: the driver owns this function and checked BAR0 above.
        unsafe { handle.map_bar(0, common::MemoryType::DeviceMemory) }
            .ptr
            .as_ptr()
    } else {
        let map_size = controller.size.clamp(0x100, MMIO_MAP_SIZE);
        registers = common::PhysBorrowed::map(
            controller.phys,
            map_size,
            common::Prot::RW,
            common::MemoryType::DeviceMemory,
        )
        .unwrap_or_else(|err| {
            error!("failed to map registers at {:#x}: {}", controller.phys, err);
            process::exit(1)
        });
        registers.as_ptr().cast::<u8>()
    };
    let fail = |what: &str, err: syscall::Error| -> ! {
        error!("failed to {}: {}", what, err);
        process::exit(1);
    };
    match controller.kind {
        Kind::Ohci => {
            let regs = unsafe { regs::Regs::new(base) };
            let mut hc =
                hc::Hc::new(regs).unwrap_or_else(|err| fail("allocate controller memory", err));
            if let Err(err) = hc.start() {
                fail("start controller", err);
            }
            serve(daemon, &controller, name, hc, power, startup, pci)
        }
        Kind::Ehci => {
            let mut hc = unsafe { ehci::Hc::new(base) }
                .unwrap_or_else(|err| fail("allocate controller memory", err));
            if let Err(err) = hc.start() {
                fail("start controller", err);
            }
            serve(daemon, &controller, name, hc, power, startup, pci)
        }
    }
}

fn serve<H: hcd::HostController>(
    daemon: daemon::Daemon,
    controller: &Controller,
    name: String,
    hc: H,
    power: DevicePower,
    startup: DeviceAccess,
    mut pci: Option<PciFunctionHandle>,
) -> ! {
    let scheme_name = format!("usb.{}", name);
    let drivers_config = drivers::DriversConfig::load();
    let ohci = ohci::Ohci::new(hc, scheme_name.clone(), drivers_config);
    let mut scheme = scheme::OhciScheme::new(ohci);

    let socket = Socket::nonblock().expect("ohcid: failed to create scheme socket");
    let mut readiness = ReadinessBased::new(Box::new(socket), 16);
    register_sync_scheme(readiness.socket(), &scheme_name, &mut scheme)
        .expect("ohcid: failed to register scheme");
    info!("registered scheme {}", scheme_name);

    // Completion interrupts, if the controller has an IRQ line; transfers
    // are then only polled as a fallback.
    let mut irq_file = controller.irq.as_ref().and_then(|path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)
            .inspect(|_| info!("using interrupt {path}"))
            .inspect_err(|err| warn!("cannot open interrupt {path}: {err}; polling"))
            .ok()
    });
    if let Some(line) = pci.as_ref().and_then(|h| h.config().func.legacy_interrupt_line) {
        irq_file = line
            .try_irq_handle(&scheme_name)
            .inspect_err(|err| warn!("cannot open PCI interrupt: {err}; polling"))
            .ok();
    }
    if irq_file.is_some() {
        scheme.ohci.hc.enable_completion_interrupt();
    }
    let transfer_poll = if irq_file.is_some() {
        TRANSFER_POLL_FALLBACK
    } else {
        TRANSFER_POLL_INTERVAL
    };

    user_data! {
        enum Source {
            Scheme,
            Timer,
            Irq,
        }
    }
    let event_queue = EventQueue::<Source>::new().expect("ohcid: failed to create event queue");
    event_queue
        .subscribe(
            readiness.socket().inner().raw(),
            Source::Scheme,
            event::EventFlags::READ,
        )
        .expect("ohcid: failed to watch scheme socket");
    let mut timer = Timer::new();
    event_queue
        .subscribe(
            timer.file.as_raw_fd() as usize,
            Source::Timer,
            event::EventFlags::READ,
        )
        .expect("ohcid: failed to watch timer");
    if let Some(file) = irq_file.as_ref() {
        event_queue
            .subscribe(file.as_raw_fd() as usize, Source::Irq, event::EventFlags::READ)
            .expect("ohcid: failed to watch interrupt");
    }

    daemon.ready();

    let mut generation = startup.generation();
    drop(startup);
    let mut pending_irq = None;
    let mut reported_irq = None;
    let mut retry_at = None;
    let mut next_root_poll = Instant::now();
    timer.arm(Duration::ZERO);
    loop {
        let event = event_queue
            .next_event()
            .expect("ohcid: failed to get next event");
        match event.user_data {
            Source::Timer => timer.fired(),
            Source::Irq => {
                if let Some(file) = irq_file.as_mut() {
                    let mut count = [0u8; size_of::<usize>()];
                    if file.read(&mut count).unwrap_or(0) == count.len() {
                        pending_irq = Some(count);
                    }
                }
            }
            Source::Scheme => {}
        }
        // The first event on wake can be a transfer or IRQ, not just
        // a root-port timer. Wait outside the inhibitor, then hold it
        // through the entire batch, including deferred requests.
        let access = loop {
            match power.acquire() {
                Ok(access) => break access,
                Err(err) => {
                    error!("cannot check controller power: {err}");
                    std::thread::sleep(ROOT_POLL_INTERVAL);
                }
            }
        };
        let now = Instant::now();
        if generation != access.generation() && retry_at.is_none_or(|t| now >= t) {
            match scheme.restore(|| controller.power_on(&mut pci)) {
                Ok(()) => {
                    if irq_file.is_some() {
                        scheme.ohci.hc.enable_completion_interrupt();
                    }
                    generation = access.generation();
                    retry_at = None;
                    next_root_poll = now;
                    info!("{scheme_name}: host controller restored for resume {generation}");
                }
                Err(err) => {
                    error!("controller offline after resume: {err}");
                    retry_at = Some(Instant::now() + Duration::from_secs(1));
                }
            }
        }
        if retry_at.is_none() {
            if let (Some(file), Some(count)) = (irq_file.as_mut(), pending_irq.take()) {
                let completed = scheme.ohci.hc.clear_completion_interrupt();
                let _ = file.write(&count);
                if completed && reported_irq != Some(generation) {
                    reported_irq = Some(generation);
                    info!("{scheme_name}: completion interrupt in generation {generation}");
                }
            }
        }
        // The socket is non-blocking; read on every wake-up in case requests were left over
        // from an earlier batch.
        readiness
            .read_and_process_requests(&mut scheme)
            .expect("ohcid: failed to process scheme requests");

        if retry_at.is_none() && Instant::now() >= next_root_poll {
            scheme.ohci.poll_root_ports();
            scheme.ohci.reap_drivers();
            next_root_poll = Instant::now() + ROOT_POLL_INTERVAL;
        }

        // Retry deferred transfer requests; `would_block` is set again by every request that is
        // still waiting for the controller.
        scheme.ohci.would_block = false;
        readiness
            .poll_all_requests(&mut scheme)
            .expect("ohcid: failed to poll requests");
        readiness
            .write_responses()
            .expect("ohcid: failed to write scheme responses");

        if let Some(retry) = retry_at {
            // The scheme can reject calls while offline. Do not advance
            // the saved generation, inspect DMA or unmask a stale IRQ.
            timer.arm(retry.saturating_duration_since(Instant::now()));
            continue;
        }

        // Isochronous streams are collected on every wake-up (their completion interrupt
        // comes every few frames) and at least every ISO_POLL_INTERVAL.
        let iso = scheme.ohci.poll_iso();
        if iso {
            readiness
                .poll_all_requests(&mut scheme)
                .expect("ohcid: failed to poll requests");
            readiness
                .write_responses()
                .expect("ohcid: failed to write scheme responses");
        }

        let mut delay = if scheme.ohci.would_block {
            transfer_poll
        } else {
            next_root_poll.saturating_duration_since(Instant::now())
        };
        if iso {
            delay = delay.min(ISO_POLL_INTERVAL);
        }
        timer.arm(delay);
    }
}

/// A one-shot timer on `/scheme/time` (each write registers one wake-up event).
struct Timer {
    file: File,
    armed: Option<Duration>,
}

impl Timer {
    fn new() -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(syscall::O_NONBLOCK as i32)
            .open(format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC))
            .expect("ohcid: failed to open /scheme/time");
        Self { file, armed: None }
    }

    fn now(&mut self) -> Duration {
        let mut time = TimeSpec::default();
        if let Err(err) = self.file.read(&mut time) {
            warn!("failed to read time: {}", err);
        }
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    /// Makes sure a timer event fires no later than `delay` from now.
    fn arm(&mut self, delay: Duration) {
        let now = self.now();
        let deadline = now + delay;
        if let Some(armed) = self.armed {
            if armed > now && armed <= deadline {
                return;
            }
        }
        let time = TimeSpec {
            tv_sec: deadline.as_secs() as i64,
            tv_nsec: deadline.subsec_nanos() as i32,
        };
        if let Err(err) = self.file.write(&time) {
            error!("failed to arm timer: {}", err);
            return;
        }
        self.armed = Some(deadline);
    }

    fn fired(&mut self) {
        let now = self.now();
        if self.armed.is_some_and(|armed| armed <= now) {
            self.armed = None;
        }
    }
}
