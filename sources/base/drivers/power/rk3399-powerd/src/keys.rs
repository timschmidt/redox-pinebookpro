//! Lid switch and power key from the device tree's `gpio-keys` nodes,
//! polled through the GPIO input registers (strictly read-only).

use log::{info, warn};

use crate::dt::{GpioKey, EV_KEY, EV_SW};
use crate::mmio::Mmio;
use crate::soc::Soc;

const GPIO_EXT_PORTA: usize = 0x50;
/// linux,code values (input-event-codes.h).
pub const KEY_POWER: u32 = 116;
const SW_LID: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    LidClosed,
    LidOpened,
    PowerPressed,
}

struct Input {
    key: GpioKey,
    regs: Mmio,
    /// Debounced state (true = pressed / lid closed).
    active: bool,
    /// Consecutive polls that disagreed with `active`.
    changed_polls: u32,
}

impl Input {
    fn new(key: GpioKey, soc: &Soc) -> Option<Self> {
        soc.prepare_gpio_clock(key.line.bank);
        if let Some(pins) = key.pins.as_ref() {
            soc.apply_pinmux(&key.label, pins);
        }
        let regs = Mmio::map(key.line.base, 0x100, false)
            .inspect_err(|err| warn!("{}: {err}", key.label))
            .ok()?;
        let mut this = Self {
            key,
            regs,
            active: false,
            changed_polls: 0,
        };
        this.active = this.read();
        info!(
            "{}: GPIO{} pin {} (active {}), {}",
            this.key.label,
            this.key.line.bank,
            this.key.line.pin,
            if this.key.line.active_low { "low" } else { "high" },
            if this.active { "active" } else { "inactive" }
        );
        Some(this)
    }

    fn read(&self) -> bool {
        let level = self.regs.r32(GPIO_EXT_PORTA) & (1 << self.key.line.pin) != 0;
        level != self.key.line.active_low
    }

    /// The new state once it has held for two polls.
    fn poll(&mut self) -> Option<bool> {
        if self.read() == self.active {
            self.changed_polls = 0;
            return None;
        }
        self.changed_polls += 1;
        if self.changed_polls < 2 {
            return None;
        }
        self.changed_polls = 0;
        self.active = !self.active;
        Some(self.active)
    }
}

pub struct Keys {
    lid: Option<Input>,
    power: Option<Input>,
}

impl Keys {
    pub fn new(keys: Vec<GpioKey>, soc: &Soc) -> Self {
        let mut this = Self {
            lid: None,
            power: None,
        };
        for key in keys {
            match (key.input_type, key.code) {
                (EV_SW, SW_LID) if this.lid.is_none() => this.lid = Input::new(key, soc),
                (EV_KEY, KEY_POWER) if this.power.is_none() => this.power = Input::new(key, soc),
                _ => info!("gpio-keys: ignoring {} (type {} code {})", key.label, key.input_type, key.code),
            }
        }
        this
    }

    pub fn is_empty(&self) -> bool {
        self.lid.is_none() && self.power.is_none()
    }

    /// Lid state, if there is a lid switch.
    pub fn lid_closed(&self) -> Option<bool> {
        self.lid.as_ref().map(|lid| lid.active)
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        if let Some(closed) = self.lid.as_mut().and_then(Input::poll) {
            events.push(if closed { Event::LidClosed } else { Event::LidOpened });
        }
        if let Some(true) = self.power.as_mut().and_then(Input::poll) {
            events.push(Event::PowerPressed);
        }
        events
    }
}
