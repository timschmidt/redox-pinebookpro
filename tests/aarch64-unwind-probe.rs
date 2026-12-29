//! Exercise the static Rust unwinder independently of audio hardware.
use std::backtrace::{Backtrace, BacktraceStatus};
use std::panic;

#[inline(never)]
fn check() {
    assert_eq!(
        Backtrace::force_capture().status(),
        BacktraceStatus::Captured
    );
    let result = panic::catch_unwind(|| panic::panic_any(0x3399_u32));
    assert_eq!(result.unwrap_err().downcast_ref::<u32>(), Some(&0x3399));
}

fn main() {
    // The caught panics are deliberate. Report failed assertions via the
    // process status, without printing a misleading boot-time panic.
    panic::set_hook(Box::new(|_| {}));
    check();
    std::thread::spawn(check).join().unwrap();
    println!("PBP_UNWIND_OK");
}
