//! `network.wifi` scheme for the network stack, and the driver's event
//! loop: scheme requests plus a periodic tick that services the SDIO bus.

use std::process;
use std::time::{Duration, Instant};

use driver_network::{NetworkAdapter, NetworkScheme};
use event::{EventFlags, RawEventQueue};
use log::{error, info, warn};
use syscall::Result;

use crate::bus::BusError;
use crate::wl::Wl;

/// Bus poll interval without an interrupt.
const POLL_TICK_MS: i64 = 5;
/// Timer interval with the card interrupt (timeouts and a safety net).
const IRQ_TICK_MS: i64 = 100;
/// Received frames kept while nobody reads them.
const RX_QUEUE_MAX: usize = 256;

/// One-line summary of an Ethernet frame (for tracing).
fn describe(f: &[u8]) -> String {
    let mut s = format!(
        "{} bytes {} -> {} type {:02x}{:02x}",
        f.len(),
        crate::wl::mac_str(&f[6..12]),
        crate::wl::mac_str(&f[0..6]),
        f[12],
        f[13]
    );
    if f.len() >= 34 && f[12..14] == [0x08, 0x00] {
        let ip = &f[14..];
        let ihl = usize::from(ip[0] & 0xf) * 4;
        s += &format!(
            " {}.{}.{}.{} -> {}.{}.{}.{} proto {}",
            ip[12], ip[13], ip[14], ip[15], ip[16], ip[17], ip[18], ip[19], ip[9]
        );
        if ip[9] == 17 && ip.len() >= ihl + 4 {
            let u = &ip[ihl..];
            s += &format!(
                " udp {} -> {}",
                u16::from_be_bytes([u[0], u[1]]),
                u16::from_be_bytes([u[2], u[3]])
            );
        }
    }
    s
}

struct Adapter {
    wl: Wl,
    logged: crate::bus::Stats,
    last_log: Instant,
    last_missed_log: Instant,
}

impl Adapter {
    fn service(&mut self) {
        let t0 = Instant::now();
        let res = self.wl.poll();
        self.wl.bus.stats.rx_us += t0.elapsed().as_micros() as u64;
        if let Err(err) = res {
            if matches!(err, BusError::Protocol(_)) || self.wl.bus.dead {
                error!("device failure: {err:?}");
                process::exit(1);
            }
            warn!("poll: {err:?}");
        }
        let up = self.wl.link_is_up();
        let rx = &mut self.wl.bus.rx;
        if !up {
            rx.clear();
        }
        while rx.len() > RX_QUEUE_MAX {
            rx.pop_front();
        }
        if self.last_log.elapsed() > Duration::from_secs(10) && self.wl.bus.stats != self.logged {
            self.logged = self.wl.bus.stats;
            self.last_log = Instant::now();
            log::debug!("{:?}, link {:?}", self.logged, self.wl.link);
        }
    }
}

impl NetworkAdapter for Adapter {
    fn mac_address(&mut self) -> [u8; 6] {
        self.wl.mac
    }

    fn available_for_read(&mut self) -> usize {
        self.wl.bus.rx.len()
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        let Some(frame) = self.wl.bus.rx.pop_front() else {
            return Ok(None);
        };
        if frame.len() >= 14 {
            log::trace!("rx {}", describe(&frame));
        }
        let n = frame.len().min(buf.len());
        buf[..n].copy_from_slice(&frame[..n]);
        Ok(Some(n))
    }

    fn write_packet(&mut self, buf: &[u8]) -> Result<usize> {
        if !self.wl.link_is_up() || buf.len() < 14 {
            return Ok(buf.len());
        }
        log::trace!("tx {}", describe(buf));
        // Wait briefly for a credit; drop the frame if none comes.
        let start = Instant::now();
        loop {
            match self.wl.bus.send_data(buf) {
                Ok(()) => break,
                Err(BusError::NoCredit) if start.elapsed() < Duration::from_millis(100) => {
                    self.service();
                    std::thread::yield_now();
                }
                Err(err) => {
                    warn!("dropping {}-byte frame: {err:?}", buf.len());
                    break;
                }
            }
        }
        self.wl.bus.stats.tx_us += start.elapsed().as_micros() as u64;
        Ok(buf.len())
    }
}

/// What restarting the chip after a system suspend needs.
pub struct Restart {
    pub blobs: crate::Blobs,
    pub power_save: bool,
}

impl Restart {
    /// The SDIO controller lost its registers and the chip its firmware
    /// while suspended: bring both up again and rejoin the network.
    fn restart(&self, wl: &mut Wl, irq: bool) {
        info!("system resumed: restarting the Wi-Fi chip");
        let network = wl.network.clone();
        match crate::start_firmware(&self.blobs) {
            Ok((mut new, _)) => {
                if !self.power_save {
                    if let Err(err) = new.set_power_save(false) {
                        warn!("cannot turn power save off: {err:?}");
                    }
                }
                if irq {
                    if let Err(err) = new.bus.enable_irq() {
                        warn!("cannot enable the card interrupt after resume: {err:?}");
                    }
                }
                new.configure(network);
                *wl = new;
            }
            Err(err) => error!("restart after resume failed: {err}"),
        }
    }
}

pub fn run(
    daemon: daemon::Daemon,
    mut wl: Wl,
    irq: Option<String>,
    config: Option<std::fs::File>,
    restart: Restart,
) -> ! {
    use std::io::{Read, Write};
    let mut irq_file = irq.as_ref().and_then(|path| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)
            .inspect(|_| log::info!("using interrupt {path}"))
            .inspect_err(|err| warn!("cannot open interrupt {path}: {err}; polling"))
            .ok()
    });
    if irq_file.is_some() {
        if let Err(err) = wl.bus.enable_irq() {
            warn!("cannot enable the card interrupt: {err:?}; polling");
            irq_file = None;
        }
    }
    let tick_ms = if irq_file.is_some() {
        IRQ_TICK_MS
    } else {
        POLL_TICK_MS
    };
    let mut scheme = NetworkScheme::new(
        move || Adapter {
            wl,
            logged: Default::default(),
            last_log: Instant::now(),
            last_missed_log: Instant::now(),
        },
        daemon,
        "network.wifi".into(),
    );

    let mut ctl = crate::ctl::Ctl::new(config)
        .inspect_err(|err| warn!("cannot register the wifi scheme: {err}"))
        .ok();

    let timer = libredox::Fd::open(
        &format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC),
        libredox::flag::O_CLOEXEC | libredox::flag::O_RDWR | libredox::flag::O_NONBLOCK,
        0,
    )
    .unwrap_or_else(|err| {
        error!("cannot open timer: {err}");
        process::exit(1);
    });
    let queue = RawEventQueue::new().unwrap_or_else(|err| {
        error!("cannot create event queue: {err}");
        process::exit(1);
    });
    if let Err(err) = queue
        .subscribe(scheme.event_handle().raw(), 0, EventFlags::READ)
        .and_then(|()| queue.subscribe(timer.raw(), 1, EventFlags::READ))
        .and_then(|()| match irq_file.as_ref() {
            Some(f) => {
                use std::os::fd::AsRawFd;
                queue.subscribe(f.as_raw_fd() as usize, 2, EventFlags::READ)
            }
            None => Ok(()),
        })
        .and_then(|()| match ctl.as_ref() {
            Some(c) => queue.subscribe(c.event_fd(), 3, EventFlags::READ),
            None => Ok(()),
        })
    {
        error!("cannot subscribe to events: {err}");
        process::exit(1);
    }
    let mut resume = common::resume::ResumeWatch::open()
        .inspect_err(|err| info!("no resume notification: {err}"))
        .ok();
    if let Err(err) = libredox::call::setrens(0, 0) {
        warn!("cannot enter the null namespace: {err}");
    }

    let arm = |fd: &libredox::Fd| {
        let mut now = syscall::data::TimeSpec::default();
        if fd.read(&mut now).is_ok() {
            let nsec = i64::from(now.tv_nsec) + tick_ms * 1_000_000;
            now.tv_sec += nsec / 1_000_000_000;
            now.tv_nsec = (nsec % 1_000_000_000) as i32;
            let _ = fd.write(&now);
        }
    };
    arm(&timer);
    if let Err(err) = scheme.tick() {
        error!("scheme: {err}");
        process::exit(1);
    }
    for event in queue {
        let event = event.unwrap_or_else(|err| {
            error!("event queue: {err}");
            process::exit(1);
        });
        if event.user_data == 1 {
            arm(&timer);
            if resume.as_mut().is_some_and(|r| r.resumed() > 0) {
                restart.restart(&mut scheme.adapter_mut().wl, irq_file.is_some());
            }
        }
        if event.user_data == 3 {
            // Control requests may talk to the firmware, which services the
            // bus meanwhile: the frames that brings in are passed on below.
            if let Some(c) = ctl.as_mut() {
                if let Err(err) = c.tick(&mut scheme.adapter_mut().wl) {
                    warn!("wifi scheme: {err}");
                }
            }
        } else if event.user_data == 2 {
            if let Some(f) = irq_file.as_mut() {
                let mut count = [0u8; size_of::<usize>()];
                if f.read(&mut count).unwrap_or(0) == count.len() {
                    let a = scheme.adapter_mut();
                    a.wl.bus.stats.irqs += 1;
                    // Acknowledge the controller's latched card interrupt
                    // before servicing, so one raised meanwhile is kept.
                    a.wl.bus.ack_irq();
                    let _ = f.write(&count);
                    a.service();
                }
            }
        } else {
            let a = scheme.adapter_mut();
            let before = a.wl.bus.stats.rx_data + a.wl.bus.stats.rx_ctl;
            // With interrupts, read on every tick even when the device
            // announced nothing: frames it never announced would otherwise
            // sit in the firmware for good, and control replies queue
            // behind them (every command then times out and the network
            // stops). An empty read is one short transfer.
            let timer_read = event.user_data == 1 && irq_file.is_some();
            if timer_read {
                a.wl.bus.rx_more = true;
            }
            a.service();
            if timer_read && a.wl.bus.stats.rx_data + a.wl.bus.stats.rx_ctl != before {
                a.wl.bus.stats.missed += 1;
                if a.last_missed_log.elapsed() > Duration::from_secs(10) {
                    a.last_missed_log = Instant::now();
                    log::info!(
                        "timer read found frames no interrupt announced ({} times so far)",
                        a.wl.bus.stats.missed
                    );
                }
            }
        }
        loop {
            if let Err(err) = scheme.tick() {
                error!("scheme: {err}");
                process::exit(1);
            }
            if !scheme.adapter().wl.bus.rx.is_empty() {
                if let Err(err) = scheme.notify_readers() {
                    error!("scheme: {err}");
                    process::exit(1);
                }
            }
            // A burst stopped at its limit: the device will not interrupt
            // again for the frames left, so keep reading.
            if !scheme.adapter().wl.bus.rx_more {
                break;
            }
            scheme.adapter_mut().service();
        }
    }
    process::exit(0);
}
