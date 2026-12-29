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
const DEBOUNCE: usize = 0x48;
const PORTA_EOI: usize = 0x4c;

const EXT_PORTA: usize = 0x50;

const PMU_BASE: usize = 0xff31_0000;
// RK3399 TRM part 1, PMU_WAKEUP_CFG1: one falling-edge enable per GPIO0 pin.
// This is an ordinary RW register, not a GRF hiword-mask register.
const WAKEUP_CFG1: usize = 0x04;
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
    pub rails_off: bool,
    pub kernel: &'static [u8],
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
        let mut rails_off = false;
        let mut led = false;
        for word in words {
            match word {
                "edge" if mode == KeyMode::Level => mode = KeyMode::Edge,
                "debounce" if mode == KeyMode::Level => mode = KeyMode::LevelDebounce,
                "rails-off" if !rails_off => rails_off = true,
                "led=0xff720000,2,11" if !led => led = true,
                _ => return None,
            }
        }
        Some(Self {
            mode,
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

pub struct Wake {
    gpio0: Mmio,
    pmu: Mmio,
    // Keep the existing GPIO bank interrupt route as well.
    irq: Option<File>,
}

const KEY_REGS: [usize; 5] = [INTMASK, INTTYPE_LEVEL, INT_POLARITY, DEBOUNCE, INTEN];

pub struct Armed<'a> {
    gpio0: &'a Mmio,
    irq: Option<&'a mut File>,
    _edge: PmuEdge<'a>,
    saved: [u32; KEY_REGS.len()],
    led: u32,
}

impl Wake {
    /// `irq_path` is GPIO0's interrupt (from the device tree); it must be
    /// opened before powerd enters the null namespace.
    pub fn new(irq_path: Option<String>) -> Result<Self, String> {
        let irq = irq_path.and_then(|path| {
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
        })
    }

    pub fn arm(&mut self, mode: KeyMode) -> Result<Armed<'_>, &'static str> {
        let g = &self.gpio0;
        let mut armed = Armed {
            gpio0: g,
            irq: self.irq.as_mut(),
            _edge: PmuEdge::arm(&self.pmu, g)?,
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
        armed.ack_irq();
        replace(g, SWPORTA_DR, LED_GREEN, 0);
        Ok(armed)
    }
}

impl Armed<'_> {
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
