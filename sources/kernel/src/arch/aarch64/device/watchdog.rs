//! DesignWare APB watchdog (RK3399 and others, "snps,dw-wdt").
//!
//! When present, the kernel arms it with the longest timeout and restarts it
//! from the BSP timer interrupt. A kernel hang that stops BSP timer interrupts
//! for longer than the timeout resets the board, which keeps unattended
//! hardware testing recoverable.
//!
//! A trial boot of an A/B system slot (`REDOX_SLOT_TRIAL=1` from the
//! bootloader) must also be confirmed: unless userspace writes
//! `/scheme/sys/trial_ok` (`redox-slot mark-good` does) within
//! `TRIAL_SECONDS`, the kernel stops restarting the watchdog, the board
//! resets, and the bootloader counts down the trial's boots and then goes
//! back to the default slot. A trial system that hangs in userspace (the
//! timer interrupts still running) then recovers without anyone at the
//! power button.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::dtb::{get_mmio_address, Fdt};

const WDT_CR: usize = 0x00;
const WDT_TORR: usize = 0x04;
const WDT_CCVR: usize = 0x08;
const WDT_CRR: usize = 0x0c;
const WDT_STAT: usize = 0x10;
const WDT_CRR_RESTART: u32 = 0x76;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Set once `reset_now` has run: the watchdog is no longer restarted.
static FORCED: AtomicU8 = AtomicU8::new(0);
/// Response mode bits written to WDT_CR.
static RMOD: AtomicUsize = AtomicUsize::new(0);

fn arm(virt: usize, rmod: u32) {
    unsafe {
        // TOP_INIT = TOP = 15: 2^31 watchdog clock cycles (~20 s at 100 MHz).
        write_volatile((virt + WDT_TORR) as *mut u32, 0xff);
        write_volatile((virt + WDT_CRR) as *mut u32, WDT_CRR_RESTART);
        let cr = read_volatile((virt + WDT_CR) as *const u32);
        write_volatile((virt + WDT_CR) as *mut u32, (cr & !0x2) | rmod | 0x1);
        write_volatile((virt + WDT_CRR) as *mut u32, WDT_CRR_RESTART);
    }
}

/// Re-arms the watchdog after system suspend (its power domain was off).
pub fn resume() {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 {
        arm(base, RMOD.load(Ordering::Relaxed) as u32);
    }
}

pub unsafe fn init(fdt: &Fdt<'_>) {
    let Some(node) = fdt.all_compatible(&["snps,dw-wdt"]).next() else {
        return;
    };
    let Some(phys) = node
        .reg()
        .and_then(|iter| iter.iter::<usize, usize>().next())
        .and_then(|region| region.ok())
        .and_then(|region| get_mmio_address(fdt, &node, &region))
    else {
        warn!("Watchdog without usable registers");
        return;
    };
    let virt =
        unsafe { crate::memory::map_device_memory(rmm::PhysicalAddress::new(phys), 0x100) }.data();
    // Response mode 1 when the interrupt can be delivered: the first
    // timeout interrupts (hang report from another CPU), the second
    // resets. Otherwise reset on the first timeout.
    let rmod = if register_interrupt(fdt, &node) { 0x2 } else { 0 };
    RMOD.store(rmod as usize, Ordering::Relaxed);
    arm(virt, rmod);
    BASE.store(virt, Ordering::Release);
    info!("Watchdog {:#x} armed, restarted from BSP timer tick", phys);
}

/// Resets the board through the watchdog: shortest timeout, reset on the
/// first one, no more restarts. Unlike PSCI SYSTEM_RESET this needs no
/// firmware. Returns after about a second if no reset happened, or at once
/// without a watchdog, so the caller can try another way. Writes what it
/// sees to the persistent log without taking locks: it runs from the
/// serial receive interrupt with the console locked.
pub fn reset_now() {
    use core::fmt::Write;
    let base = BASE.load(Ordering::Acquire);
    let mut w = super::hangdiag::Raw;
    if base == 0 {
        let _ = writeln!(w, "reset: no watchdog");
        return;
    }
    FORCED.store(1, Ordering::Release);
    let reg = |off: usize| unsafe { read_volatile((base + off) as *const u32) };
    let _ = writeln!(
        w,
        "reset: watchdog before cr {:#x} torr {:#x} ccvr {:#x} stat {:#x}",
        reg(WDT_CR),
        reg(WDT_TORR),
        reg(WDT_CCVR),
        reg(WDT_STAT)
    );
    unsafe {
        // TOP = 0: 2^16 watchdog clock cycles.
        write_volatile((base + WDT_TORR) as *mut u32, 0);
        let cr = read_volatile((base + WDT_CR) as *const u32);
        write_volatile((base + WDT_CR) as *mut u32, (cr & !0x2) | 0x1);
        write_volatile((base + WDT_CRR) as *mut u32, WDT_CRR_RESTART);
    }
    let (start, freq) = counter();
    let mut reported = false;
    while counter().0.wrapping_sub(start) < freq {
        if !reported && counter().0.wrapping_sub(start) > freq / 100 {
            reported = true;
            let _ = writeln!(
                w,
                "reset: watchdog after 10 ms cr {:#x} torr {:#x} ccvr {:#x} stat {:#x}",
                reg(WDT_CR),
                reg(WDT_TORR),
                reg(WDT_CCVR),
                reg(WDT_STAT)
            );
        }
        core::hint::spin_loop();
    }
    let _ = writeln!(w, "reset: watchdog did not reset the board");
}

/// Undoes `reset_now` after a reset that did not happen: normal timeout
/// and response mode again, restarted from the timer tick.
pub fn cancel_reset() {
    FORCED.store(0, Ordering::Release);
    resume();
}

/// How long a trial boot may take to confirm itself.
const TRIAL_SECONDS: u64 = 420;

const TRIAL_UNKNOWN: u8 = 0;
const TRIAL_NONE: u8 = 1;
const TRIAL_RUNNING: u8 = 2;
const TRIAL_CONFIRMED: u8 = 3;
const TRIAL_EXPIRED: u8 = 4;
static TRIAL: AtomicU8 = AtomicU8::new(TRIAL_UNKNOWN);
/// Counter value (CNTVCT_EL0) by which a running trial must be confirmed.
static TRIAL_DEADLINE: AtomicU64 = AtomicU64::new(0);

fn counter() -> (u64, u64) {
    let (count, freq): (u64, u64);
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) count);
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
    }
    (count, freq)
}

/// Whether the watchdog may be restarted (trial boot bookkeeping).
fn trial_allows_pet() -> bool {
    match TRIAL.load(Ordering::Relaxed) {
        TRIAL_UNKNOWN => {
            // Called from the timer interrupt, possibly before the boot
            // environment is known.
            let Some(env) = crate::startup::try_init_env() else {
                return true;
            };
            let trial = env
                .split(|&b| b == b'\n')
                .any(|line| line.trim_ascii() == b"REDOX_SLOT_TRIAL=1");
            if trial {
                let (now, freq) = counter();
                TRIAL_DEADLINE.store(now + TRIAL_SECONDS * freq, Ordering::Relaxed);
            }
            // A confirmation may have come first.
            let _ = TRIAL.compare_exchange(
                TRIAL_UNKNOWN,
                if trial { TRIAL_RUNNING } else { TRIAL_NONE },
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            true
        }
        TRIAL_RUNNING => {
            if counter().0 < TRIAL_DEADLINE.load(Ordering::Relaxed) {
                return true;
            }
            // Expired unless confirmed meanwhile.
            let expired = TRIAL
                .compare_exchange(
                    TRIAL_RUNNING,
                    TRIAL_EXPIRED,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok();
            if expired {
                // From this (BSP) tick too: the watchdog interrupt goes to
                // CPU 1, which may be the CPU that hangs with interrupts off.
                super::hangdiag::report("trial boot not confirmed (BSP)");
            }
            !expired
        }
        TRIAL_EXPIRED => false,
        _ => true,
    }
}

/// `/scheme/sys/trial_ok`: the trial boot got far enough.
pub fn trial_ok(_arg: &[u8], _token: &mut crate::sync::CleanLockToken) -> crate::syscall::error::Result<usize> {
    let old = TRIAL.swap(TRIAL_CONFIRMED, Ordering::AcqRel);
    match old {
        TRIAL_RUNNING => {
            info!("Trial boot confirmed; watchdog deadline cleared");
        }
        TRIAL_EXPIRED => {
            warn!("Trial boot confirmed after its deadline");
        }
        _ => {}
    }
    Ok(_arg.len())
}

#[inline]
pub fn pet() {
    let base = BASE.load(Ordering::Relaxed);
    if base != 0 && FORCED.load(Ordering::Relaxed) == 0 && trial_allows_pet() {
        unsafe { write_volatile((base + WDT_CRR) as *mut u32, WDT_CRR_RESTART) };
    }
}

/// Writes the context and syscall tables to the console and persistent log.
fn dump_tables() {
    use core::fmt::Write;
    let mut token = unsafe { crate::sync::CleanLockToken::new() };
    let mut w = super::hangdiag::Raw;
    for (name, table) in [
        ("context", crate::scheme::sys::context_table(&mut token)),
        ("syscall", crate::scheme::sys::syscall_table(&mut token)),
    ] {
        let _ = writeln!(w, "==== {name} ====");
        if let Ok(table) = table {
            let _ = w.write_str(&alloc::string::String::from_utf8_lossy(&table));
        }
    }
    let _ = writeln!(w, "==== end tables ====");
}

struct WatchdogIrq;

impl crate::dtb::irqchip::InterruptHandler for WatchdogIrq {
    fn irq_handler(&mut self, irq: u32, _token: &mut crate::sync::CleanLockToken) {
        let expired = TRIAL.load(Ordering::Acquire) == TRIAL_EXPIRED;
        super::hangdiag::report(if expired {
            "watchdog pre-timeout: trial boot not confirmed"
        } else {
            "watchdog pre-timeout: BSP timer ticks stopped"
        });
        if expired {
            // Kernel still alive, so userspace is stuck: say where. This takes
            // locks; if one is held forever, the reset still comes.
            dump_tables();
        }
        // Leave the watchdog interrupt pending so the second timeout resets
        // the board, but stop it from re-firing here.
        unsafe {
            crate::dtb::irqchip::IRQ_CHIP.irq_disable(irq);
            crate::dtb::irqchip::IRQ_CHIP.irq_eoi(irq);
        }
    }
}

fn register_interrupt<'a>(fdt: &Fdt<'a>, node: &crate::dtb::FdtNode<'a>) -> bool {
    use crate::dtb::{get_interrupt, irqchip::IRQ_CHIP};
    unsafe {
        let Some(irq) = get_interrupt(fdt, node, 0) else {
            return false;
        };
        let Some(ic_idx) = super::irqchip::ic_for_chip(fdt, node, 0) else {
            return false;
        };
        let ic = &mut IRQ_CHIP.irq_chip_list.chips[ic_idx].ic;
        if ic.irq_configure(irq).is_err() {
            return false;
        }
        let Ok(virq) = ic.irq_xlate(irq) else {
            return false;
        };
        let hwirq = match irq.gic_v3() {
            Some((0, id, _)) => id + 32,
            _ => return false,
        };
        // CPU logical 1 (MPIDR 0x1 on RK3399); delivered once it is online.
        if super::irqchip::gicv3::route_spi(hwirq, 0x1).is_err() {
            return false;
        }
        crate::dtb::irqchip::register_irq(virq as u32, alloc::boxed::Box::new(WatchdogIrq));
        IRQ_CHIP.irq_enable(virq as u32);
        info!("Watchdog interrupt hwirq {} routed to MPIDR 0x1", hwirq);
        true
    }
}
