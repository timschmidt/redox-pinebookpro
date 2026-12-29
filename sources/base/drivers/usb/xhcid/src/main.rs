//! The eXtensible Host Controller Interface (XHCI) Daemon
//!
//! This crate provides the executable xhcid daemon that implements the driver for interacting with
//! a PCIe XHCI device
//!
//! XHCI is a standard for the USB Host Controller interface specified by Intel that provides a
//! common register interface for systems to use to interact with the Universal Serial Bus (USB)
//! subsystem.
//!
//! USB consists of three types of devices: The Host Controller/Root Hub, USB Hubs, and Endpoints.
//! Endpoints represent actual devices connected to the USB fabric. USB Hubs are intermediaries
//! between the Host Controller and the endpoints that report when devices have been connected/disconnected.
//! The Host Controller provides the interface to the USB subsystem that software running on the
//! system's CPU can interact with. It's a tree-like structure, which the Host Controller enumerating
//! and addressing all the hubs and endpoints in the tree. Data then flows through the fabric
//! using the USB protocol (2.0 or 3.2) as packets. Hubs have multiple ports that endpoints can
//! connect to, and they notify the Host Controller/Root Hub when devices are hot plugged or removed.
//!
//! This documentation will refer directly to the relevant standards, which are as follows:
//!
//! - XHCI  - [eXtensible Host Controller Interface for Universal Serial Bus (xHCI) Requirements Specification](https://www.intel.com/content/dam/www/public/us/en/documents/technical-specifications/extensible-host-controler-interface-usb-xhci.pdf)
//! - USB2  - [Universal Serial Bus Specification](https://www.usb.org/document-library/usb-20-specification)
//! - USB32 - [Universal Serial Bus 3.2 Specification Revision 1.1](https://usb.org/document-library/usb-32-revision-11-june-2022)
//!
#![allow(warnings)]

#[macro_use]
extern crate bitflags;

use std::sync::Arc;

use common::resume::DeviceAccess;
use common::MemoryType;
use pcid_interface::irq_helpers::InterruptVector;
use pcid_interface::PciFunctionHandle;
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::Blocking;

use crate::xhci::{Host, InterruptMethod, Power, Xhci};

// Declare as pub so that no warnings appear due to parts of the interface code not being used by
// the driver. Since there's also a dedicated crate for the driver interface, those warnings don't
// mean anything.
pub mod driver_interface;

mod platform;
mod tcphy;
mod usb;
mod xhci;

fn get_int_method(
    pcid_handle: &PciFunctionHandle,
    name: &str,
) -> (Option<InterruptVector>, InterruptMethod) {
    // Use the same level-triggered event path as a platform controller.
    // Other architectures keep polling until their MSI path is ready.
    #[cfg(target_arch = "aarch64")]
    if !common::driver_disabled("xhcid-irq") {
        if let Some(line) = pcid_handle.config().func.legacy_interrupt_line {
            match line.try_irq_handle(&format!("usb.{name}")) {
                Ok(file) => return (Some(InterruptVector::from_line(file)), InterruptMethod::Intx),
                Err(err) => log::warn!("cannot open interrupt {line}: {err}; polling"),
            }
        }
    }
    log::info!("usb.{name}: polling event ring");
    (None, InterruptMethod::Polling)
}

//TODO: cleanup CSZ support
fn daemon_with_context_size<const N: usize>(
    daemon: daemon::Daemon,
    mut pcid_handle: PciFunctionHandle,
    startup: (Arc<Power>, DeviceAccess),
) -> ! {
    let pci_config = pcid_handle.config();

    let mut name = pci_config.func.name();
    name.push_str("_xhci");

    common::setup_logging(
        "usb",
        "host",
        &name,
        common::output_level(),
        common::file_level(),
    );

    log::debug!("XHCI PCI CONFIG: {:?}", pci_config);

    let address = unsafe { pcid_handle.map_bar(0, MemoryType::Uncacheable) }
        .ptr
        .as_ptr()
        .expose_provenance();

    let (irq_file, interrupt_method) = get_int_method(&pcid_handle, &name);

    log::info!("XHCI {}", pci_config.func.display());

    run::<N>(daemon, name, address, interrupt_method, irq_file, Some(pcid_handle), startup)
}

/// Threads serving the scheme, i.e. transfers that can be pending at once.
const SCHEME_THREADS: usize = 8;

fn run<const N: usize>(
    daemon: daemon::Daemon,
    name: String,
    address: usize,
    interrupt_method: InterruptMethod,
    irq_file: Option<InterruptVector>,
    pcid_handle: Option<PciFunctionHandle>,
    (power, access): (Arc<Power>, DeviceAccess),
) -> ! {
    let scheme_name = format!("usb.{}", name);
    let socket = Arc::new(Socket::create().expect("xhcid: failed to create usb scheme"));
    // One request per thread: a transfer can wait for the device for good
    // (bulk and interrupt IN endpoints, e.g. a network adapter without a
    // link), and the other threads keep serving everything else meanwhile.
    let handler = Blocking::new(socket.clone(), 1);

    let controller = Xhci::<N>::new(scheme_name.clone(), address, interrupt_method, pcid_handle, power)
        .expect("xhcid: failed to allocate device");
    let hci = Arc::new(Host::new(controller));
    register_sync_scheme(handler.socket(), &scheme_name, &mut &*hci)
        .expect("xhcid: failed to register scheme to namespace");

    daemon.ready();

    hci.start(irq_file, access);

    for i in 1..SCHEME_THREADS {
        let socket = socket.clone();
        let hci = hci.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("scheme{i}"))
            .spawn(move || {
                Blocking::new(socket, 1)
                    .process_requests_blocking(&*hci)
                    .expect("xhcid: failed to process requests");
            });
        if let Err(err) = spawned {
            log::warn!("xhcid: cannot start scheme thread {i}: {err}");
            break;
        }
    }

    handler
        .process_requests_blocking(&*hci)
        .expect("xhcid: failed to process requests");
}

/// `xhcid --dt [address]`: DWC3 controllers from the device tree.
fn platform_daemon(daemon: daemon::Daemon) -> ! {
    common::init();
    if common::driver_disabled("xhcid") {
        println!("xhcid: disabled by DRIVER_DISABLE in the boot environment");
        daemon.ready();
        std::process::exit(0);
    }
    let Some(controller) = platform::select_controller() else {
        println!("xhcid: no enabled DWC3 host controller in the device tree");
        daemon.ready();
        std::process::exit(0);
    };
    let name = format!("{:x}_xhci", controller.phys);
    common::setup_logging("usb", "host", &name, common::output_level(), common::file_level());
    let startup = Power::open(Some(controller));
    let controller = startup.0.controller.as_ref().unwrap();
    // Keep the controller mapped for run() and all its scheme workers.
    let regs = match platform::dwc3_host_init(controller) {
        Ok(regs) => regs,
        Err(err) => {
            log::error!("{err}");
            daemon.ready();
            std::process::exit(1);
        }
    };
    let address = regs.as_ptr().expose_provenance();
    platform::watch_typec(startup.0.clone());
    // The controller's interrupt line from the device tree, unless disabled
    // (`DRIVER_DISABLE=xhcid-irq` polls the event ring instead).
    let irq = controller
        .irq
        .as_deref()
        .filter(|_| !common::driver_disabled("xhcid-irq"))
        .and_then(|path| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .open(path)
                .inspect(|_| log::info!("using interrupt {path}"))
                .inspect_err(|err| log::warn!("cannot open interrupt {path}: {err}; polling"))
                .ok()
        })
        .map(InterruptVector::from_line);
    let method = if irq.is_some() {
        InterruptMethod::Intx
    } else {
        InterruptMethod::Polling
    };
    let cap = unsafe { &mut *(address as *mut xhci::CapabilityRegs) };
    if cap.csz() {
        run::<{ xhci::CONTEXT_64 }>(daemon, name, address, method, irq, None, startup)
    } else {
        run::<{ xhci::CONTEXT_32 }>(daemon, name, address, method, irq, None, startup)
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--dt") {
        daemon::Daemon::new(platform_daemon);
    }
    pcid_interface::pci_daemon(daemon);
}

fn daemon(daemon: daemon::Daemon, mut pcid_handle: PciFunctionHandle) -> ! {
    let startup = Power::open(None);
    let address = unsafe { pcid_handle.map_bar(0, MemoryType::Uncacheable) }
        .ptr
        .as_ptr()
        .expose_provenance();
    let cap = unsafe { &mut *(address as *mut xhci::CapabilityRegs) };
    if cap.csz() {
        daemon_with_context_size::<{ xhci::CONTEXT_64 }>(daemon, pcid_handle, startup)
    } else {
        daemon_with_context_size::<{ xhci::CONTEXT_32 }>(daemon, pcid_handle, startup)
    }
}
