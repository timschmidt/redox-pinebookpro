//! Pinebook Pro (Rockchip RK3399) power daemon.
//!
//! `rk3399-powerd [--no-set-clock]` or a foreground `--check-wake` / `--check-timeout` test
//!
//! - Drives the rk3x I2C controllers by polling.
//! - Reads the RK808 PMIC RTC at startup and sets the system clock from it
//!   (unless `--no-set-clock`, or the RTC time is invalid/unset).
//! - Reads the CW2015 fuel gauge (waking it from sleep if needed).
//! - Reads the DC-in detect GPIO (`gpio-charger`).
//! - Reads the CPU temperature (TSADC) every two seconds, scales the CPU
//!   clusters' frequency and voltage with it (full speed below 70 C), and
//!   powers the board off if it stays at the critical temperature.
//! - Controls the panel backlight (PWM0 duty cycle).
//! - Serves `/scheme/power/{ac,backlight,battery,rtc,thermal,poweroff}`.
//! - Powers the board off through the RK808 when the kernel stops
//!   (`shutdown`), via the kernel's kstop handle.
//!
//! Hardware is located through `/scheme/kernel.dtb`, with hardcoded
//! Pinebook Pro fallbacks only when the machine is a Pinebook Pro. Missing
//! hardware is logged and never blocks boot: readiness is always signalled.

use std::ops::ControlFlow;
use std::process;

use event::{EventFlags, RawEventQueue};
use syscall::flag::{AcpiVerb, CallFlags};

use log::{error, info, warn};
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::Blocking;

mod backlight;
mod keys;
mod charger;
mod cpufreq;
mod cw2015;
mod display;
mod dptx;
mod dt;
mod i2c;
mod mmio;
mod rk808;
mod scheme;
mod soc;
mod thermal;
mod time;
mod typec;
mod wake;

use dt::Fdt;

const RK808_COMPATIBLE: &[&str] = &["rockchip,rk808"];
const CW2015_COMPATIBLE: &[&str] = &["cellwise,cw2015"];
const PBP_COMPATIBLE: &[&str] = &["pine64,pinebook-pro"];
const RK3399_COMPATIBLE: &[&str] = &["rockchip,rk3399"];

/// Pinebook Pro fallbacks (rk3399-pinebook-pro.dts).
const PBP_RK808: (usize, u8) = (soc::I2C0.base, 0x1b);
const PBP_CW2015: (usize, u8) = (soc::I2C4.base, 0x62);
/// dc-charger: gpios = <&gpio4 RK_PD0 GPIO_ACTIVE_LOW>
const PBP_DC_DET: dt::GpioLine = dt::GpioLine {
    bank: 4,
    base: dt::RK3399_GPIO_BASES[4],
    pin: 24,
    active_low: true,
};

/// Target SCL rate. Both PMU-domain buses are run at standard mode.
const BUS_HZ: u64 = 100_000;

fn main() {
    if let Some(check) = std::env::args_os()
        .skip(1)
        .find(|a| a.to_string_lossy().starts_with("--check-"))
    {
        if std::env::args_os().len() != 2 {
            eprintln!("a foreground check must be used alone");
            process::exit(2);
        }
        let check = match check.to_str() {
            Some("--check-wake") => wake::check,
            Some("--check-timeout") => wake::check_timeout,
            _ => {
                eprintln!("expected --check-wake or --check-timeout");
                process::exit(2);
            }
        };
        if let Err(err) = check_wake(check) {
            eprintln!("rk3399-powerd: {err}");
            process::exit(1);
        }
        return;
    }
    daemon::Daemon::new(daemon_main);
}

fn has_power_key(keys: &[dt::GpioKey]) -> bool {
    keys.iter().any(|key| {
        key.input_type == dt::EV_KEY && key.code == keys::KEY_POWER
            && key.line.bank == 0 && key.line.base == wake::GPIO0_BASE
            && key.line.pin == wake::POWER_PIN && key.line.active_low
    })
}

fn check_wake(check: fn() -> Result<(), String>) -> Result<(), String> {
    let dtb = dt::read_dtb().ok_or("missing device tree")?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("bad device tree: {err}"))?;
    if !dt::machine_is(&fdt, RK3399_COMPATIBLE)
        || !dt::machine_is(&fdt, PBP_COMPATIBLE)
        || !has_power_key(&dt::find_gpio_keys(&fdt))
    {
        return Err("expected a Pinebook Pro with a GPIO0_A5 power key".into());
    }
    common::init();
    check()
}

fn exit_quietly(daemon: daemon::Daemon) -> ! {
    daemon.ready();
    process::exit(0);
}

fn daemon_main(daemon: daemon::Daemon) -> ! {
    if common::driver_disabled("rk3399-powerd") {
        println!("rk3399-powerd: disabled by DRIVER_DISABLE in the boot environment");
        exit_quietly(daemon);
    }
    common::setup_logging(
        "misc",
        "power",
        "rk3399-powerd",
        common::output_level(),
        common::file_level(),
    );

    let mut set_clock = true;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--no-set-clock" => set_clock = false,
            other => warn!("rk3399-powerd: ignoring unknown argument {other}"),
        }
    }

    let Some(dtb) = dt::read_dtb() else {
        info!("rk3399-powerd: no device tree, exiting");
        exit_quietly(daemon);
    };
    let fdt = match Fdt::new_unaligned(&dtb) {
        Ok(fdt) => fdt,
        Err(err) => {
            error!("rk3399-powerd: failed to parse device tree: {err}");
            exit_quietly(daemon);
        }
    };
    if !dt::machine_is(&fdt, RK3399_COMPATIBLE) {
        info!("rk3399-powerd: not an RK3399 machine, exiting");
        exit_quietly(daemon);
    }
    let is_pbp = dt::machine_is(&fdt, PBP_COMPATIBLE);
    info!(
        "rk3399-powerd: RK3399 machine{}",
        if is_pbp { " (Pinebook Pro)" } else { "" }
    );

    common::init();

    let grf_base =
        dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-grf").unwrap_or(soc::GRF_DEFAULT_BASE);
    let cru_base =
        dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-cru").unwrap_or(soc::CRU_DEFAULT_BASE);
    let soc = soc::Soc::new(
        dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-pmucru")
            .unwrap_or(soc::PMUCRU_DEFAULT_BASE),
        cru_base,
        dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-pmugrf")
            .unwrap_or(soc::PMUGRF_DEFAULT_BASE),
        grf_base,
    );

    // TSADC (CPU temperature) for the over-temperature guard.
    let tsadc = {
        let base = dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-tsadc")
            .unwrap_or(thermal::TSADC_DEFAULT_BASE);
        match thermal::Tsadc::new(cru_base, grf_base, base) {
            Ok(tsadc) => {
                match tsadc.cpu_milli_c() {
                    Some(t) => info!("TSADC: CPU at {}.{} C", t / 1000, (t % 1000) / 100),
                    None => warn!("TSADC: no valid CPU temperature reading"),
                }
                Some(tsadc)
            }
            Err(err) => {
                warn!("TSADC: {err}");
                None
            }
        }
    };

    // RK808 PMIC (RTC, power off)
    let pmic = locate(&fdt, "RK808", RK808_COMPATIBLE, is_pbp.then_some(PBP_RK808)).and_then(
        |(bus, addr)| {
            let i2c = setup_bus(&soc, &bus)?;
            let chip = rk808::Rk808::new(addr);
            chip.log_state(&i2c);
            chip.enable_always_on_ldos(&i2c, &dt::rk808_always_on_ldos(&fdt, RK808_COMPATIBLE));
            chip.enable_always_on_switches(
                &i2c,
                &dt::rk808_always_on_switches(&fdt, RK808_COMPATIBLE),
            );
            chip.enable_clkout2(&i2c, &dt::rk808_clock_consumers(&fdt, RK808_COMPATIBLE, 1));
            Some(scheme::Pmic { i2c, chip })
        },
    );

    // Panel backlight (Pinebook Pro PWM0).
    let backlight = if is_pbp {
        backlight::Backlight::new(backlight::PBP_PWM0_BASE)
            .inspect_err(|err| warn!("backlight: {err}"))
            .ok()
    } else {
        None
    };

    // CPU frequency scaling (needs the PMIC bus for the CPU supplies).
    let cpufreq = pmic.as_ref().and_then(|pmic| {
        if common::driver_disabled("cpufreq") {
            info!("cpufreq: disabled by DRIVER_DISABLE");
            return None;
        }
        cpufreq::CpuFreq::new(cru_base, &pmic.i2c)
            .inspect_err(|err| warn!("cpufreq: {err}"))
            .ok()
    });

    if let Some(pmic) = pmic.as_ref() {
        match pmic.chip.read_time(&pmic.i2c) {
            Ok((dt, epoch)) => {
                info!("RK808 RTC: {dt} (epoch {epoch})");
                if set_clock {
                    set_system_time(epoch);
                } else {
                    info!("--no-set-clock: leaving the system clock alone");
                }
            }
            Err(err) => {
                warn!("RK808 RTC: {err}; leaving the system clock alone");
                if let rk808::RtcError::I2c(_) = err {
                    pmic.i2c.dump();
                }
            }
        }
    }

    // CW2015 fuel gauge
    let gauge = locate(
        &fdt,
        "CW2015",
        CW2015_COMPATIBLE,
        is_pbp.then_some(PBP_CW2015),
    )
    .and_then(|(bus, addr)| {
        let i2c = setup_bus(&soc, &bus)?;
        let chip = cw2015::Cw2015::new(addr);
        // Older firmware can lack the battery link. The Pinebook Pro's
        // simple-battery node specifies 4.35 V for the original pack.
        let max_design_uv = dt::battery_max_design_uv(&fdt, bus.base, addr)
            .or(is_pbp.then_some(4_350_000));
        match chip.init(&i2c) {
            Ok(()) => Some(scheme::Gauge { i2c, chip, max_design_uv }),
            Err(err) => {
                warn!("CW2015 at {}:{addr:#04x}: {err}", i2c.name());
                i2c.dump();
                None
            }
        }
    });

    // DC-in detect
    let dc_line = match dt::find_dc_charger(&fdt) {
        Some(line) => Some(line),
        None if is_pbp => {
            warn!("no usable gpio-charger node in the device tree, using the Pinebook Pro default GPIO4_D0 (active low)");
            Some(PBP_DC_DET)
        }
        None => {
            info!("no gpio-charger node in the device tree");
            None
        }
    };
    let dc = dc_line.and_then(|line| {
        soc.prepare_gpio_clock(line.bank);
        if let Some(func) = soc.iomux_get(line.bank as u32, line.pin) {
            if func != 0 {
                warn!(
                    "DC-in GPIO{} pin {} iomux function is {func}, not GPIO; reading anyway",
                    line.bank, line.pin
                );
            }
        }
        match charger::DcCharger::new(line) {
            Ok(dc) => Some(dc),
            Err(err) => {
                warn!("DC-in detect: {err}");
                None
            }
        }
    });

    // USB-C port (FUSB302 and the port's VBUS switch).
    let typec = if is_pbp {
        locate(&fdt, "FUSB302", &["fcs,fusb302"], Some((soc::I2C4.base, typec::FUSB302_ADDR)))
            .and_then(|(bus, addr)| {
                if addr != typec::FUSB302_ADDR || bus.base != soc::I2C4.base {
                    warn!("USB-C: unexpected Pinebook Pro controller location");
                    return None;
                }
                soc.prepare_gpio_clock(1);
                if soc.iomux_get(1, 3) != Some(0) {
                    soc.apply_pinmux("USB-C VBUS", &[dt::PinMux { bank: 1, pin: 3, func: 0 }]);
                }
                let i2c = setup_bus(&soc, &bus)?;
                let sink = dt::typec_sink(&fdt, bus.base, addr);
                let source = dt::typec_source(&fdt, bus.base, addr);
                typec::TypeC::new(i2c, sink, source).inspect_err(|err| warn!("USB-C: {err}")).ok()
            })
    } else {
        None
    };

    // Lid switch and power key.
    let gpio_keys = dt::find_gpio_keys(&fdt);
    let power_key = has_power_key(&gpio_keys);
    let mut keys = keys::Keys::new(gpio_keys, &soc);

    let mut power = scheme::PowerScheme::new(scheme::Hw::new(pmic, gauge, dc, tsadc, cpufreq, backlight));
    if is_pbp && !power_key {
        warn!("wake: GPIO0_A5 power key missing in device tree, disabling suspend");
    }
    if is_pbp && power_key {
        power.init_suspend(
            display::Display::new()
                .inspect_err(|err| warn!("display: {err}"))
                .ok(),
            wake::Wake::new(dt::gpio_bank_irq(&fdt, wake::GPIO0_BASE))
                .inspect_err(|err| warn!("wake: {err}"))
                .ok(),
        );
    }
    power.init_lid(keys.lid_closed());
    power.set_typec(typec);
    power.set_dptx_available(
        dt::pinebook_dptx(&fdt),
        dt::find_reg_by_compatible(&fdt, "rockchip,rk3399-vop-lit") == Some(0xff8f_0000),
    );
    power.log_summary();

    let socket = match Socket::nonblock() {
        Ok(s) => s,
        Err(err) => {
            error!("rk3399-powerd: failed to create scheme socket: {err}");
            exit_quietly(daemon);
        }
    };
    if let Err(err) = register_sync_scheme(&socket, "power", &mut power) {
        error!("rk3399-powerd: failed to register the power scheme: {err}");
        exit_quietly(daemon);
    }
    info!("rk3399-powerd: registered scheme power");
    daemon.ready();

    // Keep a handle for setting the clock from the scheme (RTC writes) after
    // leaving the namespace.
    match std::fs::OpenOptions::new()
        .write(true)
        .open("/scheme/sys/update_time_offset")
    {
        Ok(file) => {
            let _ = TIME_OFFSET.set(file);
        }
        Err(err) => warn!("cannot open /scheme/sys/update_time_offset: {err}"),
    }
    for (path, handle) in [("/scheme/sys/suspend", &SUSPEND), ("/scheme/sys/freeze", &FREEZE)] {
        match std::fs::OpenOptions::new().write(true).open(path) {
            Ok(file) => {
                let _ = handle.set(file);
            }
            Err(err) => info!("cannot open {path}: {err}"),
        }
    }

    // Power the board off when the kernel stops (`shutdown`): the firmware's
    // PSCI SYSTEM_OFF only halts the CPUs on the Pinebook Pro. The kernel
    // waits a second for a registered kstop handle before falling back.
    let kstop = if power.can_power_off() {
        libredox::Fd::open("/scheme/kernel.acpi", libredox::flag::O_CLOEXEC, 0)
            .and_then(|root| root.openat("kstop", libredox::flag::O_CLOEXEC, 0))
            .inspect_err(|err| warn!("cannot register for kernel shutdown: {err}"))
            .ok()
    } else {
        None
    };

    // The power key shuts the system down like `shutdown` does.
    let kstop_writer = if keys.is_empty() {
        None
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/scheme/sys/kstop")
            .inspect_err(|err| warn!("power key: cannot open /scheme/sys/kstop: {err}"))
            .ok()
    };
    let mut shutting_down = false;

    // Periodic tick: keys every tick, over-temperature check every
    // THERMAL_POLL_SECS.
    let timer = (power.has_thermal() || !keys.is_empty()).then(|| {
        libredox::Fd::open(
            &format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC),
            libredox::flag::O_CLOEXEC | libredox::flag::O_RDWR | libredox::flag::O_NONBLOCK,
            0,
        )
        .inspect_err(|err| warn!("no timer for the thermal guard and keys: {err}"))
        .ok()
    }).flatten();

    let mut event_queue = match RawEventQueue::new() {
        Ok(q) => q,
        Err(err) => {
            error!("rk3399-powerd: failed to create event queue: {err}");
            process::exit(1);
        }
    };
    let subscribed = event_queue
        .subscribe(socket.inner().raw(), 0, EventFlags::READ)
        .and_then(|()| match kstop.as_ref() {
            Some(fd) => event_queue.subscribe(fd.raw(), 1, EventFlags::READ),
            None => Ok(()),
        })
        .and_then(|()| match timer.as_ref() {
            Some(fd) => event_queue.subscribe(fd.raw(), 2, EventFlags::READ),
            None => Ok(()),
        });
    if let Err(err) = subscribed {
        error!("rk3399-powerd: failed to subscribe to events: {err}");
        process::exit(1);
    }

    if let Err(err) = libredox::call::setrens(0, 0) {
        warn!("rk3399-powerd: failed to enter null namespace: {err}");
    }

    let arm_timer = |fd: &libredox::Fd, interval_ms: i64| {
        let mut now = syscall::data::TimeSpec::default();
        if fd.read(&mut now).is_ok() {
            let nsec = i64::from(now.tv_nsec) + interval_ms * 1_000_000;
            now.tv_sec += nsec / 1_000_000_000;
            now.tv_nsec = (nsec % 1_000_000_000) as i32;
            let _ = fd.write(&now);
        }
    };
    let thermal_ticks = (THERMAL_POLL_SECS * 1000 / TICK_MS) as u32;
    let mut ticks = 0u32;
    let mut interval_ms = TICK_MS;
    let mut elapsed_ms = 0;
    if let Some(fd) = timer.as_ref() {
        arm_timer(fd, interval_ms);
    }

    let mut handler = Blocking::new(&socket, 16);
    loop {
        let event = match event_queue.next() {
            Some(Ok(event)) => event,
            Some(Err(err)) => {
                error!("rk3399-powerd: event queue: {err}");
                process::exit(1);
            }
            None => process::exit(0),
        };
        if event.user_data == 2 {
            // PD responses need a shorter service interval. Keep the power
            // button, lid, thermal and CPU frequency policies on a 20 ms tick.
            elapsed_ms += interval_ms;
            let fast = power.typec_fast_poll();
            interval_ms = if fast { 4 } else { TICK_MS };
            if let Some(fd) = timer.as_ref() {
                arm_timer(fd, interval_ms);
            }
            if fast || elapsed_ms >= TICK_MS {
                power.typec_tick();
            }
            if elapsed_ms < TICK_MS {
                continue;
            }
            elapsed_ms -= TICK_MS;
            ticks = ticks.wrapping_add(1);
            if power.has_thermal() && ticks % thermal_ticks == 0 {
                power.thermal_check();
            }
            power.cpufreq_tick();
            for ev in keys.poll() {
                match ev {
                    keys::Event::LidClosed => power.set_lid(true),
                    keys::Event::LidOpened => power.set_lid(false),
                    keys::Event::PowerPressed if just_resumed() => {
                        info!("power key press right after resume: ignored");
                    }
                    keys::Event::PowerPressed if !shutting_down => {
                        let Some(file) = kstop_writer.as_ref() else {
                            warn!("power key pressed, but shutdown is unavailable");
                            continue;
                        };
                        info!("power key pressed: shutting down");
                        shutting_down = true;
                        // The kernel waits for this daemon's kstop handle
                        // while the write is in progress, so write from
                        // another thread and keep serving events here.
                        match file.try_clone() {
                            Ok(mut file) => {
                                std::thread::spawn(move || {
                                    use std::io::Write;
                                    if let Err(err) = file.write_all(b"shutdown") {
                                        error!("power key: shutdown failed: {err}");
                                    }
                                });
                            }
                            Err(err) => error!("power key: {err}"),
                        }
                    }
                    keys::Event::PowerPressed => {}
                }
            }
            continue;
        }
        if event.user_data == 1 {
            let Some(fd) = kstop.as_ref() else { continue };
            let stopping = fd
                .call_ro(&mut [], CallFlags::empty(), &[AcpiVerb::CheckShutdown as u64])
                .is_ok_and(|v| v != 0);
            if stopping {
                info!("rk3399-powerd: kernel is shutting down");
                power.typec_stop();
                power.power_off_now();
            }
            continue;
        }
        loop {
            match handler.process_requests_nonblocking(&mut power) {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => break,
                Err(err) => {
                    error!("rk3399-powerd: scheme error: {err}");
                    process::exit(0);
                }
            }
        }
    }
}

/// Find an I2C device in the device tree, or use the fallback location.
fn locate(
    fdt: &Fdt<'_>,
    what: &str,
    compatible: &[&str],
    fallback: Option<(usize, u8)>,
) -> Option<(dt::I2cBus, u8)> {
    if let Some(dev) = dt::find_i2c_device(fdt, compatible) {
        info!(
            "{what}: device tree: {} ({:#x}) address {:#04x}{}{}",
            dev.bus.name,
            dev.bus.base,
            dev.addr,
            if dev.okay { "" } else { ", device disabled" },
            if dev.bus.okay { "" } else { ", bus disabled" },
        );
        if !dev.okay || !dev.bus.okay {
            info!("{what}: disabled in the device tree, not using it");
            return None;
        }
        return Some((dev.bus, dev.addr));
    }
    let (base, addr) = match fallback {
        Some(f) => f,
        None => {
            info!("{what}: not in the device tree");
            return None;
        }
    };
    warn!("{what}: not in the device tree, using the Pinebook Pro default {base:#x} address {addr:#04x}");
    let bus = dt::find_i2c_bus(fdt, base).unwrap_or(dt::I2cBus {
        name: format!("i2c@{base:x}"),
        base,
        okay: true,
        bus_hz: None,
        rise_ns: None,
        fall_ns: None,
        pins: None,
    });
    Some((bus, addr))
}

/// Pin mux, clocks and SCL timing for one controller.
fn setup_bus(soc: &soc::Soc, bus: &dt::I2cBus) -> Option<i2c::I2c> {
    let clocks = soc::i2c_clocks_for(bus.base);
    let name = clocks.map_or(bus.name.clone(), |c| c.name.to_string());
    match (&bus.pins, clocks) {
        (Some(pins), _) => soc.apply_pinmux(&name, pins),
        (None, Some(c)) => {
            warn!(
                "{name}: pinctrl not resolvable from the device tree, using rk3399.dtsi defaults"
            );
            soc.apply_pinmux(&name, c.default_pins);
        }
        (None, None) => warn!("{name}: unknown pin mux, relying on the firmware"),
    }
    let rate = match clocks.and_then(|c| soc.prepare_i2c_clocks(&c)) {
        Some(rate) if (1_000_000..=800_000_000).contains(&rate) => rate,
        other => {
            if let Some(rate) = other {
                warn!("{name}: implausible input clock {rate} Hz");
            }
            warn!(
                "{name}: input clock unknown, assuming the worst case {} Hz (SCL may end up slower than {BUS_HZ} Hz)",
                soc::PPLL_NOMINAL_HZ
            );
            soc::PPLL_NOMINAL_HZ
        }
    };
    if let Some(hz) = bus.bus_hz {
        info!("{name}: device tree clock-frequency {hz} Hz, using {BUS_HZ} Hz");
    }
    let i2c = match i2c::I2c::new(&name, bus.base) {
        Ok(i2c) => i2c,
        Err(err) => {
            warn!("{name}: {err}");
            return None;
        }
    };
    // Defaults as in Linux i2c_parse_fw_timings() for standard mode.
    let timings = i2c::Timings {
        bus_hz: BUS_HZ,
        scl_rise_ns: bus.rise_ns.map_or(1000, u64::from),
        scl_fall_ns: bus.fall_ns.map_or(300, u64::from),
    };
    i2c.set_timings(rate, &timings);
    Some(i2c)
}

fn clock_ns(clock: libc::clockid_t) -> Option<u128> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        return None;
    }
    Some(u128::try_from(ts.tv_sec).ok()? * 1_000_000_000 + u128::try_from(ts.tv_nsec).ok()?)
}

/// Set the realtime clock. The kernel computes realtime as
/// `START + monotonic`, and `/scheme/sys/update_time_offset` sets START
/// (nanoseconds since the epoch at monotonic time zero).
const THERMAL_POLL_SECS: i64 = 2;
/// Timer period (key polling).
/// Timer tick: CPU frequency governor sample, key and lid poll.
const TICK_MS: i64 = 20;

static TIME_OFFSET: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
/// When the system last resumed from suspend.
static RESUMED_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

pub(crate) fn note_resume() {
    *RESUMED_AT.lock().unwrap() = Some(std::time::Instant::now());
}

/// A power key press within 3 s of a resume is the one that woke the board.
fn just_resumed() -> bool {
    RESUMED_AT
        .lock()
        .unwrap()
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(3))
}

/// `/scheme/sys/suspend`, opened before entering the null namespace.
static SUSPEND: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

// Never send a freeze request through an older kernel's suspend file.
static FREEZE: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

pub(crate) fn kernel_suspend(mut file: &std::fs::File, arg: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // One write: every write suspends, and kernels before 3affaa7 report
    // 0 bytes written, which write_all would answer with a second suspend.
    file.write(arg).map(|_| ())
}

pub(crate) fn set_system_time(epoch: i64) {
    let Ok(epoch) = u128::try_from(epoch) else {
        warn!("refusing to set a negative time");
        return;
    };
    let Some(mono) = clock_ns(libc::CLOCK_MONOTONIC) else {
        warn!("clock_gettime(CLOCK_MONOTONIC) failed, not setting the clock");
        return;
    };
    let before = clock_ns(libc::CLOCK_REALTIME);
    let start = (epoch * 1_000_000_000).saturating_sub(mono);
    let res = match TIME_OFFSET.get() {
        Some(file) => std::os::unix::fs::FileExt::write_all_at(file, &start.to_ne_bytes(), 0),
        None => std::fs::write("/scheme/sys/update_time_offset", start.to_ne_bytes()),
    };
    match res {
        Ok(()) => {
            let after = clock_ns(libc::CLOCK_REALTIME);
            info!(
                "system clock set: realtime {} s -> {} s",
                before.map_or("?".to_string(), |t| (t / 1_000_000_000).to_string()),
                after.map_or("?".to_string(), |t| (t / 1_000_000_000).to_string()),
            );
        }
        Err(err) => warn!("failed to write /scheme/sys/update_time_offset: {err}"),
    }
}
