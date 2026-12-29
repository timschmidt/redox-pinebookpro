//! `network.wifi` scheme for the network stack, and the driver's event
//! loop: scheme requests plus a periodic tick that services the SDIO bus.

use std::io;
use std::process;
use std::time::{Duration, Instant};

use common::resume::{DeviceAccess, ResumeGate};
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
    available: bool,
    logged: crate::bus::Stats,
    last_log: Instant,
    last_missed_log: Instant,
}

impl Adapter {
    // Let the network scheme service callers with link down until the
    // next successful restore. No packet from the old generation survives.
    fn offline(&mut self) {
        self.available = false;
        self.wl.bus.rx.clear();
        self.wl.bus.rx_more = false;
    }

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
        if !self.available || !self.wl.link_is_up() || buf.len() < 14 {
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
    fn restart(&self, wl: &mut Wl, irq: Option<&str>) -> io::Result<bool> {
        info!("system resumed: restarting the Wi-Fi chip");
        let (mut new, route) = crate::start_firmware(&self.blobs).map_err(io::Error::other)?;
        check_device(wl.mac, new.mac, irq, route.as_deref())?;
        if !self.power_save {
            if let Err(err) = new.set_power_save(false) {
                warn!("cannot turn power save off: {err:?}");
            }
        }
        let interrupt = irq.is_some()
            && new
                .bus
                .enable_irq()
                .inspect_err(|err| warn!("cannot restore the card interrupt: {err:?}; polling"))
                .is_ok();
        new.configure(wl.network.clone());
        *wl = new;
        Ok(interrupt)
    }
}

// netstack keeps the registered MAC and the driver keeps its IRQ file.
fn check_device(
    registered: [u8; 6],
    current: [u8; 6],
    subscribed: Option<&str>,
    route: Option<&str>,
) -> io::Result<()> {
    if registered != current || (subscribed.is_some() && subscribed != route) {
        return Err(io::Error::other("Wi-Fi device or interrupt route changed"));
    }
    Ok(())
}

pub fn run(
    daemon: daemon::Daemon,
    mut wl: Wl,
    irq: Option<String>,
    config: Option<std::fs::File>,
    restart: Restart,
    (mut power, initial): (ResumeGate, DeviceAccess),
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
    let mut interrupt = irq_file.is_some();
    let mut scheme = NetworkScheme::new(
        move || Adapter {
            wl,
            available: true,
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
    if let Err(err) = libredox::call::setrens(0, 0) {
        warn!("cannot enter the null namespace: {err}");
    }

    let arm = |fd: &libredox::Fd, interrupt: bool| {
        let tick_ms = if interrupt { IRQ_TICK_MS } else { POLL_TICK_MS };
        let mut now = syscall::data::TimeSpec::default();
        if fd.read(&mut now).is_ok() {
            let nsec = i64::from(now.tv_nsec) + tick_ms * 1_000_000;
            now.tv_sec += nsec / 1_000_000_000;
            now.tv_nsec = (nsec % 1_000_000_000) as i32;
            let _ = fd.write(&now);
        }
    };
    arm(&timer, interrupt);
    if let Err(err) = scheme.tick() {
        error!("scheme: {err}");
        process::exit(1);
    }
    drop(initial);
    let mut pending_irq = None;
    for event in queue {
        let event = event.unwrap_or_else(|err| {
            error!("event queue: {err}");
            process::exit(1);
        });
        // Keep the kernel IRQ masked until the card can be acknowledged,
        // even if this interrupt arrived before the first timer tick.
        if event.user_data == 2 && pending_irq.is_none() {
            if let Some(f) = irq_file.as_mut() {
                let mut count = [0u8; size_of::<usize>()];
                if f.read(&mut count).unwrap_or(0) == count.len() {
                    pending_irq = Some(count);
                }
            }
        }
        let access = power.acquire(|_| {
            let path = irq_file.as_ref().and(irq.as_deref());
            interrupt = restart.restart(&mut scheme.adapter_mut().wl, path)?;
            Ok(())
        });
        if event.user_data == 1 {
            arm(&timer, interrupt);
        }
        if let Err(err) = &access {
            if err.kind() != io::ErrorKind::WouldBlock {
                error!("Wi-Fi unavailable: {err}");
            }
            scheme.adapter_mut().offline();
        } else {
            scheme.adapter_mut().available = true;
            if let (Some(f), Some(count)) = (irq_file.as_mut(), pending_irq.take()) {
                let a = scheme.adapter_mut();
                a.wl.bus.stats.irqs += 1;
                a.wl.bus.ack_irq();
                if let Err(err) = f.write_all(&count) {
                    warn!("cannot acknowledge card interrupt: {err}; polling");
                    interrupt = false;
                }
                a.service();
            }
        }
        if event.user_data == 3 {
            if let Some(c) = ctl.as_mut() {
                let wl = access.is_ok().then(|| &mut scheme.adapter_mut().wl);
                if let Err(err) = c.tick(wl) {
                    warn!("wifi scheme: {err}");
                }
            }
        } else if access.is_ok() && event.user_data != 2 {
            let a = scheme.adapter_mut();
            let before = a.wl.bus.stats.rx_data + a.wl.bus.stats.rx_ctl;
            let timer_read = event.user_data == 1 && interrupt;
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
        let draining = Instant::now();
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
            if access.is_err() || !scheme.adapter().wl.bus.rx_more {
                break;
            }
            // Allow suspend and control requests between receive bursts
            // even if a busy network never leaves the FIFO empty.
            if draining.elapsed() >= Duration::from_millis(10) {
                arm(&timer, false);
                break;
            }
            scheme.adapter_mut().service();
        }
    }
    process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_preserves_the_registered_adapter_and_subscribed_route() {
        let mac = [2, 3, 4, 5, 6, 7];
        assert!(check_device(mac, [0; 6], None, None).is_err());
        assert!(check_device(mac, mac, Some("card"), None).is_err());
        assert!(check_device(mac, mac, Some("card"), Some("other")).is_err());
        assert!(check_device(mac, mac, Some("card"), Some("card")).is_ok());
        assert!(check_device(mac, mac, None, Some("card")).is_ok());
        assert!(check_device(mac, mac, None, None).is_ok());
    }
}
