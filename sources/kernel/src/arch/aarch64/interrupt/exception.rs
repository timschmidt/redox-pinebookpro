use ::syscall::Exception;
use rmm::VirtualAddress;

use crate::{
    context::signal::excp_handler,
    memory::{ArchIntCtx, GenericPfFlags},
    sync::CleanLockToken,
    syscall,
};

use super::InterruptStack;

exception_stack!(synchronous_exception_at_el1_with_sp0, |stack| {
    println!("Synchronous exception at EL1 with SP0");
    stack.trace();
    crate::arch::stop::fatal_reboot();
});

fn exception_code(esr: usize) -> u8 {
    ((esr >> 26) & 0x3f) as u8
}
fn iss(esr: usize) -> u32 {
    (esr & 0x01ff_ffff) as u32
}

unsafe fn far_el1() -> usize {
    unsafe {
        let ret: usize;
        core::arch::asm!("mrs {}, far_el1", out(reg) ret);
        ret
    }
}

unsafe fn instr_data_abort_inner(
    stack: &mut InterruptStack,
    from_user: bool,
    instr_not_data: bool,
    _from: &str,
) -> bool {
    unsafe {
        let iss = iss(stack.iret.esr_el1);
        let fsc = iss & 0x3F;
        //dbg!(fsc);

        let was_translation_fault = fsc >= 0b000100 && fsc <= 0b000111;
        //let was_permission_fault = fsc >= 0b001101 && fsc <= 0b001111;
        let write_not_read_if_data = iss & (1 << 6) != 0;

        let mut flags = GenericPfFlags::empty();
        flags.set(GenericPfFlags::PRESENT, !was_translation_fault);

        // TODO: RMW instructions may "involve" writing to (possibly invalid) memory, but AArch64
        // doesn't appear to require that flag to be set if the read alone would trigger a fault.
        flags.set(
            GenericPfFlags::INVOLVED_WRITE,
            write_not_read_if_data && !instr_not_data,
        );
        flags.set(GenericPfFlags::INSTR_NOT_DATA, instr_not_data);
        flags.set(GenericPfFlags::USER_NOT_SUPERVISOR, from_user);

        let faulting_addr = VirtualAddress::new(far_el1());
        //dbg!(faulting_addr, flags, from);

        crate::memory::page_fault_handler(stack, flags, faulting_addr).is_ok()
    }
}

unsafe fn cntfrq_el0() -> usize {
    unsafe {
        let ret: usize;
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) ret);
        ret
    }
}

unsafe fn cntpct_el0() -> usize {
    unsafe {
        let ret: usize;
        core::arch::asm!("mrs {}, cntpct_el0", out(reg) ret);
        ret
    }
}

unsafe fn cntvct_el0() -> usize {
    unsafe {
        let ret: usize;
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) ret);
        ret
    }
}

unsafe fn instr_trapped_msr_mrs_inner(
    stack: &mut InterruptStack,
    _from_user: bool,
    _instr_not_data: bool,
    _from: &str,
) -> bool {
    unsafe {
        let iss = iss(stack.iret.esr_el1);
        // let res0 = (iss & 0x1C0_0000) >> 22;
        let op0 = (iss & 0x030_0000) >> 20;
        let op2 = (iss & 0x00e_0000) >> 17;
        let op1 = (iss & 0x001_c000) >> 14;
        let crn = (iss & 0x000_3c00) >> 10;
        let rt = (iss & 0x000_03e0) >> 5;
        let crm = (iss & 0x000_001e) >> 1;
        let dir = iss & 0x000_0001;

        /*
        print!("iss=0x{:x}, res0=0b{:03b}, op0=0b{:02b}\n
                op2=0b{:03b}, op1=0b{:03b}, crn=0b{:04b}\n
                rt=0b{:05b}, crm=0b{:04b}, dir=0b{:b}\n",
                iss, res0, op0, op2, op1, crn, rt, crm, dir);
        */

        match (op0, op1, crn, crm, op2, dir) {
            //MRS <Xt>, CNTFRQ_EL0
            (0b11, 0b011, 0b1110, 0b0000, 0b000, 0b1) => {
                let reg_val = cntfrq_el0();
                stack.store_reg(rt as usize, reg_val);
                //skip faulting instruction, A64 instructions are always 32-bits
                stack.iret.elr_el1 += 4;
                return true;
            }
            //MRS <Xt>, CNTPCT_EL0
            (0b11, 0b011, 0b1110, 0b0000, 0b001, 0b1) => {
                let reg_val = cntpct_el0();
                stack.store_reg(rt as usize, reg_val);
                //skip faulting instruction, A64 instructions are always 32-bits
                stack.iret.elr_el1 += 4;
                return true;
            }
            //MRS <Xt>, CNTVCT_EL0
            (0b11, 0b011, 0b1110, 0b0000, 0b010, 0b1) => {
                let reg_val = cntvct_el0();
                stack.store_reg(rt as usize, reg_val);
                //skip faulting instruction, A64 instructions are always 32-bits
                stack.iret.elr_el1 += 4;
                return true;
            }
            _ => {}
        }

        false
    }
}

exception_stack!(synchronous_exception_at_el1_with_spx, |stack| {
    unsafe {
        if !pf_inner(
            stack,
            exception_code(stack.iret.esr_el1),
            "sync_exc_el1_spx",
        ) {
            println!("Synchronous exception at EL1 with SPx");
            if exception_code(stack.iret.esr_el1) == 0b100101 {
                let far_el1 = far_el1();
                println!("FAR_EL1 = 0x{:08x}", far_el1);
            } else if exception_code(stack.iret.esr_el1) == 0b100100 {
                let far_el1 = far_el1();
                println!("USER FAR_EL1 = 0x{:08x}", far_el1);
            }
            stack.trace();
            crate::arch::stop::fatal_reboot();
        }
    }
});
/// Return from a userspace signal (or exception) handler: `svc` with this
/// number in x8 and, in x0, the address of the frame the trampoline saved
/// (relibc's `ArchIntRegs`: x30 down to x1, then sp, nzcv, pc and x0).
///
/// AArch64 has no memory-indirect branch, so a trampoline returning by
/// itself has to give up one register to hold the target address. Compilers
/// use every general purpose register here (x18 too; it is only reserved on
/// some platforms), so the kernel restores the interrupted state instead.
/// The FP/SIMD registers are restored by the trampoline before the call.
pub const SYS_SIGRETURN: usize = 139;

/// The frame `SYS_SIGRETURN` reads, laid out like relibc's `ArchIntRegs`.
#[repr(C)]
struct SigreturnFrame {
    /// x30, x29, ..., x1
    x30_to_x1: [usize; 30],
    sp: usize,
    nzcv: usize,
    pc: usize,
    x0: usize,
}

unsafe fn sigreturn(stack: &mut InterruptStack) -> ::syscall::Result<()> {
    let frame = unsafe {
        crate::syscall::usercopy::UserSlice::ro(
            stack.scratch.x0,
            core::mem::size_of::<SigreturnFrame>(),
        )?
        .read_exact::<SigreturnFrame>()?
    };
    let x = |n: usize| frame.x30_to_x1[30 - n];

    let s = &mut stack.scratch;
    s.x0 = frame.x0;
    s.x1 = x(1);
    s.x2 = x(2);
    s.x3 = x(3);
    s.x4 = x(4);
    s.x5 = x(5);
    s.x6 = x(6);
    s.x7 = x(7);
    s.x8 = x(8);
    s.x9 = x(9);
    s.x10 = x(10);
    s.x11 = x(11);
    s.x12 = x(12);
    s.x13 = x(13);
    s.x14 = x(14);
    s.x15 = x(15);
    s.x16 = x(16);
    s.x17 = x(17);
    s.x18 = x(18);
    let p = &mut stack.preserved;
    p.x19 = x(19);
    p.x20 = x(20);
    p.x21 = x(21);
    p.x22 = x(22);
    p.x23 = x(23);
    p.x24 = x(24);
    p.x25 = x(25);
    p.x26 = x(26);
    p.x27 = x(27);
    p.x28 = x(28);
    p.x29 = x(29);
    p.x30 = x(30);

    // Only the condition flags are the user's to set; a pc or sp outside
    // user memory faults in user mode like any bad jump would.
    const NZCV: usize = 0xF000_0000;
    stack.iret.spsr_el1 = (stack.iret.spsr_el1 & !NZCV) | (frame.nzcv & NZCV);
    stack.iret.elr_el1 = frame.pc;
    stack.iret.sp_el0 = frame.sp;
    Ok(())
}

/// The tracer resumed the current thread: step one instruction if it asked.
fn resume_traced(
    stack: &mut InterruptStack,
    flags: ::syscall::flag::PtraceFlags,
    token: &mut CleanLockToken,
) {
    if flags.contains(::syscall::flag::PTRACE_STOP_SINGLESTEP) {
        let context = crate::context::current();
        let mut context = context.write(token.token());
        crate::arch::hwdebug::arm_step(&mut context.arch.hw_debug, stack);
    }
}

unsafe fn pf_inner(stack: &mut InterruptStack, ty: u8, from: &str) -> bool {
    unsafe {
        match ty {
            // "Data Abort taken from a lower Exception level"
            0b100100 => instr_data_abort_inner(stack, true, false, from),
            // "Data Abort taken without a change in Exception level"
            0b100101 => instr_data_abort_inner(stack, false, false, from),
            // "Instruction Abort taken from a lower Exception level"
            0b100000 => instr_data_abort_inner(stack, true, true, from),
            // "Instruction Abort taken without a change in Exception level"
            0b100001 => instr_data_abort_inner(stack, false, true, from),
            // "Trapped MSR, MRS or System instruction execution in AArch64 state"
            0b011000 => instr_trapped_msr_mrs_inner(stack, true, true, from),

            _ => return false,
        }
    }
}

exception_stack!(synchronous_exception_at_el0, |stack| {
    unsafe {
        let code = exception_code(stack.iret.esr_el1);
        match code {
            0b010101 if stack.scratch.x8 == SYS_SIGRETURN => {
                let mut token = CleanLockToken::new();
                match sigreturn(stack) {
                    // All registers are the interrupted code's again; deliver
                    // any signal that became pending meanwhile.
                    Ok(()) => crate::context::signal::signal_handler(&mut token),
                    Err(err) => stack.scratch.x0 = ::syscall::Error::mux(Err(err)),
                }
            }
            0b010101 => {
                let scratch = &stack.scratch;
                let mut token = CleanLockToken::new();
                let (nr, args) = (
                    scratch.x8,
                    [scratch.x0, scratch.x1, scratch.x2, scratch.x3, scratch.x4, scratch.x5],
                );
                // Syscall stops for a tracer (proc scheme `trace` handle).
                let mut resumed = crate::ptrace::syscall_stop(
                    ::syscall::data::PtraceEvent {
                        cause: ::syscall::flag::PTRACE_STOP_PRE_SYSCALL,
                        a: nr,
                        b: args[0],
                        c: args[1],
                        d: args[2],
                        e: args[3],
                        f: args[4],
                    },
                    &mut token,
                );
                let ret = syscall::syscall(
                    nr, args[0], args[1], args[2], args[3], args[4], args[5], &mut token,
                );
                stack.scratch.x0 = ret;
                if let Some(flags) = crate::ptrace::syscall_stop(
                    ::syscall::data::PtraceEvent {
                        cause: ::syscall::flag::PTRACE_STOP_POST_SYSCALL,
                        a: nr,
                        b: ret,
                        ..Default::default()
                    },
                    &mut token,
                ) {
                    resumed = Some(flags);
                }
                if let Some(flags) = resumed {
                    resume_traced(stack, flags, &mut token);
                }
                // Signal delivery saves x0 for the userspace trampoline.
                // It must see the completed syscall result, including when
                // SYS_YIELD is used to notice pending/spurious signals.
                crate::context::signal::signal_handler(&mut token);
            }

            // Hardware breakpoint, software step and watchpoint (from EL0).
            // (A BRK instruction is a fault like others: excp_handler.)
            0b110000 | 0b110010 | 0b110100 => {
                let mut token = CleanLockToken::new();
                if code == 0b110010 {
                    let context = crate::context::current();
                    let mut context = context.write(token.token());
                    crate::arch::hwdebug::disarm_step(&mut context.arch.hw_debug, stack);
                }
                let cause = if code == 0b110010 {
                    ::syscall::flag::PTRACE_STOP_SINGLESTEP
                } else {
                    ::syscall::flag::PTRACE_STOP_BREAKPOINT
                };
                let event = ::syscall::data::PtraceEvent {
                    cause,
                    a: usize::from(code),
                    b: stack.iret.esr_el1,
                    c: far_el1(),
                    d: stack.iret.elr_el1,
                    ..Default::default()
                };
                match crate::ptrace::stop(event, &mut token) {
                    Some(flags) => resume_traced(stack, flags, &mut token),
                    // A debug event nobody traces any more (the tracer
                    // left): disable the thread's debug registers.
                    None => {
                        let context = crate::context::current();
                        let mut context = context.write(token.token());
                        context.arch.hw_debug = None;
                        crate::arch::hwdebug::load(None);
                    }
                }
                crate::context::signal::signal_handler(&mut token);
            }

            ty => {
                if !pf_inner(stack, ty as u8, "sync_exc_el0") {
                    error!(
                        "FATAL: Not an SVC induced synchronous exception (ty={:b})",
                        ty
                    );
                    let far_el1 = far_el1();
                    println!("FAR_EL1: {:#0x}", far_el1);
                    if ty == 0 {
                        report_undefined_instruction(stack.iret.elr_el1);
                    }
                    //crate::debugger::debugger(None);
                    stack.trace();
                    excp_handler(Exception {
                        address: far_el1,
                        code: usize::from(code),
                    });
                }
            }
        }
    }
});

// An SError (asynchronous external abort) taken while user code ran. On the
// RK3399 a PCIe request the device does not answer (a driver touching a
// wedged device) ends this way. It is asynchronous, so the process that was
// running is only the likely culprit, but ending it beats rebooting the
// system: the abort itself does not leave the kernel in a bad state.
exception_stack!(serror_at_el0, |stack| {
    let esr = stack.iret.esr_el1;
    println!(
        "SError while running user code (ESR {:#x}): ending the process",
        esr
    );
    stack.trace();
    excp_handler(Exception {
        address: 0,
        code: usize::from(exception_code(esr)),
    });
});

exception_stack!(unhandled_exception, |stack| {
    println!("Unhandled exception");
    stack.trace();
    crate::arch::stop::fatal_reboot();
});

impl ArchIntCtx for InterruptStack {
    fn ip(&self) -> usize {
        self.iret.elr_el1
    }
    fn recover_and_efault(&mut self) {
        // Set the return value to nonzero to indicate usercopy failure (EFAULT), and emulate the
        // return instruction by setting the return pointer to the saved LR value.

        self.iret.elr_el1 = self.preserved.x30;
        self.scratch.x0 = 1;
    }
}

/// For an undefined instruction at EL0, show what the data side sees at the
/// faulting PC: a valid instruction there means instruction fetch saw stale
/// data (I-cache or TLB), anything else means the frame itself changed.
fn report_undefined_instruction(elr: usize) {
    let par: u64;
    unsafe {
        core::arch::asm!(
            "at s1e0r, {va}",
            "isb",
            "mrs {par}, par_el1",
            va = in(reg) elr,
            par = out(reg) par,
        );
    }
    let ttbr0: usize;
    unsafe { core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0) };
    let percpu = crate::percpu::PercpuBlock::current();
    let addrsp_table = percpu
        .current_addrsp
        .try_borrow()
        .ok()
        .map(|a| a.as_ref().map(|a| a.table_phys));
    println!(
        "CPU {:?}: TTBR0_EL1 {:#x}, current address space table {:x?}",
        percpu.cpu_id, ttbr0, addrsp_table
    );
    // Walk the table TTBR0 points at (4 KiB granule, 4 levels).
    let mut table = ttbr0 & 0x0000_ffff_ffff_f000;
    for level in 0..4 {
        let index = (elr >> (39 - 9 * level)) & 0x1ff;
        let entry = unsafe {
            core::ptr::read_volatile(
                (<crate::memory::RmmA as rmm::Arch>::phys_to_virt(rmm::PhysicalAddress::new(table))
                    .data() as *const u64)
                    .add(index),
            )
        };
        println!("  L{} [{}] = {:#018x}", level, index, entry);
        if entry & 0b11 != 0b11 || level == 3 {
            break;
        }
        table = entry as usize & 0x0000_ffff_ffff_f000;
    }
    if par & 1 != 0 {
        println!("ELR {:#x}: no EL0 read translation (PAR {:#x})", elr, par);
        return;
    }
    let phys = (par as usize & 0x0000_ffff_ffff_f000) | (elr & 0xfff);
    let virt = unsafe {
        <crate::memory::RmmA as rmm::Arch>::phys_to_virt(rmm::PhysicalAddress::new(phys))
    };
    let word = unsafe { core::ptr::read_volatile(virt.data() as *const u32) };
    let mut page_nonzero = 0;
    for i in 0..1024 {
        let w = unsafe { core::ptr::read_volatile(((virt.data() & !0xfff) as *const u32).add(i)) };
        if w != 0 {
            page_nonzero += 1;
        }
    }
    let frame = rmm::PhysicalAddress::new(phys & !0xfff);
    let info =
        crate::memory::get_page_info(crate::memory::Frame::containing(frame)).map(|i| i.refcount());
    println!(
        "ELR {:#x} -> phys {:#x}: data side reads {:#010x}; {} of 1024 words nonzero; frame refcount {:?}",
        elr, phys, word, page_nonzero, info
    );
}
