use core::sync::atomic::{AtomicU64, Ordering};

use spin::Once;

use super::{cpu::registers::control_regs, ic_for_chip, irqchip};
use crate::{
    context::{self, timeout},
    dtb::{get_interrupt, irqchip::IRQ_CHIP, Fdt},
    scheme::irq::irq_trigger,
    sync::CleanLockToken,
    time,
};
use syscall::{Error, Result, EINVAL, ENODEV};

bitflags! {
    struct TimerCtrlFlags: u32 {
        const ENABLE = 1 << 0;
        const IMASK = 1 << 1;
        const ISTATUS = 1 << 2;
    }
}

#[derive(Clone, Copy)]
struct TimerConfig {
    use_virtual: bool,
    clk_freq: u32,
    reload_count: u32,
    hwirq: u32,
    virq: u32,
}

static TIMER: Once<TimerConfig> = Once::new();

const CPUS: usize = syscall::MAX_CPU_COUNT as usize;
/// Per CPU, in counter units: when the next scheduler tick is due (0 = not
/// known yet), and when the interrupt currently armed fires. Ticks stay
/// periodic (time slices, timeouts, statistics); the interrupt fires earlier
/// when a sleeper on this CPU is due before the next tick, which used to
/// make every short sleep last until a tick (a 2 ms nanosleep took 17 ms).
static NEXT_TICK: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];
static ARMED: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];

fn counter() -> u64 {
    let ticks: u64;
    unsafe { core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) ticks) };
    ticks
}

/// Monotonic nanoseconds (see arch::time) to counter units, rounded up.
fn ns_to_counter(config: &TimerConfig, ns: u128) -> u64 {
    let freq = config.clk_freq as u128;
    u64::try_from((ns * freq).div_ceil(time::NANOS_PER_SEC)).unwrap_or(u64::MAX)
}

/// Arm this CPU's timer for `deadline` (counter units).
fn arm(config: &TimerConfig, cpu: usize, deadline: u64) {
    let now = counter();
    // At least 50 us: a sleeper that is due but cannot be woken yet (its
    // context locked by the code this interrupt preempted) must not turn
    // into an interrupt storm that keeps that code from finishing.
    let min = (config.reload_count as u64 / 200).max(1);
    let delta = deadline
        .saturating_sub(now)
        .clamp(min, 2 * config.reload_count as u64) as u32;
    program_delta(config, cpu, now, delta);
}

fn program_delta(config: &TimerConfig, cpu: usize, now: u64, delta: u32) {
    ARMED[cpu].store(now + delta as u64, Ordering::Relaxed);
    if config.use_virtual {
        unsafe { control_regs::vtmr_tval_write(delta) };
    } else {
        unsafe { control_regs::ptmr_tval_write(delta) };
    }
    let mut ctrl = read_ctrl(config);
    ctrl.insert(TimerCtrlFlags::ENABLE);
    ctrl.remove(TimerCtrlFlags::IMASK);
    write_ctrl(config, ctrl);
}

/// Arm for the next tick or this CPU's earliest sleeper, whichever is first.
fn rearm(config: &TimerConfig, cpu: usize) {
    let mut deadline = NEXT_TICK[cpu].load(Ordering::Relaxed);
    if let Some(wake) = context::switch::earliest_timer(crate::percpu::PercpuBlock::current()) {
        deadline = deadline.min(ns_to_counter(config, wake));
    }
    arm(config, cpu, deadline);
}

/// A sleeper was queued on this CPU (interrupts masked): fire for it if it is
/// due before the interrupt already armed.
pub(crate) fn timer_registered(wake: u128) {
    let Some(config) = TIMER.get() else {
        return;
    };
    let cpu = crate::cpu_id().get() as usize;
    if NEXT_TICK[cpu].load(Ordering::Relaxed) == 0 {
        return;
    }
    let deadline = ns_to_counter(config, wake);
    if deadline < ARMED[cpu].load(Ordering::Relaxed) {
        arm(config, cpu, deadline);
    }
}

/// Interrupt this CPU shortly (interrupts masked), so its next switch comes
/// soon: used when a sleeper's timer could not be registered yet.
pub(crate) fn retry_soon() {
    let Some(config) = TIMER.get() else {
        return;
    };
    let cpu = crate::cpu_id().get() as usize;
    if NEXT_TICK[cpu].load(Ordering::Relaxed) == 0 {
        return;
    }
    let soon = counter() + (config.reload_count as u64 / 200).max(1);
    if soon < ARMED[cpu].load(Ordering::Relaxed) {
        arm(config, cpu, soon);
    }
}

pub(crate) fn ready() -> bool {
    TIMER.get().is_some()
}

pub unsafe fn init(fdt: &Fdt<'_>) {
    let use_virtual = unsafe { !control_regs::vhe_present() };
    debug!("generic_timer use_virtual_timer = {:?}", use_virtual);

    let clk_freq = unsafe { control_regs::cntfrq_el0() };
    if clk_freq == 0 {
        error!("architected timer reports zero frequency");
        return;
    }

    let Some(node) = fdt
        .all_compatible(&["arm,armv8-timer", "arm,armv7-timer"])
        .next()
    else {
        error!("architected timer not found in devicetree");
        return;
    };
    let irq_index = if use_virtual { 2 } else { 1 };
    let Some(irq) = get_interrupt(fdt, &node, irq_index) else {
        error!("architected timer is missing interrupt index {}", irq_index);
        return;
    };
    debug!("architected timer irq = {:?}", irq);

    let Some(ic_idx) = ic_for_chip(fdt, &node, irq_index) else {
        error!("failed to find interrupt parent for architected timer");
        return;
    };
    let Ok(virq) = (unsafe { IRQ_CHIP.irq_chip_list.chips[ic_idx].ic.irq_xlate(irq) }) else {
        error!("failed to translate architected timer interrupt");
        return;
    };
    let Some(desc) = (unsafe { IRQ_CHIP.irq_desc.get(virq) }) else {
        error!(
            "architected timer virq {} is outside the descriptor table",
            virq
        );
        return;
    };

    let config = TimerConfig {
        use_virtual,
        clk_freq,
        reload_count: clk_freq / 100,
        hwirq: desc.basic.ic_irq,
        virq: virq as u32,
    };
    if config.reload_count == 0 {
        error!("architected timer frequency is too low");
        return;
    }

    info!(
        "architected timer virq = {} ({})",
        virq,
        if use_virtual {
            "virtual"
        } else {
            "non-secure physical"
        }
    );
    let config = TIMER.call_once(|| config);
    program_current(config);
    unsafe { IRQ_CHIP.irq_enable(config.virq) };
}

pub unsafe fn init_acpi(non_secure_physical_gsiv: u32, virtual_gsiv: u32) {
    let use_virtual = unsafe { !control_regs::vhe_present() };
    let clk_freq = unsafe { control_regs::cntfrq_el0() };
    if clk_freq == 0 {
        error!("architected timer reports zero frequency");
        return;
    }
    let hwirq = if use_virtual {
        virtual_gsiv
    } else {
        non_secure_physical_gsiv
    };
    let reload_count = clk_freq / 100;
    if reload_count == 0 {
        error!("architected timer frequency is too low");
        return;
    }
    let config = TIMER.call_once(|| TimerConfig {
        use_virtual,
        clk_freq,
        reload_count,
        hwirq,
        virq: hwirq,
    });
    info!(
        "architected timer virq = {} ({})",
        config.virq,
        if config.use_virtual {
            "virtual"
        } else {
            "non-secure physical"
        }
    );
    program_current(config);
    unsafe { IRQ_CHIP.irq_enable(config.virq) };
}

pub(crate) fn init_ap() -> Result<()> {
    let config = TIMER.get().ok_or_else(|| Error::new(ENODEV))?;
    if unsafe { control_regs::cntfrq_el0() } != config.clk_freq {
        return Err(Error::new(EINVAL));
    }
    program_current(config);
    irqchip::enable_local_irq(config.hwirq)
}

/// Bounded shallow sleep on the BSP. All other CPUs are off and local
/// IRQ delivery is masked in DAIF. The timer remains level-triggered,
/// so programming the next deadline drops the previous assertion.
pub(crate) fn freeze(seconds: u8, wake: Option<u32>) -> Result<(u64, bool, u32)> {
    let config = TIMER.get().ok_or(Error::new(ENODEV))?;
    let cpu = crate::cpu_id().get() as usize;
    let freq = u64::from(config.clk_freq);
    let span = freq * u64::from(seconds);
    // No scheduler tick is due with the other CPUs parked. Without a
    // wake SPI we can sleep until the deadline. TVAL is signed, so split
    // long waits on platforms with a high counter frequency.
    let step = if wake.is_some() {
        2 * u64::from(config.reload_count)
    } else {
        i32::MAX as u64
    };
    let result = irqchip::idle::with_timer(config.hwirq, wake, |signalled| {
        let start = counter();
        let mut waits = 0;
        loop {
            let now = counter();
            let elapsed = now.wrapping_sub(start);
            let interrupt = signalled();
            if interrupt || elapsed >= span {
                break Ok((elapsed * 1000 / freq, interrupt, waits));
            }
            // Refuse to spin for the full interval on a stuck interrupt
            // or on platforms where WFI is effectively a no-op.
            if waits >= 1000 * u32::from(seconds) {
                break Err(Error::new(syscall::EBUSY));
            }
            program_delta(config, cpu, now, step.min(span - elapsed) as u32);
            unsafe { core::arch::asm!("dsb sy", "isb", "wfi", options(nostack, preserves_flags)) };
            waits += 1;
        }
    });
    // Fire promptly once the other CPUs return and the BSP unmasks
    // interrupts. The normal tick handler accounts for elapsed time.
    arm(config, cpu, counter());
    result?
}

/// Consume one local timer interrupt while an AP is still booting.
///
/// This deliberately avoids the scheduler-facing timer handler: the AP does
/// not have a current context until after the boot handshake completes.
pub(crate) fn complete_ap_self_test(hwirq: u32, raw_iar: u32) -> bool {
    let Some(config) = TIMER.get().filter(|config| config.hwirq == hwirq) else {
        return false;
    };
    if !read_ctrl(config).contains(TimerCtrlFlags::ISTATUS) {
        return false;
    }

    let mut ctrl = read_ctrl(config);
    ctrl.insert(TimerCtrlFlags::IMASK);
    write_ctrl(config, ctrl);
    irqchip::end_root(raw_iar);
    program_current(config);
    true
}

fn read_ctrl(config: &TimerConfig) -> TimerCtrlFlags {
    TimerCtrlFlags::from_bits_truncate(if config.use_virtual {
        unsafe { control_regs::vtmr_ctrl() }
    } else {
        unsafe { control_regs::ptmr_ctrl() }
    })
}

fn write_ctrl(config: &TimerConfig, ctrl: TimerCtrlFlags) {
    if config.use_virtual {
        unsafe { control_regs::vtmr_ctrl_write(ctrl.bits()) };
    } else {
        unsafe { control_regs::ptmr_ctrl_write(ctrl.bits()) };
    }
}

fn program_current(config: &TimerConfig) {
    if config.use_virtual {
        unsafe { control_regs::vtmr_tval_write(config.reload_count) };
    } else {
        unsafe { control_regs::ptmr_tval_write(config.reload_count) };
    }
    let mut ctrl = read_ctrl(config);
    ctrl.insert(TimerCtrlFlags::ENABLE);
    ctrl.remove(TimerCtrlFlags::IMASK);
    write_ctrl(config, ctrl);
}

pub(crate) fn handle(hwirq: u32, raw_iar: u32, token: &mut CleanLockToken) -> bool {
    let Some(config) = TIMER.get().filter(|config| config.hwirq == hwirq) else {
        return false;
    };

    let mut ctrl = read_ctrl(config);
    if ctrl.contains(TimerCtrlFlags::ISTATUS) {
        ctrl.insert(TimerCtrlFlags::IMASK);
        write_ctrl(config, ctrl);
    }

    let cpu_id = crate::cpu_id();
    let cpu = cpu_id.get() as usize;

    // A tick, or an earlier interrupt for a sleeper (see NEXT_TICK)? Allow a
    // little slack so a tick that fires a bit early still counts.
    let now = counter();
    let reload = config.reload_count as u64;
    let next_tick = NEXT_TICK[cpu].load(Ordering::Relaxed);
    let is_tick = next_tick == 0 || now + reload / 16 >= next_tick;
    if is_tick {
        let mut next = if next_tick == 0 { now } else { next_tick } + reload;
        if next <= now {
            // Interrupts were held off for more than a tick: resynchronise.
            next = now + reload;
        }
        NEXT_TICK[cpu].store(next, Ordering::Relaxed);
    }

    if is_tick {
        super::hangdiag::tick(cpu);
    }

    if is_tick && cpu_id == crate::cpu_set::LogicalCpuId::BSP {
        *time::OFFSET.write(token.token()) += config.clk_freq as u128;
    }

    // The GIC CPU interface is local to the CPU which acknowledged this
    // interrupt. Complete it and re-arm the local timer before tick() can
    // switch to a context which may subsequently resume on another CPU.
    irqchip::end_root(raw_iar);
    rearm(config, cpu);

    if !is_tick {
        context::switch::timer_wakeup(token);
        return true;
    }

    if cpu_id == crate::cpu_set::LogicalCpuId::BSP {
        super::watchdog::pet();
        timeout::trigger(token);
        context::loadavg::sample(token);

        if let Ok(irq) = u16::try_from(config.virq) {
            irq_trigger(irq, token);
        }
    }
    context::switch::tick(token);
    true
}
