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
const INTEN: usize = 0x30;
const INTMASK: usize = 0x34;
const INTTYPE_LEVEL: usize = 0x38;
const INT_POLARITY: usize = 0x3c;
const DEBOUNCE: usize = 0x48;
const PORTA_EOI: usize = 0x4c;

const POWER_KEY: u32 = 1 << 5;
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
    /// Falling edge: wakes at once (the pads glitch when the PMU clamps
    /// them), which makes a suspend/resume cycle without a key press.
    Edge,
}

impl KeyMode {
    /// From the words after `mem` written to /scheme/power/suspend.
    pub fn from_args(arg: &[u8]) -> Self {
        let words = || arg.split(|b| b.is_ascii_whitespace());
        if words().any(|w| w == b"edge") {
            KeyMode::Edge
        } else if words().any(|w| w == b"debounce") {
            KeyMode::LevelDebounce
        } else {
            KeyMode::Level
        }
    }
}

pub struct Wake {
    gpio0: Mmio,
    saved: [u32; 5],
    /// The GPIO0 bank interrupt, held open so the kernel enables it in the
    /// GIC: TF-A wakes the system through the GIC (cluster wake-up), so a
    /// key interrupt that the GIC ignores cannot wake it. Linux does the
    /// same through gpio-keys' wakeup-source.
    irq: Option<File>,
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
            saved: [0; 5],
            irq,
        })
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

    fn update(&self, off: usize, clear: u32, set: u32) {
        self.gpio0.w32(off, (self.gpio0.r32(off) & !clear) | set);
    }

    /// Arm the power key interrupt (active low) and turn the green LED off.
    pub fn arm(&mut self, mode: KeyMode) {
        let g = &self.gpio0;
        self.saved = [INTEN, INTMASK, INTTYPE_LEVEL, INT_POLARITY, DEBOUNCE].map(|o| g.r32(o));
        self.update(INTEN, POWER_KEY, 0);
        let edge = if mode == KeyMode::Edge { POWER_KEY } else { 0 };
        self.update(INTTYPE_LEVEL, POWER_KEY, edge);
        self.update(INT_POLARITY, POWER_KEY, 0);
        let debounce = if mode == KeyMode::LevelDebounce { POWER_KEY } else { 0 };
        self.update(DEBOUNCE, POWER_KEY, debounce);
        g.w32(PORTA_EOI, POWER_KEY);
        self.update(INTMASK, POWER_KEY, 0);
        self.update(INTEN, 0, POWER_KEY);
        self.ack_irq();
        self.update(SWPORTA_DR, LED_GREEN, 0);
    }

    /// Undo [`Wake::arm`].
    pub fn disarm(&mut self) {
        let g = &self.gpio0;
        self.update(INTEN, POWER_KEY, 0);
        g.w32(PORTA_EOI, POWER_KEY);
        for (off, val) in [INTMASK, INTTYPE_LEVEL, INT_POLARITY, DEBOUNCE, INTEN]
            .into_iter()
            .zip([self.saved[1], self.saved[2], self.saved[3], self.saved[4], self.saved[0]])
        {
            self.update(off, POWER_KEY, val & POWER_KEY);
        }
        self.update(SWPORTA_DR, 0, LED_GREEN);
        self.ack_irq();
    }
}
