//! USB-C port of the Pinebook Pro: FUSB302 CC controller plus the port's
//! VBUS switch (`vbus_5vout`, GPIO1_A3).
//!
//! The FUSB302 toggles between source and sink by itself (DRP). When it
//! settles as a sink a charger or host is attached. The default policy
//! leaves charging to the board hardware. The optional PD modes negotiate
//! only fixed 5 V. The source-only mode also requires the board supply,
//! stable Rd, an open opposite CC and a discharged VBUS (fusb_source).
//! When the default DRP policy settles as a
//! source, VBUS is switched on only if
//!   - a measurement confirms a sink's Rd on that CC line (above the Ra
//!     level of a cable or accessory, below the vRd limit), and
//!   - nothing else drives VBUS already (VBUSOK clear),
//! so that 5 V is never pushed into a charger. VBUS goes off again as soon
//! as the sink's Rd disappears. Polled from the daemon's tick.
//!
//! xhcid handles the Type-C PHY and the plug orientation for SuperSpeed.

use std::fmt::Write as _;
use std::thread::sleep;
use std::time::{Duration, Instant};

use log::{info, warn};

use crate::i2c::I2c;
use crate::mmio::Mmio;

#[path = "pd.rs"]
mod pd;
#[path = "fusb_pd.rs"]
mod fusb_pd;
#[path = "fusb_source.rs"]
mod fusb_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdMode {
    Off,
    Sink,
    Source,
}

#[derive(Clone, Copy)]
pub enum DisplayRequest {
    Discover,
    Enter,
    Exit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ModeError {
    Busy,
    NoLimits,
    Io(String),
}

pub const FUSB302_ADDR: u8 = 0x22;

const DEVICE_ID: u8 = 0x01;
const SWITCHES0: u8 = 0x02;
const MEASURE: u8 = 0x04;
const CONTROL0: u8 = 0x06;
const CONTROL2: u8 = 0x08;
const MASK: u8 = 0x0a;
const POWER: u8 = 0x0b;
const RESET: u8 = 0x0c;
const MASKA: u8 = 0x0e;
const MASKB: u8 = 0x0f;
const STATUS1A: u8 = 0x3d;
const STATUS0: u8 = 0x40;

const SW0_PDWN1: u8 = 1 << 0;
const SW0_PDWN2: u8 = 1 << 1;
const SW0_MEAS_CC1: u8 = 1 << 2;
const SW0_MEAS_CC2: u8 = 1 << 3;
const SW0_PU_EN1: u8 = 1 << 6;
const SW0_PU_EN2: u8 = 1 << 7;

const STATUS0_VBUSOK: u8 = 1 << 7;
const STATUS0_ACTIVITY: u8 = 1 << 6;
const STATUS0_COMP: u8 = 1 << 5;

/// Comparator thresholds (MEASURE.MDAC, 42 mV steps) for a default-current
/// source: below ~1.6 V is Rd (or Ra), below ~0.2 V is Ra.
const MDAC_RD: u8 = 38;
const MDAC_RA: u8 = 4;

/// GPIO1, pin A3: the port's 5 V output switch (active high).
const GPIO1_BASE: usize = 0xff73_0000;
const VBUS_PIN: u32 = 3;
const GPIO_DR: usize = 0x00;
const GPIO_DDR: usize = 0x04;

const POLL_TICKS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Output off, the controller must be configured before reading TOGSS.
    Recovering,
    /// Toggling between source and sink, nothing attached.
    Toggling,
    /// Check a passive sink for the duration of tCCDebounce.
    Checking { cc2: bool, since: Instant, last: Instant },
    /// The switch is on but the rail has not been qualified yet.
    Rising { cc2: bool, since: Instant },
    /// PD sourcing is one-shot. A fault or removal requires pd-off.
    Blocked(&'static str),
    /// Supplying VBUS to a sink on CC1 (false) or CC2 (true).
    Source { cc2: bool },
    /// A source (charger, host) is attached.
    Sink { cc2: bool, missing: u8 },
}

pub struct TypeC {
    i2c: I2c,
    gpio: Mmio,
    state: State,
    ticks: u32,
    /// Consecutive source detections that did not check out (accessories,
    /// a charger's VBUS): back off so the log is not flooded.
    rejects: u32,
    device_id: u8,
    sink: Option<pd::Sink>,
    source: Option<pd::Source>,
    mode: PdMode,
    link: Option<fusb_pd::Link>,
}

impl TypeC {
    pub fn new(i2c: I2c, limits: Option<(u32, u32)>, source: Option<u32>) -> Result<Self, String> {
        let device_id = i2c
            .read_reg(FUSB302_ADDR, DEVICE_ID)
            .map_err(|err| format!("FUSB302 not answering: {err}"))?;
        if device_id >> 4 != 0x8 && device_id >> 4 != 0x9 {
            return Err(format!("unexpected FUSB302 device id {device_id:#04x}"));
        }
        let gpio = Mmio::map(GPIO1_BASE, 0x100, true)?;
        let sink = limits.and_then(|(pdo, uw)| pd::Sink::new(pdo, uw));
        let mut this = Self {
            i2c, gpio, state: State::Recovering, ticks: 0, rejects: 0, device_id, sink,
            source: source.and_then(pd::Source::new), mode: PdMode::Off, link: None,
        };
        this.vbus(false);
        this.configure()?;
        info!("USB-C: FUSB302 (id {device_id:#04x}) toggling between source and sink");
        Ok(this)
    }

    fn configure(&mut self) -> Result<(), String> {
        self.state = State::Recovering;
        self.link = None;
        self.w(RESET, 0x01)?; // software reset: registers to defaults
        self.w(POWER, 0x07)?; // bandgap, receiver, measure block
        self.w(CONTROL0, 0x24)?; // default USB current, interrupts masked (polled)
        self.w(MASK, 0xff)?;
        self.w(MASKA, 0xff)?;
        self.w(MASKB, 0x01)?;
        self.start_toggling()
    }

    fn sink_switches(cc2: bool) -> u8 {
        SW0_PDWN1 | SW0_PDWN2 | if cc2 { SW0_MEAS_CC2 } else { SW0_MEAS_CC1 }
    }

    fn w(&self, reg: u8, val: u8) -> Result<(), String> {
        self.i2c
            .write(FUSB302_ADDR, &[reg, val])
            .map_err(|err| format!("FUSB302 write {reg:#04x}: {err}"))
    }

    fn r(&self, reg: u8) -> Result<u8, String> {
        self.i2c
            .read_reg(FUSB302_ADDR, reg)
            .map_err(|err| format!("FUSB302 read {reg:#04x}: {err}"))
    }

    fn vbus(&self, on: bool) {
        let on = on && self.mode != PdMode::Sink;
        let bit = 1 << VBUS_PIN;
        self.gpio
            .w32(GPIO_DR, if on { self.gpio.r32(GPIO_DR) | bit } else { self.gpio.r32(GPIO_DR) & !bit });
        self.gpio.w32(GPIO_DDR, self.gpio.r32(GPIO_DDR) | bit);
    }

    fn vbus_on(&self) -> bool {
        self.gpio.r32(GPIO_DDR) & self.gpio.r32(GPIO_DR) & (1 << VBUS_PIN) != 0
    }

    fn start_toggling(&mut self) -> Result<(), String> {
        self.end_pd()?;
        self.w(CONTROL2, 0x00)?;
        // The toggle state machine drives the pulls itself.
        self.w(SWITCHES0, 0x00)?;
        self.w(CONTROL2, match self.mode {
            PdMode::Off => 0x03,    // DRP
            PdMode::Sink => 0x05,   // SNK only
            PdMode::Source => 0x27, // SRC only, stop only on Rd
        })?;
        self.state = State::Toggling;
        Ok(())
    }

    /// Comparator result on the measured CC line against `mdac`: true when
    /// the line is above the threshold.
    fn above(&self, mdac: u8) -> Result<bool, String> {
        self.w(MEASURE, mdac)?;
        sleep(Duration::from_micros(500));
        Ok(self.r(STATUS0)? & STATUS0_COMP != 0)
    }

    pub fn tick(&mut self) {
        self.tick_at(Instant::now());
    }

    pub(crate) fn tick_at(&mut self, now: Instant) {
        self.ticks = self.ticks.wrapping_add(1);
        if !self.fast_poll() && self.ticks % POLL_TICKS != 0 {
            return;
        }
        if let Err(err) = self.poll(now) {
            if self.mode == PdMode::Source {
                self.block_source("io_error");
                warn!("USB-C: {err}, PD source disabled");
                return;
            }
            warn!("USB-C: {err}; VBUS off, restarting detection");
            self.vbus(false);
            let _ = self.end_pd();
            // A failed reset or toggle write must not leave us polling
            // a stale attachment, possibly with the controller powered off.
            self.state = State::Recovering;
        }
    }

    pub fn fast_poll(&self) -> bool {
        self.pd_enabled() && !matches!(self.state, State::Recovering | State::Blocked(_))
            && !self.link.as_ref().is_some_and(|l| l.session.failed())
    }

    /// A role change must never cut power to a running device or restart
    /// negotiation with a charger attached. Also check hardware between ticks.
    pub fn set_pd(&mut self, mode: PdMode) -> Result<(), ModeError> {
        if (mode == PdMode::Sink && self.sink.is_none())
            || (mode == PdMode::Source && self.source.is_none())
        {
            return Err(ModeError::NoLimits);
        }
        if matches!(self.state, State::Blocked(_)) {
            if mode != PdMode::Off || !self.source_empty().map_err(ModeError::Io)? {
                return Err(ModeError::Busy);
            }
        } else if self.mode == mode {
            return Ok(());
        } else if self.state != State::Toggling || self.vbus_on()
            || self.r(STATUS0).map_err(ModeError::Io)? & STATUS0_VBUSOK != 0
            || self.r(STATUS1A).map_err(ModeError::Io)? & 0x38 != 0
        {
            return Err(ModeError::Busy);
        }
        self.vbus(false);
        let previous = self.mode;
        self.mode = mode;
        self.rejects = 0;
        if let Err(err) = self.configure() {
            self.mode = previous;
            if self.mode == PdMode::Source {
                self.block_source("io_error");
            }
            return Err(ModeError::Io(err));
        }
        Ok(())
    }

    pub fn pd_enabled(&self) -> bool {
        self.mode != PdMode::Off
    }

    pub fn display_session(&self) -> Option<u64> {
        if self.mode != PdMode::Source || !matches!(self.state, State::Source { .. }) || !self.vbus_on() {
            return None;
        }
        self.link.as_ref()?.session.connected_session()
    }

    pub fn display_active(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.session.display_active())
    }

    /// Queue a DisplayPort request on the active DFP contract. The regular service
    /// tick rechecks CC and VBUS before any packet reaches the FIFO.
    pub fn display_request(&mut self, request: DisplayRequest) -> Result<(), ModeError> {
        if self.mode == PdMode::Source && matches!(self.state, State::Source { .. })
            && self.link.as_mut().is_some_and(|l| l.session.display_request(request))
        {
            Ok(())
        } else {
            Err(ModeError::Busy)
        }
    }

    /// Cut output immediately without waiting for the sink to detach.
    pub fn stop_source(&mut self) -> Result<(), ModeError> {
        if self.mode != PdMode::Source {
            return Err(ModeError::Busy);
        }
        self.block_source("stopped");
        Ok(())
    }

    fn poll(&mut self, now: Instant) -> Result<(), String> {
        match self.state {
            State::Blocked(_) => Ok(()),
            State::Checking { cc2, since, last } => self.debounce_source(cc2, since, last, now),
            State::Rising { cc2, since } => self.check_supply(cc2, since, now),
            // Keep persistent I²C faults from resetting the chip on every poll.
            State::Recovering if self.ticks % (10 * POLL_TICKS) != 0 => Ok(()),
            State::Recovering => self.configure(),
            State::Toggling => {
                if self.rejects > 3 && self.ticks % (POLL_TICKS * 20) != 0 {
                    return Ok(());
                }
                let togss = (self.r(STATUS1A)? >> 3) & 7;
                match togss {
                    1 | 2 if self.mode == PdMode::Source => self.begin_source(togss == 2, now),
                    1 | 2 if self.mode == PdMode::Off => self.try_source(togss == 2),
                    5 | 6 if self.mode != PdMode::Source => {
                        let cc2 = togss == 6;
                        self.w(CONTROL2, 0x00)?;
                        self.w(SWITCHES0, Self::sink_switches(cc2))?;
                        info!("USB-C: power source attached (CC{})", if cc2 { 2 } else { 1 });
                        self.state = State::Sink { cc2, missing: 0 };
                        self.rejects = 0;
                        if self.mode == PdMode::Sink && self.r(STATUS0)? & STATUS0_VBUSOK != 0 {
                            self.start_pd(cc2, now)?;
                        }
                        Ok(())
                    }
                    1 | 2 | 5..=7 => {
                        self.rejects += 1;
                        self.start_toggling()
                    }
                    _ => Ok(()),
                }
            }
            State::Source { cc2 } if self.mode == PdMode::Source => self.service_source(cc2, now),
            State::Source { .. } => {
                // A sink's Rd keeps the line below the vRd limit.
                if self.above(MDAC_RD)? {
                    self.vbus(false);
                    info!("USB-C: device removed, VBUS off");
                    self.start_toggling()?;
                }
                Ok(())
            }
            State::Sink { cc2, missing } => {
                if self.r(STATUS0)? & STATUS0_VBUSOK != 0 {
                    self.state = State::Sink { cc2, missing: 0 };
                    if self.mode == PdMode::Sink {
                        self.poll_pd(cc2, now)?;
                    }
                } else {
                    self.end_pd()?;
                    // Allow up to 300 ms for a source to apply VBUS.
                    let limit = if self.fast_poll() { 75 } else { 3 };
                    if missing + 1 >= limit {
                        info!("USB-C: power source removed");
                        self.start_toggling()?;
                    } else {
                        self.state = State::Sink { cc2, missing: missing + 1 };
                    }
                }
                Ok(())
            }
        }
    }

    /// The toggle logic saw a pull-down while sourcing: check it, then
    /// switch VBUS on.
    fn try_source(&mut self, cc2: bool) -> Result<(), String> {
        self.w(CONTROL2, 0x00)?;
        let sw = if cc2 { SW0_PU_EN2 | SW0_MEAS_CC2 } else { SW0_PU_EN1 | SW0_MEAS_CC1 };
        self.w(SWITCHES0, sw)?;
        sleep(Duration::from_millis(2));
        let below_rd = !self.above(MDAC_RD)?;
        let above_ra = self.above(MDAC_RA)?;
        let vbus_present = self.r(STATUS0)? & STATUS0_VBUSOK != 0;
        let cc = if cc2 { 2 } else { 1 };
        if below_rd && above_ra && !vbus_present {
            self.vbus(true);
            info!("USB-C: device attached (CC{cc}), VBUS on");
            self.state = State::Source { cc2 };
            self.rejects = 0;
            return Ok(());
        }
        if self.rejects < 3 {
            info!(
                "USB-C: not powering the port (CC{cc}: Rd {below_rd}, above Ra {above_ra}, VBUS already present {vbus_present})"
            );
        }
        self.rejects += 1;
        self.start_toggling()
    }

    /// Simulate unplugging and replugging: VBUS off and no CC pulls for a
    /// second (the partner sees a detach, a bus-powered device resets),
    /// then detection starts over.
    pub fn replug(&mut self) -> Result<(), String> {
        info!("USB-C: replug requested, port off for 1 s");
        self.vbus(false);
        self.state = State::Recovering;
        self.w(CONTROL2, 0x00)?;
        self.w(SWITCHES0, 0x00)?;
        sleep(Duration::from_secs(1));
        self.rejects = 0;
        self.start_toggling()
    }

    /// Switch VBUS off (shutdown, suspend).
    pub fn stop(&mut self) {
        if self.mode == PdMode::Source {
            self.block_source("stopped");
            return;
        }
        if self.vbus_on() {
            info!("USB-C: VBUS off");
        }
        self.vbus(false);
        if let Err(err) = self.end_pd() {
            warn!("USB-C stop: {err}");
            self.state = State::Recovering;
        }
    }

    /// Resume after stop(), including a failed suspend. A charger that
    /// stayed attached should keep seeing Rd. Otherwise negotiate the role
    /// from scratch: the partner may have changed while we were asleep.
    pub fn resume(&mut self) {
        self.vbus(false);
        self.rejects = 0;
        if self.mode == PdMode::Source {
            self.block_source("stopped");
            return;
        }
        if let State::Sink { cc2, .. } = self.state {
            if self.r(POWER) == Ok(0x07)
                && self.r(SWITCHES0) == Ok(Self::sink_switches(cc2))
                && self.r(STATUS0).is_ok_and(|s| s & STATUS0_VBUSOK != 0)
            {
                self.state = State::Sink { cc2, missing: 0 };
                return;
            }
        }
        if let Err(err) = self.configure() {
            warn!("USB-C resume: {err}, retrying with VBUS off");
        }
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        let state = match self.state {
            State::Recovering => "restarting detection".to_string(),
            State::Toggling => "nothing attached".to_string(),
            State::Blocked(_) => "source disabled".to_string(),
            State::Checking { .. } => "checking sink".to_string(),
            State::Rising { .. } => "checking supply".to_string(),
            State::Source { cc2 } => format!("device attached (CC{}), supplying VBUS", if cc2 { 2 } else { 1 }),
            State::Sink { cc2, .. } => format!("power source attached (CC{})", if cc2 { 2 } else { 1 }),
        };
        let _ = writeln!(s, "state={state}");
        // CC1 is the plug's normal orientation (Linux TYPEC_ORIENTATION_NORMAL).
        if let State::Source { cc2 } | State::Sink { cc2, .. } = self.state {
            let _ = writeln!(s, "orientation={}", if cc2 { "reverse" } else { "normal" });
        }
        let _ = writeln!(s, "vbus_out={}", if self.vbus_on() { 1 } else { 0 });
        let _ = writeln!(s, "pd_mode={}", match self.mode {
            PdMode::Off => "off",
            PdMode::Sink => "sink",
            PdMode::Source => "source",
        });
        if let State::Blocked(reason) = self.state {
            let _ = writeln!(s, "pd_state={reason}");
        }
        if let Ok(st) = self.r(STATUS0) {
            let _ = writeln!(s, "vbus_present={}", if st & STATUS0_VBUSOK != 0 { 1 } else { 0 });
            if st & STATUS0_VBUSOK != 0 && self.vbus_on() == (self.mode == PdMode::Source) {
                if let Some(link) = &self.link {
                    let _ = writeln!(s, "pd_state={}", link.session.state());
                    if let Some(ma) = link.session.contract_ma() {
                        let _ = writeln!(s, "pd_contract_mv=5000\npd_contract_ma={ma}");
                        link.session.report_display(&mut s);
                    }
                }
            }
            // BC_LVL is meaningful only while measuring the selected CC
            // pin as a sink and with no signalling on the line.
            if matches!(self.state, State::Sink { .. })
                && st & (STATUS0_VBUSOK | STATUS0_ACTIVITY) == STATUS0_VBUSOK
            {
                let current = match st & 3 {
                    1 => "default",
                    2 => "1500mA",
                    3 => "3000mA",
                    _ => "unknown",
                };
                let _ = writeln!(s, "cc_advertisement={current}");
            }
        }
        if let Some(sink) = self.sink {
            let _ = writeln!(s, "sink_max_ma_at_5v={}", sink.max_ma());
            let _ = writeln!(s, "sink_operating_uw={}", sink.operating_uw);
        }
        if let Some(source) = self.source {
            let _ = writeln!(s, "source_max_ma_at_5v={}", source.max_ma());
        }
        let _ = writeln!(s, "fusb302_id={:#04x}", self.device_id);
        s
    }
}
