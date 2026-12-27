//! A/B system slots.
//!
//! An installation with two system slots keeps them in GPT partitions 2
//! (slot A) and 3 (slot B) of the boot disk, next to the boot partition
//! (partition 1), and its state in `redox\slot` on the boot partition:
//!
//! ```text
//! default=a     slot to boot normally
//! try=b         optional: boot this slot instead while tries remain
//! tries=2       boots of the trial slot left
//! failed=b      optional: a trial that ran out of tries (informational)
//! ```
//!
//! The file always has `SLOT_FILE_SIZE` bytes (padded with newlines), so
//! updates overwrite it in place and the firmware's FAT driver never has to
//! allocate. The running system confirms a trial with `redox-slot
//! mark-good`, which makes the trial slot the default; a trial that never
//! gets confirmed falls back to the default once its tries are used up.

use alloc::{format, string::String, vec::Vec};

pub const SLOT_FILE: &str = "redox\\slot";
pub const SLOT_FILE_SIZE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "a" | "A" => Some(Slot::A),
            "b" | "B" => Some(Slot::B),
            _ => None,
        }
    }

    pub fn other(self) -> Self {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub fn letter(self) -> char {
        match self {
            Slot::A => 'a',
            Slot::B => 'b',
        }
    }

    /// GPT partition number (1-based) on the boot disk.
    pub fn partition(self) -> u32 {
        match self {
            Slot::A => 2,
            Slot::B => 3,
        }
    }

    pub fn from_partition(n: u32) -> Option<Self> {
        match n {
            2 => Some(Slot::A),
            3 => Some(Slot::B),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotState {
    pub default: Slot,
    pub try_slot: Option<Slot>,
    pub tries: u32,
    pub failed: Option<Slot>,
}

impl SlotState {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let data = &data[..data.len().min(SLOT_FILE_SIZE)];
        let text = core::str::from_utf8(data).ok()?;
        let mut default = None;
        let mut state = SlotState {
            default: Slot::A,
            try_slot: None,
            tries: 0,
            failed: None,
        };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            match line.split_once('=') {
                Some(("default", v)) => default = Slot::parse(v),
                Some(("try", v)) => state.try_slot = Slot::parse(v),
                Some(("tries", v)) => state.tries = v.trim().parse().unwrap_or(0),
                Some(("failed", v)) => state.failed = Slot::parse(v),
                _ => {}
            }
        }
        state.default = default?;
        Some(state)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut s = String::from("# Redox A/B system slots; see redox-slot\n");
        s += &format!("default={}\n", self.default.letter());
        if let Some(t) = self.try_slot {
            s += &format!("try={}\ntries={}\n", t.letter(), self.tries);
        }
        if let Some(f) = self.failed {
            s += &format!("failed={}\n", f.letter());
        }
        let mut bytes = s.into_bytes();
        bytes.resize(SLOT_FILE_SIZE, b'\n');
        bytes
    }
}

/// The slot to boot, whether it is a trial boot, and the state to store
/// before booting (if it changed). `switch` boots the other slot this once
/// (boot menu), leaving the state alone.
pub fn choose(state: &SlotState, switch: bool) -> (Slot, bool, Option<SlotState>) {
    let (slot, trial, update) = match state.try_slot {
        Some(t) if state.tries > 0 => {
            let mut next = state.clone();
            next.tries -= 1;
            (t, true, Some(next))
        }
        Some(t) => {
            // The trial never got confirmed: give up on it.
            let mut next = state.clone();
            next.try_slot = None;
            next.tries = 0;
            next.failed = Some(t);
            (state.default, false, Some(next))
        }
        None => (state.default, false, None),
    };
    if switch {
        (slot.other(), false, None)
    } else {
        (slot, trial, update)
    }
}
