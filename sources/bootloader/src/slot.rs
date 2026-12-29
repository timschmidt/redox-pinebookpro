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

/// The partitions eligible for this boot, after accounting for the trial.
/// Only a manual menu choice can explicitly boot a failed slot again.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub primary: Slot,
    pub trial: bool,
    pub write_failed: bool,
    fallback: bool,
}

impl Plan {
    pub fn allows(self, boot_partition: Option<u32>) -> bool {
        match boot_partition.and_then(Slot::from_partition) {
            Some(slot) => slot == self.primary || self.fallback,
            None => false,
        }
    }
}

/// Never start an automatic trial unless its attempt was recorded. Even
/// when the default fails to open, a read-only ESP must not let the same
/// trial boot indefinitely.
pub fn begin(state: &SlotState, switch: bool, store: impl FnOnce(&SlotState) -> bool) -> Plan {
    let (slot, trial, update) = choose(state, switch);
    let write_failed = update.as_ref().is_some_and(|next| !store(next));
    let primary = if write_failed { state.default } else { slot };
    let other = primary.other();
    Plan {
        primary,
        trial: trial && !write_failed,
        write_failed,
        fallback: other == state.default
            || (state.try_slot != Some(other) && state.failed != Some(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial() -> SlotState {
        SlotState::parse(b"default=a\ntry=b\ntries=1\n").unwrap()
    }

    #[test]
    fn failed_write_excludes_the_uncharged_trial_even_as_fallback() {
        let plan = begin(&trial(), false, |next| {
            assert_eq!(next.tries, 0);
            false
        });
        assert_eq!(plan.primary, Slot::A);
        assert!(plan.write_failed && !plan.trial);
        assert!(plan.allows(Some(2)));
        assert!(!plan.allows(Some(3)));
    }

    #[test]
    fn last_attempt_rolls_back_and_stays_excluded() {
        let mut next = trial();
        let plan = begin(&next.clone(), false, |s| {
            next = SlotState::parse(&s.to_bytes()).unwrap();
            true
        });
        assert_eq!(plan.primary, Slot::B);
        assert!(plan.trial && plan.allows(Some(2)));
        assert_eq!(next.tries, 0);
        let expired = begin(&next.clone(), false, |s| {
            next = s.clone();
            true
        });
        assert_eq!(next.failed, Some(Slot::B));
        for plan in [expired, begin(&next, false, |_| unreachable!())] {
            assert_eq!(plan.primary, Slot::A);
            assert!(!plan.trial && !plan.allows(Some(3)));
        }
        let manual = begin(&next, true, |_| unreachable!());
        assert_eq!(manual.primary, Slot::B);
        assert!(manual.allows(Some(2)) && !manual.trial);
    }

    #[test]
    fn only_slots_on_this_disk_are_candidates() {
        let normal = SlotState::parse(b"default=b\n").unwrap();
        let plan = begin(&normal, false, |_| unreachable!());
        assert!(plan.allows(Some(2)) && plan.allows(Some(3)));
        assert!(!plan.allows(None) && !plan.allows(Some(1)) && !plan.allows(Some(4)));
        let skipped = begin(&trial(), true, |_| unreachable!());
        assert!(!skipped.trial && !skipped.allows(Some(3)));
    }
}
