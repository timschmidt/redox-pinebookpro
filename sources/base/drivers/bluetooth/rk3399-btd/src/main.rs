//! Pinebook Pro Bluetooth: the Broadcom BCM4345C5 of the AP6256 module,
//! an HCI controller on UART0 (H4 transport, RTS/CTS flow control).
//!
//! Bring-up follows Linux hci_bcm/btbcm: power the controller with
//! BT_REG_ON, talk to its ROM at 115200 baud, download the patch RAM
//! firmware (`/usr/lib/firmware/brcm/BCM4345C5.hcd`), reset, then switch
//! both sides to the device tree's `max-speed` (1.5 Mbaud).
//!
//! `rk3399-btd` (daemon) brings the controller up and serves the
//! `bluetooth` scheme (see scheme.rs). It is also an LE host for HID
//! devices (le.rs, smp.rs, gatt.rs): a pump thread handles controller
//! traffic whenever no scheme request holds the controller. Exits quietly
//! on machines without a Broadcom UART Bluetooth node.
//!
//! `rk3399-btd --probe [--poll]` brings the controller up, prints its
//! identity and runs a BR/EDR inquiry and an LE scan.

mod a2dp;
mod avrcp;
mod board;
mod bredr;
mod gatt;
mod hci;
mod hfp;
mod hfp_at;
mod hw;
mod irq;
mod le;
mod rfcomm;
mod scheme;
mod sdpd;
mod smp;
mod uart;

use std::process;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{error, info, warn};
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::Blocking;

use crate::board::{BtNode, Fdt};
use crate::hci::{describe_version, firmware_name, fmt_addr, Hci};

const FIRMWARE_DIR: &str = "/usr/lib/firmware/brcm";
/// Baud rate of the controller's ROM and of freshly launched firmware.
const INIT_BAUD: u32 = 115_200;

pub struct Controller {
    pub hci: Hci,
    pub addr: [u8; 6],
    pub name: String,
    pub version: hci::LocalVersion,
    pub firmware: Option<String>,
    pub le: le::LeState,
    pub br: bredr::BrState,
    pub a2dp: Option<a2dp::A2dp>,
    pub avrcp: Option<avrcp::Avrcp>,
    pub hfp: Option<hfp::Hfp>,
}

pub type Shared = Arc<Mutex<Option<Controller>>>;

/// Handles controller traffic (HID reports, disconnections) between
/// scheme requests.
fn pump_thread(ctl: Shared) {
    let mut bonds = Vec::new();
    let mut last_tick = std::time::Instant::now() - Duration::from_secs(10);
    let mut ticks = 0u32;
    let mut resume = common::resume::ResumeWatch::open()
        .inspect_err(|err| info!("no resume notification: {err}"))
        .ok();
    let mut last_resume_check = std::time::Instant::now();
    loop {
        if last_resume_check.elapsed() >= Duration::from_secs(1) {
            last_resume_check = std::time::Instant::now();
            if resume.as_mut().is_some_and(|r| r.resumed() > 0) {
                restart_after_resume(&ctl);
            }
        }
        let busy = {
            let mut guard = ctl.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(c) => {
                    if last_tick.elapsed() >= Duration::from_secs(1) {
                        last_tick = std::time::Instant::now();
                        // The bond file changes rarely; reread it every 5 s.
                        if ticks % 5 == 0 {
                            bonds = smp::load_bonds();
                        }
                        ticks = ticks.wrapping_add(1);
                        c.auto_connect_tick(&bonds);
                        c.br_tick();
                    }
                    // Drain what is there, then wait briefly for more.
                    while c.pump(Duration::ZERO) {}
                    c.a2dp_tick();
                    c.hfp_tick();
                    // Shorter waits while audio streams.
                    let wait = if c.sco_streaming() {
                        2
                    } else if c.a2dp.as_ref().is_some_and(|a| a.streaming) {
                        5
                    } else {
                        20
                    };
                    c.pump(Duration::from_millis(wait));
                    c.a2dp_tick();
                    c.hfp_tick();
                    true
                }
                None => false,
            }
        };
        // Let scheme requests take the lock.
        std::thread::sleep(Duration::from_millis(if busy { 1 } else { 200 }));
    }
}

/// UART0 is in the PERILP power domain, which TF-A powers down while the
/// system is suspended: the host UART loses its baud rate and FIFO setup
/// while the controller keeps running at the firmware's speed. Power-cycle
/// the controller and bring it up again (links drop; bonded devices
/// reconnect by themselves). Nothing happens if it was powered off.
fn restart_after_resume(ctl: &Shared) {
    let mut guard = ctl.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        return;
    }
    info!("system resumed: restarting the controller");
    *guard = None;
    let result = find().and_then(|node| {
        board::power_off(&node)?;
        std::thread::sleep(Duration::from_millis(50));
        bring_up(&node, true)
    });
    match result {
        Ok(c) => *guard = Some(c),
        Err(err) => error!("restart after resume failed: {err}"),
    }
}

fn find() -> Result<BtNode, String> {
    let dtb = board::read_dtb().ok_or("no device tree")?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("bad device tree: {err:?}"))?;
    board::find_bt(&fdt).ok_or_else(|| "no Broadcom Bluetooth node on a UART".into())
}

/// Talks to the controller after power-on; it may need a moment.
fn first_reset(hci: &mut Hci) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 1..=3 {
        hci.flush_input();
        match hci.reset() {
            Ok(()) => return Ok(()),
            Err(err) => {
                warn!("HCI reset attempt {attempt}: {err}");
                last = err;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(last)
}

pub fn bring_up(bt: &BtNode, use_irq: bool) -> Result<Controller, String> {
    info!(
        "{} on UART{} ({:#x}), max-speed {}, irq {:?}",
        bt.compatible, bt.uart_index, bt.uart, bt.max_speed, bt.irq
    );
    board::apply_pinmux(&bt.pins)?;
    board::setup_uart_clock(bt.uart_index)?;
    board::power_cycle(bt, 50)?;

    let mut uart = uart::Uart::new(bt.uart, bt.uart_size, board::UART_CLOCK_HZ)?;
    uart.init(INIT_BAUD)?;
    let irq = if use_irq {
        bt.irq.as_deref().and_then(|path| {
            irq::IrqWaiter::open(path)
                .inspect_err(|err| warn!("cannot open {path}: {err}; polling"))
                .ok()
        })
    } else {
        None
    };
    let mut hci = Hci::new(uart, irq);

    first_reset(&mut hci)?;
    let rom = hci.read_local_version()?;
    let rom_name = hci.read_local_name().unwrap_or_default();
    info!("ROM: {} name {rom_name:?}", describe_version(&rom));

    let fw_name = firmware_name(&bt.compatible);
    let fw_path = format!("{FIRMWARE_DIR}/{fw_name}");
    let firmware = match std::fs::read(&fw_path) {
        Ok(fw) => {
            // Like Linux hci_bcm, download at the operating speed (about
            // 0.3 s instead of 4.5 s at 115200 baud).
            if bt.max_speed > INIT_BAUD {
                if let Err(err) = hci.set_baudrate(bt.max_speed) {
                    warn!("early baud rate change failed: {err}; downloading at {INIT_BAUD}");
                    hci.uart.set_baud(INIT_BAUD)?;
                    first_reset(&mut hci)?;
                }
            }
            let start = std::time::Instant::now();
            let records = hci.load_patchram(&fw)?;
            info!(
                "loaded {fw_path} ({} bytes, {records} records) in {} ms",
                fw.len(),
                start.elapsed().as_millis()
            );
            // The new firmware starts at the ROM's default baud rate.
            hci.uart.set_baud(INIT_BAUD)?;
            first_reset(&mut hci)?;
            Some(fw_name)
        }
        Err(err) => {
            warn!("cannot read {fw_path}: {err}; running the ROM firmware");
            None
        }
    };

    if bt.max_speed > INIT_BAUD {
        match hci.set_baudrate(bt.max_speed) {
            Ok(()) => info!("UART at {} baud", hci.uart.baud()),
            Err(err) => {
                warn!("baud rate change to {} failed: {err}", bt.max_speed);
                hci.uart.set_baud(INIT_BAUD)?;
                first_reset(&mut hci)?;
            }
        }
    }
    let version = hci.read_local_version()?;
    let addr = hci.read_bd_addr()?;
    let name = hci.read_local_name().unwrap_or_default();
    info!(
        "controller {} name {name:?}: {}",
        fmt_addr(&addr),
        describe_version(&version)
    );
    if let Some(wake) = bt.host_wakeup.as_ref() {
        if let Ok(level) = board::gpio_get(wake) {
            info!("host-wakeup line {}", if level { "asserted" } else { "idle" });
        }
    }
    let mut ctl = Controller {
        hci,
        addr,
        name,
        version,
        firmware,
        le: le::LeState::default(),
        br: bredr::BrState::default(),
        a2dp: None,
        avrcp: None,
        hfp: None,
    };
    if let Err(err) = ctl.le_init() {
        warn!("LE setup failed: {err}; no LE connections");
    }
    if let Err(err) = ctl.bredr_init() {
        warn!("BR/EDR setup failed: {err}; no classic connections");
    }
    Ok(ctl)
}

fn probe() -> Result<(), String> {
    let bt = find()?;
    let use_irq = !std::env::args().any(|a| a == "--poll");
    let mut ctl = bring_up(&bt, use_irq)?;
    println!(
        "controller {} {:?} firmware {:?}, {}, UART {} baud ({})",
        fmt_addr(&ctl.addr),
        ctl.name,
        ctl.firmware,
        describe_version(&ctl.version),
        ctl.hci.uart.baud(),
        if ctl.hci.has_irq() { "interrupts" } else { "polled" }
    );
    ctl.hci.setup_discovery()?;

    println!("BR/EDR inquiry (~5 s) ...");
    let found = ctl.hci.inquiry(4)?;
    for f in &found {
        println!("  {}", f.describe());
    }
    println!("  {} device(s)", found.len());

    println!("LE scan (5 s) ...");
    let found = ctl.hci.le_scan(Duration::from_secs(5))?;
    for f in &found {
        println!("  {} ({} reports)", f.describe(), f.reports);
    }
    println!("  {} device(s)", found.len());
    hci::log_line_errors(&ctl.hci);
    println!("probe done");
    Ok(())
}

fn setup_logging() {
    common::init();
    // BT_LOG=debug or trace (every HCI event) for troubleshooting.
    let level = match std::env::var("BT_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("trace") => log::LevelFilter::Trace,
        _ => common::output_level(),
    };
    common::setup_logging("bluetooth", "host", "rk3399-btd", level, level.max(common::file_level()));
}

fn exit_quietly(daemon: daemon::Daemon) -> ! {
    daemon.ready();
    process::exit(0);
}

fn daemon_main(daemon: daemon::Daemon) -> ! {
    setup_logging();
    let bt = match find() {
        Ok(bt) => bt,
        Err(err) => {
            info!("rk3399-btd: {err}, exiting");
            exit_quietly(daemon);
        }
    };
    // Bringing the controller up takes a while; don't hold up the boot.
    daemon.ready();
    let ctl = bring_up(&bt, true);
    if let Err(err) = ctl.as_ref() {
        error!("rk3399-btd: bring-up failed: {err}");
    }
    let (ctl, last_error) = match ctl {
        Ok(c) => (Some(c), None),
        Err(e) => (None, Some(e)),
    };
    let shared: Shared = Arc::new(Mutex::new(ctl));
    {
        let shared = shared.clone();
        std::thread::spawn(move || pump_thread(shared));
    }
    let mut bluetooth = scheme::BtScheme::new(bt, true, shared, last_error);

    let socket = match Socket::create() {
        Ok(s) => s,
        Err(err) => {
            error!("rk3399-btd: failed to create scheme socket: {err}");
            process::exit(1);
        }
    };
    if let Err(err) = register_sync_scheme(&socket, "bluetooth", &mut bluetooth) {
        error!("rk3399-btd: failed to register the bluetooth scheme: {err}");
        process::exit(1);
    }
    // No null namespace: HID devices get a usbhidd process, pairing needs
    // /scheme/rand and the bond file.
    info!("rk3399-btd: registered scheme bluetooth");
    let Err(err) = Blocking::new(&socket, 16).process_requests_blocking(bluetooth);
    error!("rk3399-btd: scheme error: {err}");
    process::exit(1);
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--probe") {
        setup_logging();
        if let Err(err) = probe() {
            error!("probe failed: {err}");
            println!("probe failed: {err}");
            process::exit(1);
        }
        return;
    }
    daemon::Daemon::new(daemon_main);
}
