//! Pinebook Pro wake-up setup for system suspend: the power key (GPIO0_A5,
//! active low) as an interrupt the PMU can wake on, and the power LED.
//!
//! The green half of the LED (GPIO0_B3) must be off while suspended, as
//! Linux does: with it on the board does not wake. The red half (GPIO0_A2)
//! stays on, so the LED shows red while asleep.

use std::fs::File;
use std::io::{Read, Write};

use log::{info, warn};

use crate::mmio::Mmio;

pub const GPIO0_BASE: usize = 0xff72_0000;
const SWPORTA_DR: usize = 0x00;
const SWPORTA_DDR: usize = 0x04;
const INTEN: usize = 0x30;
const INTMASK: usize = 0x34;
const INTTYPE_LEVEL: usize = 0x38;
const INT_POLARITY: usize = 0x3c;
const INT_RAWSTATUS: usize = 0x44;
const DEBOUNCE: usize = 0x48;
const PORTA_EOI: usize = 0x4c;

const EXT_PORTA: usize = 0x50;

const PMU_BASE: usize = 0xff31_0000;
// RK3399 TRM part 1, PMU_WAKEUP_CFG1: one falling-edge enable per GPIO0 pin.
// This is an ordinary RW register, not a GRF hiword-mask register.
const WAKEUP_CFG1: usize = 0x04;
const WAKEUP_CFG4: usize = 0x10;
const PMU_INT_ST: usize = 0x2c;
const GPIO0_NEG_INT_ST: usize = 0x44;
const WAKEUP_STATUS: usize = 0x58;
const TIMEOUT_EN: u32 = 1 << 10;
const TIMEOUT_CNT: usize = 0xbc;
const COUNT_MASK: u32 = (1 << 20) - 1;
const LF_HZ: u32 = 32_768;
pub const POWER_PIN: u32 = 5;
const POWER_KEY: u32 = 1 << POWER_PIN;
const LED_GREEN: u32 = 1 << 11;

/// How the power key interrupt is armed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMode {
    /// Level low: fires while the key is held. The default: powerd keeps
    /// the key's supply on in sleep (see `Rk808::prepare_suspend`), so the
    /// line stays high until pressed.
    Level,
    /// Level low with the GPIO debounce filter. Its clock seems to stop in
    /// sleep: a press did not wake the board.
    LevelDebounce,
    /// Falling edge on the GPIO controller. Pad clamping can cause a
    /// spurious wake on entry to sleep.
    Edge,
}

pub struct Request {
    pub mode: KeyMode,
    pub timeout: Option<Timeout>,
    pub rails_off: bool,
    pub kernel: &'static [u8],
}

/// Light sleep keeps the PMU and the power rails in their running state.
/// Only the driver supplies the interrupt, from the bank it already owns.
pub struct Freeze(u8);

impl Freeze {
    pub fn parse(arg: &[u8]) -> Option<Self> {
        let mut words = std::str::from_utf8(arg).ok()?.split_ascii_whitespace();
        let value = words.next()?.strip_prefix("timeout=")?;
        if words.next().is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let seconds = value.parse().ok()?;
        (1..=10).contains(&seconds).then_some(Self(seconds))
    }
}

impl Request {
    /// Validate the whole write before changing any hardware. Only pass
    /// the kernel the arguments it consumes, including the board's LEDs.
    pub fn parse(arg: &[u8]) -> Option<Self> {
        let mut words = std::str::from_utf8(arg).ok()?.split_ascii_whitespace();
        if words.next()? != "mem" {
            return None;
        }
        let mut mode = KeyMode::Level;
        let mut timeout = None;
        let mut rails_off = false;
        let mut led = false;
        for word in words {
            match word {
                "edge" if mode == KeyMode::Level => mode = KeyMode::Edge,
                "debounce" if mode == KeyMode::Level => mode = KeyMode::LevelDebounce,
                s if s.starts_with("timeout=") && timeout.is_none() => {
                    timeout = Some(Timeout::parse(s.strip_prefix("timeout=")?)?);
                }
                "rails-off" if !rails_off => rails_off = true,
                "led=0xff720000,2,11" if !led => led = true,
                _ => return None,
            }
        }
        Some(Self {
            mode,
            timeout,
            rails_off,
            kernel: if led {
                b"mem led=0xff720000,2,11"
            } else {
                b"mem"
            },
        })
    }
}

fn replace(regs: &Mmio, off: usize, mask: u32, value: u32) {
    regs.w32(off, (regs.r32(off) & !mask) | (value & mask));
}

/// Whole seconds on the external 32 kHz clock selected by RK3399 TF-A
/// in power mode. The actual elapsed time depends on the firmware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout(u32);

impl Timeout {
    fn parse(seconds: &str) -> Option<Self> {
        if !seconds.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let count = seconds.parse::<u32>().ok()?.checked_mul(LF_HZ)?;
        (1..=COUNT_MASK).contains(&count).then_some(Self(count))
    }

    fn arm(self, pmu: &Mmio) -> Result<ArmedTimeout<'_>, &'static str> {
        if pmu.r32(WAKEUP_CFG4) & TIMEOUT_EN != 0 {
            return Err("PMU wake timeout is already in use");
        }
        let guard = ArmedTimeout {
            pmu,
            saved: pmu.r32(TIMEOUT_CNT),
        };
        replace(pmu, TIMEOUT_CNT, COUNT_MASK, self.0);
        if pmu.r32(TIMEOUT_CNT) & COUNT_MASK != self.0 {
            return Err("PMU timeout count did not latch");
        }
        replace(pmu, WAKEUP_CFG4, TIMEOUT_EN, TIMEOUT_EN);
        if pmu.r32(WAKEUP_CFG4) & TIMEOUT_EN == 0 {
            return Err("PMU timeout enable did not latch");
        }
        Ok(guard)
    }
}

struct ArmedTimeout<'a> {
    pmu: &'a Mmio,
    saved: u32,
}

impl Drop for ArmedTimeout<'_> {
    fn drop(&mut self) {
        // TF-A clears CFG4 on resume. On a failed entry we must disarm
        // the timeout ourselves before putting the old count back.
        if self.pmu.r32(WAKEUP_CFG4) & TIMEOUT_EN != 0 {
            replace(self.pmu, WAKEUP_CFG4, TIMEOUT_EN, 0);
        }
        replace(self.pmu, TIMEOUT_CNT, COUNT_MASK, self.saved);
        if self.pmu.r32(WAKEUP_CFG4) & TIMEOUT_EN != 0
            || (self.pmu.r32(TIMEOUT_CNT) ^ self.saved) & COUNT_MASK != 0
        {
            warn!("wake: PMU timeout failed to restore");
        }
    }
}

fn released(gpio0: &Mmio) -> bool {
    gpio0.r32(SWPORTA_DDR) & POWER_KEY == 0 && gpio0.r32(EXT_PORTA) & POWER_KEY != 0
}

/// TF-A enables GPIO wake globally in PMU_WAKEUP_CFG4 on suspend. The
/// per-pad edge detector is independent of the GPIO bank interrupt.
struct PmuEdge<'a> {
    pmu: &'a Mmio,
    saved: u32,
}

impl<'a> PmuEdge<'a> {
    fn arm(pmu: &'a Mmio, gpio0: &Mmio) -> Result<Self, &'static str> {
        if !released(gpio0) {
            return Err("GPIO0_A5 must be a released active-low input");
        }
        let saved = pmu.r32(WAKEUP_CFG1);
        let guard = Self { pmu, saved };
        pmu.w32(WAKEUP_CFG1, saved | POWER_KEY);
        if pmu.r32(WAKEUP_CFG1) & POWER_KEY == 0 {
            return Err("GPIO0_A5 falling-edge wake did not latch");
        }
        Ok(guard)
    }
}

impl Drop for PmuEdge<'_> {
    fn drop(&mut self) {
        replace(self.pmu, WAKEUP_CFG1, POWER_KEY, self.saved);
        if (self.pmu.r32(WAKEUP_CFG1) ^ self.saved) & POWER_KEY != 0 {
            warn!("wake: GPIO0_A5 falling-edge wake failed to restore");
        }
    }
}

/// A foreground test with read-only GPIO access. Never start another
/// daemon, claim interrupts, program the PMIC or enter suspend.
pub fn check() -> Result<(), String> {
    let gpio = Mmio::map(GPIO0_BASE, 0x100, false)?;
    let pmu = Mmio::map(PMU_BASE, 0x100, true)?;
    let guard = PmuEdge::arm(&pmu, &gpio)?;
    let before = guard.saved;
    let armed = pmu.r32(WAKEUP_CFG1);
    drop(guard);
    let restored = pmu.r32(WAKEUP_CFG1);
    if armed != (before | POWER_KEY) || restored != before {
        return Err(format!(
            "PMU_WAKEUP_CFG1: {before:#x} -> {armed:#x} -> {restored:#x}"
        ));
    }
    println!("PBP_WAKE_OK PMU_WAKEUP_CFG1 {before:#x} -> {armed:#x} -> {restored:#x}");
    Ok(())
}

/// Exercise the optional timer without touching the PMIC or entering sleep.
pub fn check_timeout() -> Result<(), String> {
    let pmu = Mmio::map(PMU_BASE, 0x100, true)?;
    let read = || (pmu.r32(WAKEUP_CFG4), pmu.r32(TIMEOUT_CNT));
    let before = read();
    let timeout = Timeout(10 * LF_HZ);
    let guard = timeout.arm(&pmu)?;
    let armed = read();
    drop(guard);
    let after = read();
    let report = format!("PMU_WAKEUP_CFG4,TIMEOUT_CNT {before:x?} -> {armed:x?} -> {after:x?}");
    if armed != (before.0 | TIMEOUT_EN, (before.1 & !COUNT_MASK) | timeout.0) || after != before {
        return Err(report);
    }
    println!("PBP_TIMEOUT_OK {report}");
    Ok(())
}

pub struct Wake {
    gpio0: Mmio,
    pmu: Mmio,
    // Keep the existing GPIO bank interrupt route as well.
    irq: Option<File>,
    spi: Option<u32>,
}

const KEY_REGS: [usize; 5] = [INTMASK, INTTYPE_LEVEL, INT_POLARITY, DEBOUNCE, INTEN];

pub struct Armed<'a> {
    pmu: &'a Mmio,
    gpio0: &'a Mmio,
    irq: Option<&'a mut File>,
    _edge: Option<PmuEdge<'a>>,
    _timeout: Option<ArmedTimeout<'a>>,
    saved: [u32; KEY_REGS.len()],
    led: u32,
}

impl Wake {
    /// Open GPIO0's interrupt before entering the null namespace.
    pub fn new(route: Option<(String, Option<u32>)>) -> Result<Self, String> {
        let spi = route.as_ref().and_then(|r| r.1);
        let irq = route.and_then(|(path, _)| {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true) // the irq scheme hands out interrupts on O_CREAT
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .inspect(|_| info!("wake: holding GPIO0 interrupt {path}"))
                .inspect_err(|err| warn!("wake: cannot open {path}: {err}"))
                .ok()
        });
        Ok(Self {
            gpio0: Mmio::map(GPIO0_BASE, 0x100, true)?,
            pmu: Mmio::map(PMU_BASE, 0x100, true)?,
            irq,
            spi,
        })
    }

    pub fn arm(
        &mut self,
        mode: KeyMode,
        timeout: Option<Timeout>,
    ) -> Result<Armed<'_>, &'static str> {
        self.arm_key(mode, true, timeout)
    }

    pub fn freeze(&mut self, request: Freeze) -> Result<(Armed<'_>, String), &'static str> {
        let spi = self.spi.filter(|_| self.irq.is_some()).ok_or("GPIO0 SPI unavailable")?;
        let command = format!("timeout={} wake-spi={spi}", request.0);
        let armed = self.arm_key(KeyMode::Edge, false, None)?;
        Ok((armed, command))
    }

    fn arm_key(
        &mut self,
        mode: KeyMode,
        deep: bool,
        timeout: Option<Timeout>,
    ) -> Result<Armed<'_>, &'static str> {
        let g = &self.gpio0;
        if !released(g) {
            return Err("GPIO0_A5 must be a released active-low input");
        }
        let mut armed = Armed {
            pmu: &self.pmu,
            gpio0: g,
            irq: self.irq.as_mut(),
            _edge: deep.then(|| PmuEdge::arm(&self.pmu, g)).transpose()?,
            _timeout: timeout.map(|t| t.arm(&self.pmu)).transpose()?,
            saved: KEY_REGS.map(|off| g.r32(off)),
            led: g.r32(SWPORTA_DR),
        };
        replace(g, INTEN, POWER_KEY, 0);
        let edge = if mode == KeyMode::Edge { POWER_KEY } else { 0 };
        replace(g, INTTYPE_LEVEL, POWER_KEY, edge);
        replace(g, INT_POLARITY, POWER_KEY, 0);
        let debounce = if mode == KeyMode::LevelDebounce {
            POWER_KEY
        } else {
            0
        };
        replace(g, DEBOUNCE, POWER_KEY, debounce);
        g.w32(PORTA_EOI, POWER_KEY);
        replace(g, INTMASK, POWER_KEY, 0);
        replace(g, INTEN, POWER_KEY, POWER_KEY);
        if g.r32(INTEN) & POWER_KEY == 0 || g.r32(INTMASK) & POWER_KEY != 0
            || g.r32(INTTYPE_LEVEL) & POWER_KEY != edge || g.r32(INT_POLARITY) & POWER_KEY != 0
            || g.r32(DEBOUNCE) & POWER_KEY != debounce
        {
            return Err("GPIO0_A5 interrupt configuration did not latch");
        }
        armed.ack_irq();
        replace(g, SWPORTA_DR, LED_GREEN, 0);
        Ok(armed)
    }
}

// TF-A v2.16.0 clears PMU_WAKEUP_STATUS and WAKEUP_CFG4 before
// returning to the OS. Capture both sides of the call, including the
// separate GPIO edge latches. Never clear a latch just to diagnose it.
#[derive(Clone, Copy)]
struct Sample {
    released: bool,
    pending: bool,
    falling: bool,
    status: u32,
    int_status: u32,
    cfg4: u32,
}

impl std::fmt::Display for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "released={} gpio_raw={} pmu_falling={} status={:#x} int_status={:#x} cfg4={:#x}",
            self.released as u8, self.pending as u8, self.falling as u8,
            self.status, self.int_status, self.cfg4)
    }
}

pub struct Attempt {
    before: Sample,
    after: Sample,
    pub result: std::io::Result<()>,
}

impl Attempt {
    pub fn report(&self, request: &Request, resumed: bool, rtc: (Option<i64>, Option<i64>)) -> String {
        let elapsed = rtc.0.zip(rtc.1)
            .and_then(|(start, end)| end.checked_sub(start))
            .filter(|_| resumed)
            .filter(|seconds| *seconds >= 0)
            .map_or_else(|| "unknown".into(), |delta| delta.to_string());
        let errno = self.result.as_ref().err().map_or(0, |e| e.raw_os_error().unwrap_or(libc::EIO));
        let requested = self.before.released && !self.before.pending;
        format!(
            "mode={:?} timeout_s={} rails_off={} requested={} resumed={} errno={errno} rtc_elapsed_s={elapsed}\n\
             before {}\nafter {}\n",
            request.mode, request.timeout.map_or(0, |t| t.0 / LF_HZ), request.rails_off as u8,
            requested as u8, resumed as u8, self.before, self.after,
        )
    }
}

impl Armed<'_> {
    /// Sample before the GPIO guard acknowledges the interrupt and
    /// restores the pin. An edge during preparation can outlive the press.
    pub fn attempt(&self, suspend: impl FnOnce() -> std::io::Result<()>) -> Attempt {
        let sample = || Sample {
            released: self.released(),
            pending: self.gpio0.r32(INT_RAWSTATUS) & POWER_KEY != 0,
            falling: self.pmu.r32(GPIO0_NEG_INT_ST) & POWER_KEY != 0,
            status: self.pmu.r32(WAKEUP_STATUS),
            int_status: self.pmu.r32(PMU_INT_ST),
            cfg4: self.pmu.r32(WAKEUP_CFG4),
        };
        let before = sample();
        let result = if before.released && !before.pending {
            suspend()
        } else {
            Err(std::io::Error::from_raw_os_error(libc::EBUSY))
        };
        Attempt { before, after: sample(), result }
    }

    pub fn released(&self) -> bool {
        released(self.gpio0)
    }

    /// Acknowledge a pending GPIO0 interrupt, so the kernel unmasks it.
    fn ack_irq(&mut self) {
        if let Some(f) = self.irq.as_mut() {
            let mut count = [0u8; size_of::<usize>()];
            if f.read(&mut count).unwrap_or(0) == count.len() {
                let _ = f.write(&count);
            }
        }
    }
}

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        let g = self.gpio0;
        replace(g, INTEN, POWER_KEY, 0);
        g.w32(PORTA_EOI, POWER_KEY);
        for (off, val) in KEY_REGS.into_iter().zip(self.saved) {
            replace(g, off, POWER_KEY, val);
        }
        replace(g, SWPORTA_DR, LED_GREEN, self.led);
        self.ack_irq();
    }
}
