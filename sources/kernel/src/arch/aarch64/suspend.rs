//! System suspend through PSCI SYSTEM_SUSPEND.
//!
//! SYSTEM_SUSPEND must come from the last running CPU. The initiating CPU
//! therefore parks the others first: a Park IPI makes each save its
//! registers and call CPU_OFF from the interrupt handler. Then the
//! initiator saves its own registers and calls SYSTEM_SUSPEND. Firmware
//! keeps memory in self-refresh and resumes the initiator at the AP
//! trampoline, which restores the translation regime and enters
//! `__aarch64_resume_entry`; that restores the saved registers and returns
//! from `__aarch64_power_down` a second time, with 0. The initiator then
//! powers the other CPUs back on through the same path. Each CPU re-runs
//! its local GIC and timer setup, which the power-down lost. To the rest of
//! the kernel, a parked CPU merely spent a long time in an interrupt.
//!
//! Devices outside the kernel (display, storage, USB, ...) are the drivers'
//! business: on RK3399, TF-A powers most peripheral domains down.

use core::{
    arch::{asm, global_asm},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use alloc::{format, vec::Vec};
use syscall::{
    error::{Error, EBUSY, EINVAL, EIO, EOPNOTSUPP},
    Result,
};

pub(crate) mod inhibit;
mod park;
mod request;
use park::Park;
use request::Request;

use crate::{
    arch::device::{
        cpu::{boot, registers::control_regs},
        hangdiag, psci,
    },
    cpu_set::{LogicalCpuId, MAX_CPU_COUNT},
    percpu::PercpuBlock,
    sync::CleanLockToken,
};

/// Registers saved by `__aarch64_power_down`: x19-x30, sp, fpcr, fpsr, then
/// q0-q31 from offset 128.
#[repr(C, align(16))]
struct PowerContext {
    regs: [u64; 16],
    q: [u128; 32],
}

impl PowerContext {
    const fn new() -> Self {
        Self {
            regs: [0; 16],
            q: [0; 32],
        }
    }
}

global_asm!(
    r#"
    .arch_extension fp
    .arch_extension simd
    .section .text.aarch64_suspend, "ax"
    .balign 16

    // x0 = context, x1 = PSCI function, x2-x4 = arguments, x5 = 1 for HVC.
    // Returns the firmware's error, or 0 once resumed.
    .global __aarch64_power_down
__aarch64_power_down:
    stp x19, x20, [x0, #0]
    stp x21, x22, [x0, #16]
    stp x23, x24, [x0, #32]
    stp x25, x26, [x0, #48]
    stp x27, x28, [x0, #64]
    stp x29, x30, [x0, #80]
    mov x9, sp
    str x9, [x0, #96]
    mrs x9, fpcr
    str x9, [x0, #104]
    mrs x9, fpsr
    str x9, [x0, #112]
    add x9, x0, #128
    stp q0, q1, [x9, #0]
    stp q2, q3, [x9, #32]
    stp q4, q5, [x9, #64]
    stp q6, q7, [x9, #96]
    stp q8, q9, [x9, #128]
    stp q10, q11, [x9, #160]
    stp q12, q13, [x9, #192]
    stp q14, q15, [x9, #224]
    stp q16, q17, [x9, #256]
    stp q18, q19, [x9, #288]
    stp q20, q21, [x9, #320]
    stp q22, q23, [x9, #352]
    stp q24, q25, [x9, #384]
    stp q26, q27, [x9, #416]
    stp q28, q29, [x9, #448]
    stp q30, q31, [x9, #480]
    dsb sy
    mov x0, x1
    mov x1, x2
    mov x2, x3
    mov x3, x4
    cbnz x5, 1f
    // SMC #0 (see psci.rs for why this is encoded by hand). SMCCC keeps
    // x18-x30 and sp, so a refused call returns straight to the caller.
    .inst 0xd4000003
    ret
1:  hvc #0
    ret

    // Entered from the AP trampoline with the MMU on: x0 = boot arguments.
    .global __aarch64_resume_entry
__aarch64_resume_entry:
    ldr x1, [x0, #{resume_ctx}]
    ldr x9, [x1, #104]
    msr fpcr, x9
    ldr x9, [x1, #112]
    msr fpsr, x9
    add x9, x1, #128
    ldp q0, q1, [x9, #0]
    ldp q2, q3, [x9, #32]
    ldp q4, q5, [x9, #64]
    ldp q6, q7, [x9, #96]
    ldp q8, q9, [x9, #128]
    ldp q10, q11, [x9, #160]
    ldp q12, q13, [x9, #192]
    ldp q14, q15, [x9, #224]
    ldp q16, q17, [x9, #256]
    ldp q18, q19, [x9, #288]
    ldp q20, q21, [x9, #320]
    ldp q22, q23, [x9, #352]
    ldp q24, q25, [x9, #384]
    ldp q26, q27, [x9, #416]
    ldp q28, q29, [x9, #448]
    ldp q30, q31, [x9, #480]
    ldp x19, x20, [x1, #0]
    ldp x21, x22, [x1, #16]
    ldp x23, x24, [x1, #32]
    ldp x25, x26, [x1, #48]
    ldp x27, x28, [x1, #64]
    ldp x29, x30, [x1, #80]
    ldr x9, [x1, #96]
    mov sp, x9
    mov x0, #0
    ret
    .previous
"#,
    resume_ctx = const boot::RESUME_CTX_OFFSET,
);

unsafe extern "C" {
    fn __aarch64_power_down(
        ctx: *mut PowerContext,
        function: u64,
        arg0: u64,
        arg1: u64,
        arg2: u64,
        hvc: u64,
    ) -> i64;
    fn __aarch64_resume_entry();
}

/// EL1 registers that a power-down loses and the trampoline does not set.
struct SysRegs {
    ttbr0: u64,
    tpidr_el0: u64,
    tpidrro_el0: u64,
    sp_el0: u64,
    cntkctl: u64,
    mdscr: u64,
    contextidr: u64,
}

impl SysRegs {
    fn save() -> Self {
        let (sp_el0, cntkctl, mdscr, contextidr): (u64, u64, u64, u64);
        unsafe {
            asm!(
                "mrs {}, sp_el0",
                "mrs {}, cntkctl_el1",
                "mrs {}, mdscr_el1",
                "mrs {}, contextidr_el1",
                out(reg) sp_el0,
                out(reg) cntkctl,
                out(reg) mdscr,
                out(reg) contextidr,
                options(nomem, nostack)
            );
            Self {
                ttbr0: control_regs::ttbr0_el1(),
                tpidr_el0: control_regs::tpidr_el0(),
                tpidrro_el0: control_regs::tpidrro_el0(),
                sp_el0,
                cntkctl,
                mdscr,
                contextidr,
            }
        }
    }

    unsafe fn restore(&self) {
        unsafe {
            asm!(
                "msr sp_el0, {}",
                "msr cntkctl_el1, {}",
                "msr mdscr_el1, {}",
                "msr contextidr_el1, {}",
                in(reg) self.sp_el0,
                in(reg) self.cntkctl,
                in(reg) self.mdscr,
                in(reg) self.contextidr,
                options(nomem, nostack)
            );
            control_regs::tpidr_el0_write(self.tpidr_el0);
            control_regs::tpidrro_el0_write(self.tpidrro_el0);
            // The trampoline left the identity map in TTBR0.
            control_regs::ttbr0_el1_write(self.ttbr0);
            asm!("dsb ish", "tlbi vmalle1", "dsb ish", "isb", options(nostack));
        }
    }
}

/// Powers the current CPU down with `function` and comes back here.
/// `args` builds the call's arguments from the resume entry and context ID.
/// Ok after resuming (or when firmware returned at once without losing
/// state), Err with the firmware's code if it refused. Interrupts must be
/// masked.
unsafe fn power_down(function: u32, args: impl FnOnce(usize, usize) -> [u64; 3]) -> core::result::Result<(), i64> {
    let hvc = psci::uses_hvc().ok_or(-1i64)?;
    let mut ctx = PowerContext::new();
    let sys = SysRegs::save();
    let ctx_ptr = &mut ctx as *mut PowerContext;
    let (entry, ctx_id) = unsafe { boot::prepare_resume(__aarch64_resume_entry as *const () as usize, ctx_ptr as usize) }
        .ok_or(-1i64)?;
    let [a0, a1, a2] = args(entry, ctx_id);
    stage(2);
    let result = unsafe { __aarch64_power_down(ctx_ptr, u64::from(function), a0, a1, a2, u64::from(hvc)) };
    stage(3);
    let system = function == psci::PSCI_SYSTEM_SUSPEND_64;
    if system {
        hangdiag::resume_led(true);
        use core::fmt::Write;
        let _ = writeln!(crate::arch::device::hangdiag::Raw, "suspend: resume entry reached ({})", result as i32);
    }
    unsafe { sys.restore() };
    if result as i32 != 0 {
        return Err(i64::from(result as i32));
    }
    reinit_local();
    if system {
        hangdiag::resume_led(false);
    }
    Ok(())
}

/// Local interrupt state the power-down lost.
fn reinit_local() {
    // A parked CPU may own a logging lock. Use the same lock-free
    // diagnostics as the first instructions after SYSTEM_SUSPEND.
    use core::fmt::Write;
    let mut raw = hangdiag::Raw;
    if let Err(error) = crate::arch::device::irqchip::init_ap() {
        LOCAL_FAILED.store(true, Ordering::Release);
        let _ = writeln!(raw, "resume: local GIC init failed: {:?}", error);
    }
    if let Err(error) = crate::arch::device::generic_timer::init_ap() {
        LOCAL_FAILED.store(true, Ordering::Release);
        let _ = writeln!(raw, "resume: local timer init failed: {:?}", error);
    }
    // SGIs that were pending were dropped with the redistributor state.
    PercpuBlock::current().maybe_handle_tlb_shootdown();
}

/// Completed system suspends; drivers poll `/scheme/sys/resume_count` to
/// notice that their hardware lost its state.
static RESUME_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn resume_count(_token: &mut CleanLockToken) -> Result<Vec<u8>> {
    Ok(format!("{}\n", RESUME_COUNT.load(Ordering::Acquire)).into_bytes())
}

static PARK: [Park; MAX_CPU_COUNT as usize] = [const { Park::new() }; MAX_CPU_COUNT as usize];

fn park(cpu: LogicalCpuId) -> &'static Park {
    &PARK[cpu.get() as usize]
}

pub(crate) static SUSPEND_GATE: inhibit::Gate = inhibit::Gate::new();
static PARKED: AtomicUsize = AtomicUsize::new(0);
static RESUMED: AtomicUsize = AtomicUsize::new(0);
static PARK_FAILED: AtomicUsize = AtomicUsize::new(0);
static LOCAL_FAILED: AtomicBool = AtomicBool::new(false);

/// Per-CPU progress, for diagnosing a CPU that does not come back:
/// 1 park IPI taken, 2 powering off, 3 back in Rust, 4 local state restored.
static STAGE: [AtomicUsize; MAX_CPU_COUNT as usize] =
    [const { AtomicUsize::new(0) }; MAX_CPU_COUNT as usize];

fn stage(n: usize) {
    STAGE[PercpuBlock::current().cpu_id.get() as usize].store(n, Ordering::Release);
}

/// Park IPI: power this CPU off until the initiator turns it back on.
pub(crate) fn park_this_cpu(token: &mut CleanLockToken) {
    let Some(arrival) = park(PercpuBlock::current().cpu_id).arrive() else {
        return;
    };
    if !arrival.committed() {
        return;
    }
    stage(1);
    let result = unsafe {
        power_down(psci::PSCI_CPU_OFF, |_, _| {
            PARKED.fetch_add(1, Ordering::AcqRel);
            [0, 0, 0]
        })
    };
    if result.is_err() {
        PARK_FAILED.fetch_add(1, Ordering::AcqRel);
    }
    stage(4);
    RESUMED.fetch_add(1, Ordering::AcqRel);
    drop(arrival);
    crate::context::switch::drain_ipi_context_wakeups(token);
}

fn ticks() -> u64 {
    unsafe { control_regs::cntvct_el0() }
}

fn wait_until(timeout_ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let freq = u64::from(unsafe { control_regs::cntfrq_el0() });
    let start = ticks();
    while !done() {
        if ticks().wrapping_sub(start) > freq * timeout_ms / 1000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

struct Secondary {
    cpu: LogicalCpuId,
    mpidr: u64,
    target: (usize, usize),
    off_since: Option<u64>,
    start: Option<core::result::Result<(), psci::CpuOnError>>,
}

/// Wait for late CPU_OFF transitions as well as CPUs already off. The
/// caller preallocates all state before parking, when it can take locks.
fn unpark(cpus: &mut [Secondary]) -> usize {
    // On RK3399, AFFINITY_INFO can report OFF before the big cluster
    // finishes powering down. A racing CPU_ON leaves it ON_PENDING.
    // Measure the settling interval from each CPU's first OFF observation.
    let settle = u64::from(unsafe { control_regs::cntfrq_el0() }).div_ceil(50);
    wait_until(2000, || {
        let now = ticks();
        let mut done = true;
        for ap in cpus.iter_mut() {
            if park(ap.cpu).idle() {
                continue;
            }
            done = false;
            if ap.start.is_some() {
                continue;
            }
            if ap.off_since.is_none() && matches!(psci::affinity_info(ap.mpidr), Ok(1)) {
                ap.off_since = Some(ticks());
                continue;
            }
            if ap.off_since.is_some_and(|off| now.wrapping_sub(off) >= settle) {
                // CPU_ON is asynchronous. Never reissue it for this target.
                ap.start = Some(psci::cpu_on(ap.mpidr, ap.target.0, ap.target.1));
            }
        }
        done
    });
    cpus.iter().filter(|ap| matches!(ap.start, Some(Ok(())))).count()
}

/// Suspends the system to RAM until a wake-up source fires (root writes to
/// `/scheme/sys/suspend`). Returns once the system runs again.
///
/// Writing `park-test` parks and restarts the other CPUs without suspending.
pub fn system_suspend(arg: &[u8], token: &mut CleanLockToken) -> Result<usize> {
    suspend(Request::parse(arg).ok_or(Error::new(EINVAL))?, arg.len(), token)
}

/// Keep light sleep on its own file. Some earlier kernels treated any
/// unfamiliar write to sys/suspend as a request for SYSTEM_SUSPEND.
pub fn system_freeze(arg: &[u8], token: &mut CleanLockToken) -> Result<usize> {
    suspend(Request::freeze(arg).ok_or(Error::new(EINVAL))?, arg.len(), token)
}

fn suspend(request: Request, len: usize, token: &mut CleanLockToken) -> Result<usize> {
    // Testing CPU_OFF/CPU_ON does not require SYSTEM_SUSPEND. In
    // particular, QEMU virt can exercise this path without sleep support.
    let single_freeze = matches!(request, Request::Freeze { .. }) && crate::cpu_count() == 1;
    if (!single_freeze && psci::uses_hvc().is_none())
        || (matches!(request, Request::Mem { .. }) && !psci::supports(psci::PSCI_SYSTEM_SUSPEND_64))
    {
        return Err(Error::new(EOPNOTSUPP));
    }
    // Short I/O and IRQ batches should not make sleep depend on the
    // instant the caller reaches this syscall. HANDLES has been released
    // and we have not pinned the caller or parked a CPU yet. Give the
    // active drivers up to 50 ms of scheduler time to reach an idle gap.
    let start = ticks();
    let budget = u64::from(unsafe { control_regs::cntfrq_el0() }) / 20;
    let _exclusive = SUSPEND_GATE
        .suspend_when_idle(|| {
            if ticks().wrapping_sub(start) >= budget {
                return false;
            }
            crate::context::switch(token);
            ticks().wrapping_sub(start) < budget
        })
        .ok_or(Error::new(EBUSY))?;
    if !hangdiag::prepare_resume_led(matches!(request, Request::Mem { led: true })) {
        return Err(Error::new(EOPNOTSUPP));
    }
    // Firmware resumes the system on the boot CPU (Linux also suspends from
    // CPU 0), so move this context there first.
    let context = crate::context::current().clone();
    let old_affinity = {
        let mut guard = context.write(token.token());
        let old = guard.sched_affinity.to_raw();
        guard.sched_affinity = crate::cpu_set::LogicalCpuSet::empty();
        guard.sched_affinity.atomic_set(LogicalCpuId::BSP);
        old
    };
    while crate::cpu_id() != LogicalCpuId::BSP {
        crate::context::switch(token);
    }
    let outcome = suspend_on_bsp(request);
    context
        .write(token.token())
        .sched_affinity
        .override_from(&old_affinity);
    // The result is the write count: report the whole argument as written,
    // so a writer does not repeat the rest (and suspend again).
    outcome.map(|_| len)
}

fn suspend_on_bsp(request: Request) -> Result<usize> {
    let park_test = request == Request::ParkTest;
    let me = PercpuBlock::current().cpu_id;
    // Allocate and log before parking: a parked CPU may hold a lock.
    // CPU IDs are published contiguously. Only include online CPUs and
    // preflight all resume contexts while allocation can still take locks.
    // PSCI addresses are the ones used at boot, independent of the GIC.
    // Only SYSTEM_SUSPEND restarts the BSP. A single-CPU guest may
    // have no AP trampoline at all and can still idle on its timer.
    if matches!(request, Request::Mem { .. }) {
        boot::resume_target(me).ok_or(Error::new(EOPNOTSUPP))?;
    }
    let mut others: Vec<Secondary> = (1..crate::cpu_count())
        .map(|id| {
            let cpu = LogicalCpuId::new(id);
            let mpidr = boot::secondary_mpidr(cpu).ok_or(Error::new(EOPNOTSUPP))?;
            let target = boot::resume_target(cpu).ok_or(Error::new(EOPNOTSUPP))?;
            Ok(Secondary { cpu, mpidr, target, off_since: None, start: None })
        })
        .collect::<Result<_>>()?;
    if !others.iter().all(|ap| park(ap.cpu).idle()) {
        return Err(Error::new(EBUSY));
    }
    info!("suspend: on CPU {}, parking {} CPUs", me, others.len());
    if let Request::Freeze { seconds, wake } = request {
        info!("suspend: freeze timeout={} wake={:?}", seconds, wake);
    }

    let daif: u64;
    unsafe { asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nomem, nostack)) };
    PARKED.store(0, Ordering::Release);
    RESUMED.store(0, Ordering::Release);
    PARK_FAILED.store(0, Ordering::Release);
    LOCAL_FAILED.store(false, Ordering::Release);
    for ap in &others {
        park(ap.cpu).request();
    }
    if !others.is_empty() {
        crate::ipi::ipi(crate::ipi::IpiKind::Park, crate::ipi::IpiTarget::Other);
    }

    // A missed IPI must abort the whole round before *any* CPU powers
    // down. Otherwise a late handler can pass the request flag and turn
    // itself off after the BSP already decided it was still running.
    if !wait_until(1000, || others.iter().all(|ap| park(ap.cpu).ready())) {
        for ap in &others {
            park(ap.cpu).cancel();
        }
        wait_until(1000, || others.iter().all(|ap| park(ap.cpu).idle()));
        unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };
        warn!("suspend: park IPI timeout, cancelled before CPU_OFF");
        return Err(Error::new(EBUSY));
    }
    for ap in &others {
        park(ap.cpu).commit();
    }

    let all_off = wait_until(1000, || {
        PARKED.load(Ordering::Acquire) == others.len()
            && others
                .iter()
                .all(|ap| matches!(psci::affinity_info(ap.mpidr), Ok(1)))
    });
    let mut outcome = Err(Error::new(EBUSY));
    let mut asleep_ticks = 0;
    let mut frozen = None;
    if all_off && park_test {
        outcome = Ok(0);
    } else if let (true, Request::Freeze { seconds, wake }) = (all_off, request) {
        outcome = crate::arch::device::generic_timer::freeze(seconds, wake).map(|report| {
            frozen = Some(report);
            0
        });
    } else if all_off {
        use core::fmt::Write;
        let mut raw = crate::arch::device::hangdiag::Raw;
        let before = ticks();
        let result = unsafe {
            power_down(psci::PSCI_SYSTEM_SUSPEND_64, |entry, ctx_id| {
                // Lock-free: a parked CPU may hold the console lock.
                let _ = writeln!(raw, "suspend: SYSTEM_SUSPEND entry={:#x} ctx={:#x}", entry, ctx_id);
                [entry as u64, ctx_id as u64, 0]
            })
        };
        let _ = writeln!(raw, "suspend: back from SYSTEM_SUSPEND: {:?}", result);
        asleep_ticks = ticks().wrapping_sub(before);
        if result.is_ok() {
            crate::arch::device::watchdog::resume();
            RESUME_COUNT.fetch_add(1, Ordering::AcqRel);
            outcome = Ok(0);
        } else {
            outcome = Err(Error::new(EIO));
        }
    }
    let restarted = unpark(&mut others);
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };

    for ap in &others {
        let i = ap.cpu.get() as usize;
        let st = STAGE[i].load(Ordering::Acquire);
        if st != 4 {
            warn!(
                "suspend: CPU {} stuck at stage {}: CPU_ON result {:?}, affinity {:?}",
                ap.cpu,
                st,
                ap.start,
                psci::affinity_info(ap.mpidr)
            );
        }
        STAGE[i].store(0, Ordering::Release);
    }
    let freq = u64::from(unsafe { control_regs::cntfrq_el0() }).max(1);
    let failed = PARK_FAILED.load(Ordering::Acquire);
    let resumed = RESUMED.load(Ordering::Acquire);
    // A successful firmware return means drivers must restore their
    // devices, even when we subsequently fail to restart another CPU.
    // Keep RESUME_COUNT and the result of the write independent.
    let local_failed = LOCAL_FAILED.load(Ordering::Acquire);
    if local_failed || resumed != others.len() || restarted + failed != resumed
        || (all_off && failed != 0)
    {
        warn!(
            "suspend: incomplete restart: {} started, {} of {} returned, {} refused, local failure {}",
            restarted, resumed, others.len(), failed, local_failed
        );
        return Err(Error::new(EIO));
    }
    if park_test && outcome.is_ok() {
        info!("suspend: park-test: {} of {} CPUs restarted", resumed, others.len());
        return Ok(0);
    }
    if all_off && matches!(request, Request::Freeze { .. }) {
        if let Some((ms, interrupt, waits)) = frozen {
            info!(
                "suspend: freeze ended by {} after {} ms, {} waits, {} of {} CPUs restarted",
                if interrupt { "interrupt" } else { "timer" }, ms, waits, resumed, others.len()
            );
        } else {
            warn!("suspend: freeze failed: {:?}", outcome);
        }
        return outcome;
    }
    match &outcome {
        Ok(_) => {
            info!(
            "suspend: resumed after {} ms of counter time; {} of {} CPUs restarted",
            asleep_ticks * 1000 / freq,
            resumed,
            others.len()
            );
        }
        Err(_) if !all_off => {
            warn!(
            "suspend: CPU_OFF timeout, {} of {} attempted, {} refused, {} restarted",
            PARKED.load(Ordering::Acquire),
            others.len(),
            failed,
            restarted
            );
        }
        Err(_) => {
            warn!("suspend: SYSTEM_SUSPEND refused; {} CPUs restarted", restarted);
        }
    }
    outcome
}
