use crate::{arch::device::psci, sync::CleanLockToken};

fn halt_after_failed_psci(operation: &str, error: psci::CallError) -> ! {
    use core::fmt::Write;
    // No logger: the caller may hold the console lock (serial magic key).
    let _ = writeln!(
        crate::arch::device::hangdiag::Raw,
        "PSCI {} failed: {:?}",
        operation,
        error
    );
    loop {
        unsafe {
            crate::arch::interrupt::disable();
            crate::arch::interrupt::halt();
        }
    }
}

/// Serial magic key reset. Like `emergency_reset`, but if neither the
/// watchdog nor PSCI resets the board it says so and returns, so that the
/// console and the rest of the system keep working.
pub unsafe fn magic_reset() {
    use core::fmt::Write;
    crate::arch::device::watchdog::reset_now();
    let _ = writeln!(crate::arch::device::hangdiag::Raw, "reset: trying PSCI");
    if let Err(error) = psci::system_reset() {
        let _ = writeln!(
            crate::arch::device::hangdiag::Raw,
            "reset: PSCI SYSTEM_RESET failed: {:?}; carrying on",
            error
        );
    }
    crate::arch::device::watchdog::cancel_reset();
}

pub unsafe fn kreset() -> ! {
    println!("kreset");
    match psci::system_reset() {
        Ok(()) => unreachable!(),
        Err(error) => halt_after_failed_psci("SYSTEM_RESET", error),
    }
}

pub unsafe fn emergency_reset() -> ! {
    crate::arch::device::watchdog::reset_now();
    {
        use core::fmt::Write;
        let _ = writeln!(crate::arch::device::hangdiag::Raw, "reset: trying PSCI");
    }
    match psci::system_reset() {
        Ok(()) => unreachable!(),
        Err(error) => halt_after_failed_psci("SYSTEM_RESET", error),
    }
}

/// Give a userspace power driver that registered a kstop handle (the
/// `kernel.acpi` scheme; on boards without ACPI, e.g. a PMIC driver) one
/// second to power the board off. Firmware PSCI SYSTEM_OFF is not
/// implemented on every board (the Pinebook Pro's TF-A just halts).
fn userspace_shutdown(token: &mut CleanLockToken) {
    #[cfg(feature = "acpi")]
    {
        use crate::{context, scheme::acpi, time};

        if !acpi::register_kstop(token) {
            return;
        }
        println!("Waiting one second for the userspace power driver");
        let initial = time::monotonic(token);
        loop {
            let _ = context::switch(token);
            if time::monotonic(token) - initial > time::NANOS_PER_SEC {
                println!("No power off from userspace, falling back to PSCI");
                return;
            }
        }
    }
}

pub unsafe fn kstop(token: &mut CleanLockToken) -> ! {
    println!("kstop");
    userspace_shutdown(token);
    match psci::system_off() {
        Ok(()) => unreachable!(),
        Err(error) => halt_after_failed_psci("SYSTEM_OFF", error),
    }
}

/// Called after a fatal kernel error has been reported. Waits a few seconds
/// so the report can drain from the console, then resets through PSCI so an
/// unattended board recovers (comparable to Linux `panic=10`).
pub fn fatal_reboot() -> ! {
    const DELAY_SECONDS: u64 = 10;
    println!("Rebooting in {} seconds", DELAY_SECONDS);
    unsafe {
        let freq: u64;
        let start: u64;
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
        core::arch::asm!("isb; mrs {}, cntpct_el0", out(reg) start);
        loop {
            let now: u64;
            core::arch::asm!("isb; mrs {}, cntpct_el0", out(reg) now);
            if freq == 0 || now.wrapping_sub(start) >= freq * DELAY_SECONDS {
                break;
            }
        }
        emergency_reset()
    }
}
