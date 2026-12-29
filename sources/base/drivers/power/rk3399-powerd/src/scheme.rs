//! The `power` scheme.
//!
//! - `/scheme/power/battery`  `capacity=NN`, `voltage_uv=N`, `status=...`, ...
//! - `/scheme/power/ac`       `online=0|1`
//! - `/scheme/power/rtc`      `time=YYYY-MM-DDTHH:MM:SSZ`, `epoch=N`; root may
//!   write `epoch=N` or `time=YYYY-MM-DDTHH:MM:SSZ` (UTC) to set the RTC and
//!   the system clock (kept when it is already in that second)
//! - `/scheme/power/thermal`  `cpu_milli_c=N`, `critical_milli_c=N`, `guard_checks=N`
//! - `/scheme/power/backlight` `brightness=0..100`; root may write a percentage
//! - `/scheme/power/typec`    root controls port detection, PD roles and DP mode requests
//! - `/scheme/power/freeze` write `timeout=N` for 1–10 seconds of light sleep (root only)
//! - `/scheme/power/poweroff` write `1` (root only) to power the board off
//!
//! File contents are generated when a handle is opened and regenerated on
//! every read at offset 0. Hardware reads are rate limited to one per
//! second per file.

use std::time::{Duration, Instant};

use log::{error, info, warn};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::data::Stat;
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::error::{Error, Result, EACCES, EBADF, EBUSY, EINVAL, EIO, EISDIR, ENODEV, ENOENT, ENOTDIR};
use syscall::flag::{MODE_DIR, MODE_FILE, O_ACCMODE, O_DIRECTORY, O_RDONLY, O_RDWR, O_STAT, O_WRONLY};
use syscall::schemev2::NewFdFlags;

use crate::charger::DcCharger;
use crate::cw2015::{BatteryStatus, Cw2015};
use crate::i2c::I2c;
use crate::rk808::Rk808;
use crate::backlight::Backlight;
use crate::cpufreq::CpuFreq;
use crate::thermal::{self, Tsadc};

const REFRESH: Duration = Duration::from_secs(1);

pub struct Pmic {
    pub i2c: I2c,
    pub chip: Rk808,
}

pub struct Gauge {
    pub i2c: I2c,
    pub chip: Cw2015,
    pub max_design_uv: Option<u32>,
}

#[derive(Default)]
struct Cached {
    at: Option<Instant>,
    text: Option<std::result::Result<String, i32>>,
}

impl Cached {
    fn invalidate(&mut self) {
        self.at = None;
    }

    fn get(&mut self, f: impl FnOnce() -> std::result::Result<String, i32>) -> Result<String> {
        let fresh = self.at.is_some_and(|t| t.elapsed() < REFRESH);
        if !fresh || self.text.is_none() {
            self.text = Some(f());
            self.at = Some(Instant::now());
        }
        match self.text.as_ref() {
            Some(Ok(s)) => Ok(s.clone()),
            Some(Err(errno)) => Err(Error::new(*errno)),
            None => Err(Error::new(EIO)),
        }
    }
}

pub struct Hw {
    pub pmic: Option<Pmic>,
    pub gauge: Option<Gauge>,
    pub dc: Option<DcCharger>,
    pub tsadc: Option<Tsadc>,
    pub cpufreq: Option<CpuFreq>,
    pub backlight: Option<Backlight>,
    pub typec: Option<crate::typec::TypeC>,
    display: Option<crate::display::Display>,
    wake: Option<crate::wake::Wake>,
    resume: Option<common::resume::ResumeWatch>,
    wake_attempts: u64,
    wake_report: String,
    /// Lid switch state (`None` without a lid switch) and the brightness
    /// to restore when the lid opens.
    lid_closed: Option<bool>,
    saved_brightness: Option<u32>,
    overheat_count: u32,
    /// Number of periodic over-temperature checks (visible in `thermal`).
    guard_checks: u64,
    battery: Cached,
    rtc: Cached,
    battery_status: BatteryStatus,
}

impl Hw {
    pub fn new(
        pmic: Option<Pmic>,
        gauge: Option<Gauge>,
        dc: Option<DcCharger>,
        tsadc: Option<Tsadc>,
        cpufreq: Option<CpuFreq>,
        backlight: Option<Backlight>,
    ) -> Self {
        Self {
            pmic,
            tsadc,
            cpufreq,
            backlight,
            typec: None,
            display: None,
            wake: None,
            resume: None,
            wake_attempts: 0,
            wake_report: String::new(),
            lid_closed: None,
            saved_brightness: None,
            overheat_count: 0,
            guard_checks: 0,
            gauge,
            dc,
            battery: Cached::default(),
            rtc: Cached::default(),
            battery_status: BatteryStatus::default(),
        }
    }

    fn ac_online(&self) -> Option<bool> {
        self.dc.as_ref().map(DcCharger::online)
    }

    fn ac_text(&mut self) -> Result<String> {
        match self.ac_online() {
            Some(on) => Ok(format!("online={}\n", u8::from(on))),
            None => Err(Error::new(ENODEV)),
        }
    }

    fn battery_text(&mut self) -> Result<String> {
        let ac = self.ac_online();
        let Some(gauge) = self.gauge.as_ref() else {
            return Ok("status=unknown\nerror=no fuel gauge\n".to_string());
        };
        let status = &mut self.battery_status;
        self.battery.get(|| match gauge.chip.read(&gauge.i2c) {
            Ok(r) => Ok(status.report(r, ac, gauge.max_design_uv)),
            Err(err) => {
                warn!("battery: CW2015 read failed: {err}");
                Err(EIO)
            }
        })
    }

    fn thermal_text(&mut self) -> Result<String> {
        let Some(tsadc) = self.tsadc.as_ref() else {
            return Err(Error::new(ENODEV));
        };
        let cpu = match tsadc.cpu_milli_c() {
            Some(t) => t.to_string(),
            None => "unknown".to_string(),
        };
        let mut s = format!(
            "cpu_milli_c={cpu}\ncritical_milli_c={}\nguard_checks={}\n",
            thermal::CRITICAL_MILLI_C,
            self.guard_checks
        );
        if let Some(cpufreq) = self.cpufreq.as_ref() {
            s.push_str(&cpufreq.status());
        }
        Ok(s)
    }

    /// Power off if the CPU is at the critical temperature twice in a row.
    fn thermal_check(&mut self) {
        let Some(tsadc) = self.tsadc.as_ref() else {
            return;
        };
        self.guard_checks += 1;
        let Some(t) = tsadc.cpu_milli_c() else {
            return;
        };
        if let (Some(cpufreq), Some(pmic)) = (self.cpufreq.as_mut(), self.pmic.as_ref()) {
            cpufreq.update(&pmic.i2c, t);
        }
        if t < thermal::CRITICAL_MILLI_C {
            if self.overheat_count > 0 {
                info!("CPU temperature back to {} mC", t);
            }
            self.overheat_count = 0;
            return;
        }
        self.overheat_count += 1;
        error!(
            "CPU temperature {} mC at or above the critical {} mC ({} reading(s))",
            t,
            thermal::CRITICAL_MILLI_C,
            self.overheat_count
        );
        if self.overheat_count >= 2 {
            error!("powering off to protect the hardware");
            if let Err(err) = self.power_off() {
                error!("power off failed: {err}");
            }
        }
    }

    fn rtc_text(&mut self) -> Result<String> {
        let Some(pmic) = self.pmic.as_ref() else {
            return Err(Error::new(ENODEV));
        };
        self.rtc.get(|| match pmic.chip.read_time(&pmic.i2c) {
            Ok((dt, epoch)) => Ok(format!("time={dt}\nepoch={epoch}\n")),
            Err(err) => {
                warn!("rtc: {err}");
                Err(EIO)
            }
        })
    }

    fn set_rtc(&mut self, epoch: i64) -> Result<()> {
        let Some(pmic) = self.pmic.as_ref() else {
            return Err(Error::new(ENODEV));
        };
        pmic.chip.set_time(&pmic.i2c, epoch).map_err(|err| {
            warn!("rtc: setting time failed: {err}");
            Error::new(match err {
                crate::rk808::RtcError::Invalid(_) => EINVAL,
                _ => EIO,
            })
        })?;
        self.rtc = Cached::default();
        // Keep a clock already in that second (just set by ntpdate, say):
        // setting it to the whole second would lose the fraction.
        let in_second = crate::clock_ns(libc::CLOCK_REALTIME)
            .is_some_and(|t| i64::try_from(t / 1_000_000_000) == Ok(epoch));
        if !in_second {
            crate::set_system_time(epoch);
        }
        Ok(())
    }

    /// Briefly idle with a dark backlight. GPIO and the generic timer
    /// remain powered. Leave USB, panel registers and the RTC alone.
    fn freeze(&mut self, request: crate::wake::Freeze) -> Result<()> {
        // Light sleep leaves VBUS on but stops servicing PD deadlines.
        if self.typec.as_ref().is_some_and(|port| port.pd_enabled()) {
            return Err(Error::new(EBUSY));
        }
        let file = crate::FREEZE.get().ok_or(Error::new(ENODEV))?;
        let wake = self.wake.as_mut().ok_or(Error::new(ENODEV))?;
        let (armed, command) = wake.freeze(request).map_err(|err| {
            warn!("cannot prepare light sleep: {err}");
            Error::new(EIO)
        })?;
        let brightness = self.backlight.as_ref().map(|b| {
            let level = b.get();
            b.set(0);
            level
        });
        let result = if armed.released() {
            crate::kernel_suspend(file, command.as_bytes())
        } else {
            Err(std::io::Error::from_raw_os_error(EBUSY))
        };
        // A press while entering idle is a wake request, including if
        // the kernel aborted the wait. Do not treat it as a shutdown.
        crate::note_resume();
        drop(armed);
        if let (Some(b), Some(level)) = (self.backlight.as_ref(), brightness) {
            b.set(level);
        }
        result.map_err(|err| Error::new(err.raw_os_error().unwrap_or(EIO)))
    }

    /// Suspend to RAM (`mem`, optionally followed by `edge` or `debounce`
    /// for the power key interrupt, `timeout=1` through `timeout=31`
    /// for a PMU wake timer in seconds, `rails-off` (test aid, see
    /// `Rk808::prepare_suspend`) and kernel options such as
    /// `led=...`): prepare the PMIC, suspend through the kernel, and set the
    /// system clock from the RTC afterwards (the CPU counters stop while
    /// suspended).
    fn suspend(&mut self, arg: &[u8]) -> Result<()> {
        // Wait for Exit Mode before saving the VOP and removing PHY power.
        if self.typec.as_ref().is_some_and(|port| port.display_active()) {
            return Err(Error::new(EBUSY));
        }
        let file = crate::SUSPEND.get().ok_or(Error::new(ENODEV))?;
        let request = crate::wake::Request::parse(arg).ok_or(Error::new(EINVAL))?;
        let pmic = self.pmic.as_ref().ok_or(Error::new(ENODEV))?;
        let wake = self.wake.as_mut().ok_or(Error::new(ENODEV))?;
        let armed = wake.arm(request.mode, request.timeout).map_err(|err| {
            warn!("cannot arm wake sources: {err}");
            Error::new(EIO)
        })?;
        info!("power key wake: {:?}, PMU falling edge, timer {:?}", request.mode, request.timeout);
        let mut sleep = pmic.chip.prepare_suspend(&pmic.i2c, request.rails_off).map_err(|err| {
            error!("suspend: PMIC preparation failed: {err}");
            Error::new(EIO)
        })?;
        // vbus_5vout is off in suspend (device tree regulator-state-mem).
        if let Some(typec) = self.typec.as_mut() {
            typec.stop();
        }
        if let Some(display) = self.display.as_mut() {
            display.save();
        }
        let brightness = self.backlight.as_ref().map(|b| {
            let level = b.get();
            b.set(0);
            level
        });
        // Discard any earlier suspend requested directly through sys.
        if let Some(watch) = self.resume.as_mut() {
            watch.resumed();
        }
        // CPU counters can stop. The always-on RTC provides an independent
        // whole-second estimate including the entry and return overhead.
        let start = pmic.chip.read_time(&pmic.i2c).ok().map(|(_, epoch)| epoch);
        let attempt = armed.attempt(|| crate::kernel_suspend(file, request.kernel));
        drop(armed);
        // Continue restoring the port, panel and clock even on an I2C
        // failure. Preserve any earlier error returned by the kernel.
        let restored = sleep.restore();
        if let Some(typec) = self.typec.as_mut() {
            typec.resume();
        }
        // The kernel can return EIO after a real power cycle, for
        // example if a secondary CPU did not restart. Still restore
        // the display and clock, and propagate the original error.
        let changed = self.resume.as_mut().is_some_and(|watch| watch.resumed() != 0);
        let resumed = attempt.result.is_ok() || changed;
        let mut end = None;
        if resumed {
            if let Some(display) = self.display.as_ref() {
                display.restore();
            }
        }
        if let (Some(b), Some(level)) = (self.backlight.as_ref(), brightness) {
            b.set(level);
        }
        if resumed {
            match pmic.chip.read_time(&pmic.i2c) {
                Ok((dt, epoch)) => {
                    end = Some(epoch);
                    info!("resumed; RTC {dt}");
                    crate::set_system_time(epoch);
                }
                Err(err) => warn!("resumed; cannot read the RTC: {err}"),
            }
            self.rtc.invalidate();
            self.battery.invalidate();
        }
        // Also consume a wake press which aborted entry. It should not
        // turn into a shutdown when the key poller gets its next turn.
        crate::note_resume();
        self.wake_attempts = self.wake_attempts.saturating_add(1);
        self.wake_report = attempt.report(&request, resumed, (start, end));
        self.wake_report.push_str(if restored.is_ok() {
            "pmic_restored=1\n"
        } else {
            "pmic_restored=0\n"
        });
        attempt.result.map_err(|err| {
            error!("suspend failed: {err}");
            Error::new(err.raw_os_error().unwrap_or(EIO))
        })?;
        restored.map_err(|_| Error::new(EIO))
    }

    fn power_off(&mut self) -> Result<()> {
        let Some(pmic) = self.pmic.as_ref() else {
            return Err(Error::new(ENODEV));
        };
        std::thread::sleep(Duration::from_millis(100));
        match pmic.chip.power_off(&pmic.i2c) {
            Ok(()) => {
                // The PMIC should cut power now.
                std::thread::sleep(Duration::from_secs(1));
                error!("still alive 1 s after RK808 power off");
                Err(Error::new(EIO))
            }
            Err(err) => {
                error!("RK808 power off failed: {err}");
                pmic.i2c.dump();
                Err(Error::new(EIO))
            }
        }
    }
}

/// Parse `epoch=N`, a bare `N`, or `[time=]YYYY-MM-DDTHH:MM:SS[Z]` (UTC).
fn parse_time(text: &str) -> Option<i64> {
    if let Some(n) = text.strip_prefix("epoch=").or(Some(text)).and_then(|t| t.parse().ok()) {
        return Some(n);
    }
    let t = text.strip_prefix("time=").unwrap_or(text);
    let t = t.strip_suffix('Z').unwrap_or(t);
    let (date, clock) = t.split_once(['T', ' '])?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<u32>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let mut c = clock.splitn(3, ':').map(|p| p.parse::<u32>().ok());
    let (h, mi, se) = (c.next()??, c.next()??, c.next()??);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(
        crate::time::civil_to_epoch(i64::from(y), mo, da)
            + i64::from(h) * 3600
            + i64::from(mi) * 60
            + i64::from(se),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Root,
    Battery,
    Ac,
    Rtc,
    Thermal,
    Backlight,
    Lid,
    Pmic,
    Poweroff,
    Suspend,
    Wake,
    Freeze,
    Typec,
    DisplayPort,
}

const FILES: &[(&str, Kind)] = &[
    ("ac", Kind::Ac),
    ("backlight", Kind::Backlight),
    ("battery", Kind::Battery),
    ("lid", Kind::Lid),
    ("pmic", Kind::Pmic),
    ("poweroff", Kind::Poweroff),
    ("rtc", Kind::Rtc),
    ("suspend", Kind::Suspend),
    ("wake", Kind::Wake),
    ("freeze", Kind::Freeze),
    ("thermal", Kind::Thermal),
    ("typec", Kind::Typec),
    ("displayport", Kind::DisplayPort),
];

struct Handle {
    kind: Kind,
    data: Vec<u8>,
    stat: bool,
}

pub struct PowerScheme {
    hw: Hw,
    handles: HandleMap<Handle>,
    root_id: Option<usize>,
    dptx_lock: Option<common::resume::SuspendLock>,
    vopl_available: bool,
    dptx: Option<crate::dptx::Transmitter>,
}

impl PowerScheme {
    pub fn new(hw: Hw) -> Self {
        Self {
            hw,
            handles: HandleMap::new(),
            root_id: None,
            dptx_lock: None,
            vopl_available: false,
            dptx: None,
        }
    }

    fn generate(&mut self, kind: Kind) -> Result<Vec<u8>> {
        let text = match kind {
            Kind::Battery => self.hw.battery_text()?,
            Kind::Ac => self.hw.ac_text()?,
            Kind::Typec => match self.hw.typec.as_ref() {
                Some(t) => t.text(),
                None => return Err(Error::new(ENODEV)),
            },
            Kind::DisplayPort => self.display_port()?.describe(),
            Kind::Rtc => self.hw.rtc_text()?,
            Kind::Thermal => self.hw.thermal_text()?,
            Kind::Backlight => match self.hw.backlight.as_ref() {
                Some(b) => format!("brightness={}\n", b.get()),
                None => return Err(Error::new(ENODEV)),
            },
            Kind::Lid => match self.hw.lid_closed {
                Some(closed) => format!("state={}\n", if closed { "closed" } else { "open" }),
                None => return Err(Error::new(ENODEV)),
            },
            Kind::Wake => {
                if self.hw.wake.is_none() {
                    return Err(Error::new(ENODEV));
                }
                format!("attempts={}\n{}", self.hw.wake_attempts, self.hw.wake_report)
            }
            Kind::Pmic => {
                let pmic = self.hw.pmic.as_ref().ok_or(Error::new(ENODEV))?;
                pmic.chip.dump(&pmic.i2c).map_err(|_| Error::new(EIO))?
            }
            Kind::Root | Kind::Poweroff | Kind::Suspend | Kind::Freeze => String::new(),
        };
        Ok(text.into_bytes())
    }

    pub fn has_thermal(&self) -> bool {
        self.hw.tsadc.is_some()
    }

    pub fn thermal_check(&mut self) {
        self.hw.thermal_check();
    }

    pub fn set_dptx_available(&mut self, available: bool, vopl: bool) {
        self.dptx_lock = if available {
            common::resume::SuspendLock::open()
                .inspect_err(|e| warn!("cannot protect the DisplayPort clock lease: {e}"))
                .ok()
        } else {
            None
        };
        self.vopl_available = vopl;
    }

    fn connected_session(&self) -> Option<u64> {
        self.hw.typec.as_ref()?.display_session()
    }

    fn display_port(&mut self) -> Result<&mut crate::dptx::Transmitter> {
        let session = self.connected_session();
        self.dptx.as_mut()
            .filter(|tx| tx.session != 0 && Some(tx.session) == session)
            .ok_or(Error::new(ENODEV))
    }

    pub fn set_typec(&mut self, typec: Option<crate::typec::TypeC>) {
        self.hw.typec = typec;
    }

    /// USB-C attach/detach handling (every tick).
    pub fn typec_tick(&mut self) {
        if let Some(typec) = self.hw.typec.as_mut() {
            typec.tick();
        }
        if let Some(tx) = &mut self.dptx {
            // Deassert HPD immediately. Preserve clocks until the client
            // closes so that outstanding APB accesses can finish.
            tx.observe(self.hw.typec.as_ref().and_then(|port| port.display_session()));
        }
    }

    pub fn typec_fast_poll(&self) -> bool {
        self.hw.typec.as_ref().is_some_and(|c| c.fast_poll())
    }

    pub fn typec_stop(&mut self) {
        if let Some(typec) = self.hw.typec.as_mut() {
            typec.stop();
        }
    }

    /// The CPU frequency governor (every tick).
    pub fn cpufreq_tick(&mut self) {
        if let (Some(cpufreq), Some(pmic)) = (self.hw.cpufreq.as_mut(), self.hw.pmic.as_ref()) {
            cpufreq.govern(&pmic.i2c);
        }
    }

    /// Record the lid state; closing it turns the backlight off, opening
    /// it restores the previous brightness.
    pub fn set_lid(&mut self, closed: bool) {
        let previous = self.hw.lid_closed.replace(closed);
        if previous.is_none() || previous == Some(closed) {
            return;
        }
        info!("lid {}", if closed { "closed" } else { "opened" });
        let Some(backlight) = self.hw.backlight.as_ref() else { return };
        if closed {
            self.hw.saved_brightness = Some(backlight.get());
            backlight.set(0);
        } else if let Some(percent) = self.hw.saved_brightness.take() {
            backlight.set(percent);
        }
    }

    /// Display restore and wake-up setup for system suspend (Pinebook Pro).
    pub fn init_suspend(
        &mut self,
        display: Option<crate::display::Display>,
        wake: Option<crate::wake::Wake>,
    ) {
        self.hw.display = display;
        self.hw.wake = wake;
        self.hw.resume = common::resume::ResumeWatch::open().ok();
    }

    /// Initial lid state (no backlight change).
    pub fn init_lid(&mut self, closed: Option<bool>) {
        self.hw.lid_closed = closed;
    }

    pub fn can_power_off(&self) -> bool {
        self.hw.pmic.is_some()
    }

    /// Power off for a kernel shutdown request.
    pub fn power_off_now(&mut self) {
        if let Err(err) = self.hw.power_off() {
            error!("power off failed: {err}");
        }
    }

    /// Log a summary of what is available (once at startup).
    pub fn log_summary(&mut self) {
        info!(
            "power scheme: rtc {}, battery {}, ac {}, thermal {}",
            if self.hw.pmic.is_some() { "yes" } else { "no" },
            if self.hw.gauge.is_some() { "yes" } else { "no" },
            if self.hw.dc.is_some() { "yes" } else { "no" },
            if self.hw.tsadc.is_some() { "yes" } else { "no" },
        );
        for kind in [Kind::Battery, Kind::Ac, Kind::Thermal] {
            if let Ok(data) = self.generate(kind) {
                info!(
                    "{kind:?}: {}",
                    String::from_utf8_lossy(&data)
                        .trim_end()
                        .replace('\n', ", ")
                );
            }
        }
    }
}

impl SchemeSync for PowerScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        if let Some(id) = self.root_id {
            return Ok(id);
        }
        let id = self.handles.insert(Handle {
            kind: Kind::Root,
            data: Vec::new(),
            stat: false,
        });
        self.root_id = Some(id);
        Ok(id)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if self.handles.get(dirfd)?.kind != Kind::Root {
            return Err(Error::new(EACCES));
        }
        let path = path.trim_matches('/');
        let stat = flags & O_STAT == O_STAT;
        let kind = if path.is_empty() {
            Kind::Root
        } else {
            FILES
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, k)| *k)
                .ok_or(Error::new(ENOENT))?
        };
        let is_dir = kind == Kind::Root;
        if kind == Kind::DisplayPort && self.dptx_lock.is_none() {
            return Err(Error::new(ENOENT));
        }
        if !stat {
            if is_dir && flags & O_DIRECTORY != O_DIRECTORY {
                return Err(Error::new(EISDIR));
            }
            if !is_dir && flags & O_DIRECTORY == O_DIRECTORY {
                return Err(Error::new(ENOTDIR));
            }
            let accmode = flags & O_ACCMODE;
            match kind {
                Kind::DisplayPort => {
                    if accmode != O_RDWR || ctx.uid != 0 {
                        return Err(Error::new(EACCES));
                    }
                    if self.dptx.is_some() {
                        return Err(Error::new(EBUSY));
                    }
                    let session = self.connected_session().ok_or(Error::new(ENODEV))?;
                    let lock = self.dptx_lock.as_ref().ok_or(Error::new(ENODEV))?;
                    self.dptx = Some(crate::dptx::Transmitter::open(session, lock).map_err(|err| {
                        warn!("DisplayPort: {err}");
                        Error::new(EIO)
                    })?);
                }
                Kind::Poweroff | Kind::Suspend | Kind::Freeze => {
                    if accmode != O_WRONLY || ctx.uid != 0 {
                        return Err(Error::new(EACCES));
                    }
                }
                Kind::Rtc | Kind::Backlight | Kind::Typec if accmode != O_RDONLY => {
                    if ctx.uid != 0 {
                        return Err(Error::new(EACCES));
                    }
                }
                _ => {
                    if accmode != O_RDONLY {
                        return Err(Error::new(EACCES));
                    }
                }
            }
        }
        let data = if stat || flags & O_ACCMODE == O_WRONLY || kind == Kind::DisplayPort {
            Vec::new()
        } else {
            self.generate(kind)?
        };
        let id = self.handles.insert(Handle { kind, data, stat });
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let (kind, stat) = {
            let h = self.handles.get(id)?;
            (h.kind, h.stat)
        };
        if stat {
            return Err(Error::new(EBADF));
        }
        match kind {
            Kind::Root => return Err(Error::new(EISDIR)),
            Kind::Poweroff | Kind::Suspend | Kind::Freeze => return Err(Error::new(EBADF)),
            _ => {}
        }
        if offset == 0 {
            let data = self.generate(kind)?;
            self.handles.get_mut(id)?.data = data;
        }
        let data = &self.handles.get(id)?.data;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let n = buf.len().min(data.len() - start);
        buf[..n].copy_from_slice(&data[start..start + n]);
        Ok(n)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let h = self.handles.get(id)?;
        if h.stat || !matches!(h.kind, Kind::Poweroff | Kind::Rtc | Kind::Backlight | Kind::Suspend | Kind::Freeze | Kind::Typec | Kind::DisplayPort) {
            return Err(Error::new(EBADF));
        }
        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        if h.kind == Kind::DisplayPort {
            let vopl = self.vopl_available;
            let tx = self.display_port()?;
            let result = match buf.trim_ascii() {
                b"hpd" => Ok(tx.hpd(true)),
                b"off" => Ok(tx.hpd(false)),
                b"panel" if vopl => tx.inspect_panel(),
                [b'm', b'i', b'r', b'r', b'o', b'r', b' ', p @ b'0'..=b'3'] if vopl => {
                    tx.mirror(*p - b'0')
                }
                _ => return Err(Error::new(EINVAL)),
            };
            result.map_err(|err| {
                warn!("DisplayPort: {err}");
                Error::new(EIO)
            })?;
            return Ok(buf.len());
        }
        if matches!(h.kind, Kind::Suspend | Kind::Freeze) && self.dptx.is_some() {
            return Err(Error::new(EBUSY));
        }
        if h.kind == Kind::Backlight {
            let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?.trim();
            let text = text.strip_prefix("brightness=").unwrap_or(text);
            let percent: u32 = text.parse().map_err(|_| Error::new(EINVAL))?;
            if percent > 100 {
                return Err(Error::new(EINVAL));
            }
            let backlight = self.hw.backlight.as_ref().ok_or(Error::new(ENODEV))?;
            backlight.set(percent);
            return Ok(buf.len());
        }
        if h.kind == Kind::Typec {
            use crate::typec::{DisplayRequest, ModeError, PdMode};
            let typec = self.hw.typec.as_mut().ok_or(Error::new(ENODEV))?;
            match buf.trim_ascii() {
                b"pd-sink" => typec.set_pd(PdMode::Sink),
                b"pd-source" => typec.set_pd(PdMode::Source),
                b"dp-discover" => typec.display_request(DisplayRequest::Discover),
                b"dp-enter" => typec.display_request(DisplayRequest::Enter),
                b"dp-exit" => typec.display_request(DisplayRequest::Exit),
                b"pd-stop" => typec.stop_source(),
                b"pd-off" => typec.set_pd(PdMode::Off),
                b"replug" if typec.pd_enabled() => Err(ModeError::Busy),
                b"replug" => typec.replug().map_err(ModeError::Io),
                _ => return Err(Error::new(EINVAL)),
            }.map_err(|err| match err {
                ModeError::Busy => Error::new(EBUSY),
                ModeError::NoLimits => Error::new(ENODEV),
                ModeError::Io(err) => {
                    warn!("USB-C: {err}");
                    Error::new(EIO)
                }
            })?;
            return Ok(buf.len());
        }
        if h.kind == Kind::Freeze {
            let request = crate::wake::Freeze::parse(buf).ok_or(Error::new(EINVAL))?;
            self.hw.freeze(request)?;
            return Ok(buf.len());
        }
        if h.kind == Kind::Suspend {
            self.hw.suspend(buf.trim_ascii())?;
            return Ok(buf.len());
        }
        if h.kind == Kind::Rtc {
            let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
            let epoch = parse_time(text.trim()).ok_or(Error::new(EINVAL))?;
            self.hw.set_rtc(epoch)?;
            return Ok(buf.len());
        }
        if buf.trim_ascii() != b"1" {
            return Err(Error::new(EINVAL));
        }
        warn!("power off requested via /scheme/power/poweroff");
        self.hw.power_off()?;
        Ok(buf.len())
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        Ok(self.handles.get(id)?.data.len() as u64)
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let h = self.handles.get(id)?;
        match h.kind {
            Kind::Root => stat.st_mode = MODE_DIR | 0o555,
            Kind::Poweroff | Kind::Suspend | Kind::Freeze => stat.st_mode = MODE_FILE | 0o200,
            Kind::DisplayPort => stat.st_mode = MODE_FILE | 0o600,
            Kind::Rtc | Kind::Backlight | Kind::Typec => stat.st_mode = MODE_FILE | 0o644,
            _ => stat.st_mode = MODE_FILE | 0o444,
        }
        stat.st_size = h.data.len() as u64;
        stat.st_nlink = 1;
        Ok(())
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let kind = self.handles.get(id)?.kind;
        FpathWriter::with(buf, "power", |w| {
            if let Some((name, _)) = FILES.iter().find(|(_, k)| *k == kind) {
                w.push_str(name);
            }
            Ok(())
        })
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        if self.handles.get(id)?.kind != Kind::Root {
            return Err(Error::new(ENOTDIR));
        }
        for (idx, (name, kind)) in FILES.iter().enumerate().skip(opaque_offset as usize) {
            if *kind == Kind::DisplayPort && self.dptx_lock.is_none() {
                continue;
            }
            buf.entry(DirEntry {
                inode: 0,
                next_opaque_id: idx as u64 + 1,
                name,
                kind: DirentKind::Regular,
            })?;
        }
        Ok(buf)
    }

    fn on_close(&mut self, id: usize) {
        if Some(id) != self.root_id {
            if self.handles.get(id).is_ok_and(|h| h.kind == Kind::DisplayPort && !h.stat) {
                self.dptx = None;
            }
            let _ = self.handles.remove(id);
        }
    }
}
