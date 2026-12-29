//! Run both sides of the A/B disk protocol in one host test.
#![allow(dead_code)]

extern crate alloc;

#[path = "../sources/bootloader/src/slot.rs"]
mod firmware;
#[path = "../sources/base/redox-slot/src/gpt.rs"]
mod gpt;
#[path = "../sources/base/redox-slot/src/identity.rs"]
mod identity;
#[path = "../sources/base/redox-slot/src/state.rs"]
mod userspace;

#[test]
fn app_and_firmware_round_trip_each_other() {
    for default in [userspace::Slot::A, userspace::Slot::B] {
        let mut state = userspace::SlotState::new(default);
        state.try_slot = Some(default.other());
        state.tries = 2;
        for remaining in [1, 0] {
            let boot = firmware::SlotState::parse(&state.to_bytes()).unwrap();
            let plan = firmware::begin(&boot, false, |s| {
                state = userspace::SlotState::parse(&s.to_bytes()).unwrap();
                true
            });
            assert_eq!(state.tries, remaining);
            assert_eq!(plan.primary.letter(), default.other().letter());
            assert!(plan.trial && plan.allows(Some(default.partition() as u32)));
        }
        let boot = firmware::SlotState::parse(&state.to_bytes()).unwrap();
        let plan = firmware::begin(&boot, false, |s| {
            state = userspace::SlotState::parse(&s.to_bytes()).unwrap();
            true
        });
        assert!(!plan.trial);
        assert_eq!(plan.primary.letter(), default.letter());
        assert_eq!(state.failed, Some(default.other()));
        assert_eq!(state.try_slot, None);
    }
}
