//! One virtual keyboard and pointer, possibly many input producers.
//! Last close of a producer is the only notification guaranteed on
//! removal, including a host controller reset or driver exit.

use std::collections::{BTreeMap, BTreeSet};

pub type Buttons = [bool; 3];

#[derive(Default)]
struct Device {
    keys: BTreeSet<u8>,
    buttons: Buttons,
}

#[derive(Default)]
pub struct Pressed(BTreeMap<usize, Device>);

impl Pressed {
    pub fn down(&self, key: u8) -> bool {
        self.0.values().any(|device| device.keys.contains(&key))
    }

    /// Forward repeats from the same device. A second device holding
    /// the same key must not release it for the first.
    pub fn key(&mut self, id: usize, key: u8, pressed: bool) -> bool {
        if key == 0 {
            // A character event with no physical scancode.
            return true;
        }
        if pressed {
            let held = self.down(key);
            let repeat = !self.0.entry(id).or_default().keys.insert(key);
            !held || repeat
        } else {
            if let Some(device) = self.0.get_mut(&id) {
                device.keys.remove(&key);
            }
            !self.down(key)
        }
    }

    fn buttons(&self) -> Buttons {
        let mut result = [false; 3];
        for device in self.0.values() {
            for (down, held) in result.iter_mut().zip(device.buttons) {
                *down |= held;
            }
        }
        result
    }

    pub fn pointer(&mut self, id: usize, buttons: Buttons) -> Buttons {
        self.0.entry(id).or_default().buttons = buttons;
        self.buttons()
    }

    /// Return only the events needed to update the consumer's state.
    pub fn disconnect(&mut self, id: usize) -> (Vec<u8>, Option<Buttons>) {
        let before = self.buttons();
        let Some(device) = self.0.remove(&id) else {
            return (vec![], None);
        };
        let after = self.buttons();
        let released = device.keys.into_iter().filter(|&k| !self.down(k)).collect();
        (released, (before != after).then_some(after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_key_closes_once_and_reused_id_starts_empty() {
        let mut state = Pressed::default();
        assert!(state.key(7, 42, true));
        assert!(state.key(7, 42, true));
        assert!(state.down(42));
        assert_eq!(state.disconnect(7), (vec![42], None));
        assert!(!state.down(42));
        assert!(state.key(7, 3, true));
        assert!(state.key(7, 3, false));
        assert!(state.key(7, 0, true));
        assert_eq!(state.disconnect(7), (vec![], None));
    }

    #[test]
    fn removal_preserves_the_other_keyboard() {
        let mut state = Pressed::default();
        assert!(state.key(1, 42, true));
        assert!(!state.key(2, 42, true));
        assert!(state.key(2, 88, true));
        assert_eq!(state.disconnect(2), (vec![88], None));
        assert!(state.down(42));
        assert_eq!(state.disconnect(1), (vec![42], None));
        assert_eq!(state.disconnect(1), (vec![], None));
    }

    #[test]
    fn release_is_visible_only_after_the_last_keyboard() {
        let mut state = Pressed::default();
        state.key(1, 91, true);
        state.key(2, 91, true);
        assert!(!state.key(1, 91, false));
        assert!(state.down(91));
        assert!(state.key(2, 91, false));
        assert_eq!(state.disconnect(1), (vec![], None));
        assert_eq!(state.disconnect(2), (vec![], None));
    }

    #[test]
    fn only_release_buttons_without_another_owner() {
        let mut state = Pressed::default();
        let left = [true, false, false];
        let both = [true, false, true];
        assert_eq!(state.pointer(1, left), left);
        assert_eq!(state.pointer(2, both), both);
        assert_eq!(state.disconnect(2), (vec![], Some(left)));
        assert_eq!(state.pointer(3, left), left);
        assert_eq!(state.disconnect(1), (vec![], None));
        assert_eq!(state.disconnect(3), (vec![], Some([false; 3])));
    }
}
