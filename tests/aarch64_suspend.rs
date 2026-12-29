//! Host tests for /scheme/sys/suspend and CPU parking.
#[path = "../sources/kernel/src/arch/aarch64/suspend/inhibit.rs"]
mod inhibit;
#[path = "../sources/kernel/src/arch/aarch64/suspend/park.rs"]
mod park;
#[path = "../sources/kernel/src/arch/aarch64/suspend/request.rs"]
mod request;

#[test]
fn simultaneous_driver_io_and_parking_never_overlap() {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };
    let gate = inhibit::Gate::new();
    let entrants = AtomicUsize::new(0);
    let ready = Barrier::new(6);
    std::thread::scope(|threads| {
        for index in 0..6 {
            let (gate, entrants, ready) = (&gate, &entrants, &ready);
            threads.spawn(move || {
                ready.wait();
                for _ in 0..15_000 {
                    if index < 2 {
                        if let Some(_suspend) = gate.try_suspend() {
                            assert_eq!(entrants.swap(usize::MAX, SeqCst), 0);
                            assert_eq!(entrants.swap(0, SeqCst), usize::MAX);
                        }
                    } else if let Some(_driver) = gate.inhibit() {
                        assert!(entrants.fetch_add(1, SeqCst) < 4);
                        assert!((1..=4).contains(&entrants.fetch_sub(1, SeqCst)));
                    }
                }
            });
        }
    });
    drop(gate.try_suspend().unwrap());
}
