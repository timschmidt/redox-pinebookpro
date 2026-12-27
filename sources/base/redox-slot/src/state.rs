//! `redox\slot` on the boot partition; the bootloader reads and updates the
//! same format (bootloader src/slot.rs).

use std::fmt;

/// Fixed file size: updates overwrite it in place.
pub const SLOT_FILE_SIZE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn parse(s: &str) -> Option<Self> {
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

    /// GPT partition number (1-based); the boot partition is 1.
    pub fn partition(self) -> usize {
        match self {
            Slot::A => 2,
            Slot::B => 3,
        }
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.letter().to_ascii_uppercase())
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
    pub fn new(default: Slot) -> Self {
        SlotState {
            default,
            try_slot: None,
            tries: 0,
            failed: None,
        }
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        let data = &data[..data.len().min(SLOT_FILE_SIZE)];
        let text = std::str::from_utf8(data).ok()?;
        let mut default = None;
        let mut state = SlotState::new(Slot::A);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = SlotState {
            default: Slot::A,
            try_slot: Some(Slot::B),
            tries: 2,
            failed: None,
        };
        let b = s.to_bytes();
        assert_eq!(b.len(), SLOT_FILE_SIZE);
        assert_eq!(SlotState::parse(&b), Some(s));
    }
}
