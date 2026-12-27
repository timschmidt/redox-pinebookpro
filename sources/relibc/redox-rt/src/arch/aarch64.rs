use core::{cell::SyncUnsafeCell, mem::offset_of, ptr::NonNull, sync::atomic::AtomicU32};

use syscall::{data::*, error::*};

use crate::{
    Tcb,
    proc::{FdGuard, FdGuardUpper, ForkArgs, fork_inner},
    signal::{PosixStackt, RtSigarea, SigStack, get_sigaltstack, inner_c, inner_excp_c},
};
use redox_protocols::protocol::{ProcCall, RtSigInfo};

use super::ForkScratchpad;

// Setup a stack starting from the very end of the address space, and then growing downwards.
pub const STACK_TOP: usize = 1 << 47;
/// The main thread's stack: 8 MiB, as Linux's default limit. Its pages are
/// only allocated when touched. With 1 MiB, deep recursion that other
/// systems handle overflowed it (CPython's C recursion limit assumes the
/// usual size: test_json test_endless_recursion crashed).
pub const STACK_SIZE: usize = 8 * 1024 * 1024;

/// Return from a signal or exception handler (this port's kernel): x0 is the
/// address of the `ArchIntRegs` frame, from which the kernel restores x0-x30,
/// sp, pc and the condition flags.
const SYS_SIGRETURN: usize = 139;

#[derive(Debug, Default)]
#[repr(C)]
pub struct SigArea {
    pub altstack_top: usize,
    pub altstack_bottom: usize,
    pub tmp_x1_x2: [usize; 2],
    pub tmp_x3_x4: [usize; 2],
    pub tmp_x5_x6: [usize; 2],
    pub tmp_x7_x8: [usize; 2],
    pub tmp_sp: usize,
    pub onstack: u64,
    pub disable_signals_depth: u64,
    pub pctl: usize, // TODO: remove
    pub last_sig_was_restart: bool,
    pub last_sigstack: Option<NonNull<SigStack>>,
    pub tmp_rt_inf: RtSigInfo,
    pub tmp_id_inf: u64,
}
#[repr(C)]
#[derive(Debug, Default)]
pub struct ArchIntRegs {
    pub x30: usize,
    pub x29: usize,
    pub x28: usize,
    pub x27: usize,
    pub x26: usize,
    pub x25: usize,
    pub x24: usize,
    pub x23: usize,
    pub x22: usize,
    pub x21: usize,
    pub x20: usize,
    pub x19: usize,
    pub x18: usize,
    pub x17: usize,
    pub x16: usize,
    pub x15: usize,
    pub x14: usize,
    pub x13: usize,
    pub x12: usize,
    pub x11: usize,
    pub x10: usize,
    pub x9: usize,
    pub x8: usize,
    pub x7: usize,
    pub x6: usize,
    pub x5: usize,
    pub x4: usize,
    pub x3: usize,
    pub x2: usize,
    pub x1: usize,

    pub sp: usize,
    pub nzcv: usize, // user-accessible PSTATE bits

    pub pc: usize,
    pub x0: usize,
}

/// Deactive TLS, used before exec() on Redox to not trick target executable into thinking TLS
/// is already initialized as if it was a thread.
pub unsafe fn deactivate_tcb(open_via_dup: &FdGuardUpper) -> Result<()> {
    let mut env = syscall::EnvRegisters::default();

    let file = open_via_dup.dup_into_upper(b"regs/env")?;

    env.tpidr_el0 = 0;

    file.write(&env)?;
    crate::TLS_ACTIVATED.store(false, core::sync::atomic::Ordering::Relaxed);
    Ok(())
}

unsafe extern "C" fn fork_impl(args: &ForkArgs, initial_rsp: *mut usize) -> usize {
    Error::mux(fork_inner(initial_rsp, args))
}

unsafe extern "C" fn child_hook(scratchpad: &ForkScratchpad) {
    //let _ = syscall::write(1, alloc::format!("CUR{cur_filetable_fd}PROC{new_proc_fd}THR{new_thr_fd}\n").as_bytes());
    // First: the fd table and heap locks are held in this copy.
    crate::sys::release_fork_copy_locks_in_child();
    let _ = crate::sys::close(scratchpad.cur_filetable_fd);
    unsafe {
        crate::child_hook_common(crate::ChildHookCommonArgs {
            new_thr_fd: FdGuard::new(scratchpad.new_thr_fd),
            new_proc_fd: if scratchpad.new_proc_fd == usize::MAX {
                None
            } else {
                Some(FdGuard::new(scratchpad.new_proc_fd))
            },
            new_filetable_fd: FdGuard::new(scratchpad.new_filetable_fd)
                .to_upper()
                .unwrap(),
        })
    };
}

asmfunction!(__relibc_internal_fork_wrapper (usize) -> usize: ["
    stp     x29, x30, [sp, #-16]!
    stp     x27, x28, [sp, #-16]!
    stp     x25, x26, [sp, #-16]!
    stp     x23, x24, [sp, #-16]!
    stp     x21, x22, [sp, #-16]!
    stp     x19, x20, [sp, #-16]!

    // The callee-saved FP registers and the FP control register: the
    // child returns from fork() through __relibc_internal_fork_ret, in a
    // new thread whose FP registers start out zero, so they are restored
    // from this frame there (its caller lost any double kept in d8-d15,
    // and the rounding mode).
    stp     d8, d9, [sp, #-16]!
    stp     d10, d11, [sp, #-16]!
    stp     d12, d13, [sp, #-16]!
    stp     d14, d15, [sp, #-16]!
    mrs     x9, fpcr
    stp     x9, xzr, [sp, #-16]!

    // x0: &ForkArgs
    mov x1, sp
    bl {fork_impl}

    add     sp, sp, #16 // fpcr: unchanged in the parent
    ldp     d14, d15, [sp], #16
    ldp     d12, d13, [sp], #16
    ldp     d10, d11, [sp], #16
    ldp     d8, d9, [sp], #16
    ldp     x19, x20, [sp], #16
    ldp     x21, x22, [sp], #16
    ldp     x23, x24, [sp], #16
    ldp     x25, x26, [sp], #16
    ldp     x27, x28, [sp], #16
    ldp     x29, x30, [sp], #16
    ret
"] <= [fork_impl = sym fork_impl]);

asmfunction!(__relibc_internal_fork_ret: ["
    # scratchpad is in x1, move to x0 for child_hook
    mov x0, x1

    bl {child_hook}

    // The frame __relibc_internal_fork_wrapper left (see there).
    ldp     x9, x10, [sp], #16
    msr     fpcr, x9
    ldp     d14, d15, [sp], #16
    ldp     d12, d13, [sp], #16
    ldp     d10, d11, [sp], #16
    ldp     d8, d9, [sp], #16

    mov x0, xzr

    ldp     x19, x20, [sp], #16
    ldp     x21, x22, [sp], #16
    ldp     x23, x24, [sp], #16
    ldp     x25, x26, [sp], #16
    ldp     x27, x28, [sp], #16
    ldp     x29, x30, [sp], #16

    ret
"] <= [child_hook = sym child_hook]);

// https://devblogs.microsoft.com/oldnewthing/20220811-00/?p=106963
asmfunction!(__relibc_internal_sigentry: ["
    // Clear any active reservation.
    clrex

    // The old pc and x0 are saved in the sigcontrol struct.
    mrs x0, tpidr_el0 // ABI ptr
    ldr x0, [x0] // TCB ptr

    // Save x1-x6 and sp
    stp x1, x2, [x0, #{tcb_sa_off} + {sa_tmp_x1_x2}]
    stp x3, x4, [x0, #{tcb_sa_off} + {sa_tmp_x3_x4}]
    stp x5, x6, [x0, #{tcb_sa_off} + {sa_tmp_x5_x6}]
    stp x7, x8, [x0, #{tcb_sa_off} + {sa_tmp_x7_x8}]
    mov x1, sp
    str x1, [x0, #{tcb_sa_off} + {sa_tmp_sp}]

    ldr x6, [x0, #{tcb_sa_off} + {sa_pctl}]
1:
    // Load x1 with the thread's bits
    add x5, x0, #{tcb_sc_off} + {sc_word}
    ldaxr x1, [x5]

    // First check if there are standard thread signals,
    and x4, x1, x1, lsr #32 // x4 := x1 & (x1 >> 32)
    cbnz x4, 3f // jump if x4 != 0
    clrex

    // and if not, load process pending bitset.
    add x5, x6, #{pctl_pending}
    ldaxr x2, [x5]

    // Check if there are standard proc signals:
    lsr x3, x1, #32 // mask
    and w3, w2, w3 // pending unblocked proc
    cbz w3, 4f // skip 'fetch_andn' step if zero

    // If there was one, find which one, and try clearing the bit (last value in x3, addr in x6)
    // this picks the MSB rather than the LSB, unlike x86. POSIX does not require any specific
    // ordering though.
    clz w3, w3
    mov w4, #31
    sub w3, w4, w3
    // x3 now contains the sig_idx

    mov x4, #1
    lsl x4, x4, x3 // bit to remove

    sub x4, x2, x4 // bit was certainly set, so sub is allowed
    // x4 is now the new mask to be set
    add x5, x6, #{pctl_pending}

    add x2, x5, #{pctl_sender_infos}
    add x2, x2, w3, uxtb 3
    ldar x2, [x2]

    // Try clearing the bit, retrying on failure.
    stxr w1, x4, [x5] // try setting pending set to x4, set w1 := 0 on success
    cbnz w1, 1b // retry everything if this fails
    str x2, [x0, #{tcb_sa_off} + {sa_tmp_id_inf}]
    mov x1, x3
    b 2f
4:
    // Check for realtime signals, thread/proc.
    clrex

    // Load the pending set again. TODO: optimize this?
    // Process pending - realtime
    add x1, x6, #{pctl_pending}
    ldaxr x2, [x1]
    lsr x2, x2, #32

    // Thread pending - realtime and allowset
    add x5, x0, #{tcb_sc_off} + {sc_word} + 8
    ldar x1, [x5]

    orr x2, x1, x2 // combine proc and thread pending
    and x2, x2, x2, lsr #32 // AND pending with allowset
    cbz x2, 7f // spurious signal if realtime is clear

    rbit x2, x2
    clz x2, x2
    // x2 now contains sig_idx - 32

    // If realtime signal was directed at thread, handle it as an idempotent signal.
    lsr x3, x1, x2 // x3 := x1 >> x2; x1 is thread pending
    tbnz x3, #0, 5f // jump if bit is nonzero

    // SYS_CALL(fd, payload_base, payload_len, metadata_len, metadata_base | (flags << 8))
    // x8       x0  x1            x2           x3            x4

    mov x5, x0 // save TCB pointer
    mov x6, x2
    ldr x8, ={SYS_CALL}
    adrp x0, {proc_fd}
    ldr x0, [x0, #:lo12:{proc_fd}]
    add x1, x5, #{tcb_sa_off} + {sa_tmp_rt_inf}
    str x6, [x1]
    mov x2, #{RTINF_SIZE}
    adrp x4, {proc_call}
    add x4, x4, :lo12:{proc_call}
    // 1 metadata word, CallFlags::WRITE | READ: procmgr writes the
    // dequeued info into the payload, which needs READ to come back.
    mov x3, #0x601
    svc 0
    mov x3, x0
    mov x0, x5 // restore TCB pointer
    mov x2, x6 // restore signal number - 32
    add x1, x2, #32 // signal number
    cbnz x3, 1b
    b 2f
5:
    // A realtime signal was sent to this thread (x2 = its index - 32):
    // clear its pending bit in the second word.
    clrex
    add x3, x0, #{tcb_sc_off} + {sc_word} + 8
    ldaxr x4, [x3]
    mov x7, #1
    lsl x7, x7, x2
    bic x4, x4, x7
    stxr w7, x4, [x3]
    cbnz w7, 1b

    // No sender info is kept for realtime signals sent to a thread.
    str xzr, [x0, #{tcb_sa_off} + {sa_tmp_id_inf}]
    add x1, x2, #32 + 64 // sig_idx, targeted at the thread
    b 2f
3:
    // A standard signal was sent to this thread. x1 is the word (pending
    // in the low half, allowed in the high half), x4 the pending allowed
    // ones: take the lowest, clear its pending bit and keep the rest of the
    // word. (This chose among blocked signals too and stored the signal
    // index as the new word, so a pthread_kill made up pending signals and
    // blocked all others.)
    rbit w3, w4
    clz w3, w3 // x3 := sig_idx
    mov x2, #1
    lsl x2, x2, x3
    bic x4, x1, x2
    stxr w2, x4, [x5]
    cbnz w2, 1b

    // Load si_pid and si_uid
    add x2, x0, #{tcb_sc_off} + {sc_sender_infos}
    ldr x2, [x2, x3, lsl #3]
    str x2, [x0, #{tcb_sa_off} + {sa_tmp_id_inf}]

    add x1, x3, #64 // targeted at the thread
2:
    ldr x3, [x0, #{tcb_sa_off} + {sa_pctl}]
    add x3, x3, {pctl_actions}
    and x7, x1, #63 // without the targeted-at-thread flag
    add x2, x3, x7, lsl #4 // actions_base + sig_idx * sizeof Action
    // TODO: NOT ATOMIC (tearing allowed between regs)!
    ldxp x2, x3, [x2]
    clrex

    // Switch to the alternate signal stack if the handler asked for it
    // (SA_ONSTACK, in the action's first word) and we are not on it already.
    // With no alternate stack, top is usize::MAX and bottom 0: sp stays.
    mov x4, sp
    tbz x2, #{SA_ONSTACK_BIT}, 4f
    ldr x5, [x0, #{tcb_sa_off} + {sa_altstack_top}]
    ldr x6, [x0, #{tcb_sa_off} + {sa_altstack_bottom}]
    // The interrupted code's flags are saved below: keep them across the
    // comparisons. (They were clobbered, so a signal with SA_ONSTACK, as
    // all of CPython's have, could take a branch the wrong way: a memcpy
    // of 9 bytes ran its 32-byte loop off the end of the heap.)
    mrs x7, nzcv
    cmp x4, x5
    csel x4, x5, x4, hi // above the alternate stack: go to its top
    cmp x4, x6
    csel x4, x5, x4, ls // below it: go to its top
    msr nzcv, x7
4:
9:
    // Calculate new sp wrt redzone and alignment
    sub x4, x4, {REDZONE_SIZE}
    and x4, x4, -{STACK_ALIGN}
    mov sp, x4

    // Save the FP/SIMD registers, FPCR and FPSR: the handler (and the Rust
    // code that calls it) may use any of them. They sit above the frame
    // that SigStack describes, so its layout (ucontext_t) is unchanged.
    sub sp, sp, #{FP_AREA}
    stp q0, q1, [sp, #0]
    stp q2, q3, [sp, #32]
    stp q4, q5, [sp, #64]
    stp q6, q7, [sp, #96]
    stp q8, q9, [sp, #128]
    stp q10, q11, [sp, #160]
    stp q12, q13, [sp, #192]
    stp q14, q15, [sp, #224]
    stp q16, q17, [sp, #256]
    stp q18, q19, [sp, #288]
    stp q20, q21, [sp, #320]
    stp q22, q23, [sp, #352]
    stp q24, q25, [sp, #384]
    stp q26, q27, [sp, #416]
    stp q28, q29, [sp, #448]
    stp q30, q31, [sp, #480]
    mrs x2, fpcr
    mrs x3, fpsr
    str x2, [sp, #512]
    str x3, [sp, #520]

    ldr x2, [x0, #{tcb_sc_off} + {sc_saved_pc}]
    ldr x3, [x0, #{tcb_sc_off} + {sc_saved_x0}]
    stp x2, x3, [sp, #-16]!

    ldr x2, [x0, #{tcb_sa_off} + {sa_tmp_sp}]
    mrs x3, nzcv
    stp x2, x3, [sp, #-16]!

    ldp x2, x3, [x0, #{tcb_sa_off} + {sa_tmp_x1_x2}]
    // ArchIntRegs and the restore sequence store x2 before x1.
    stp x3, x2, [sp, #-16]!
    ldp x3, x4, [x0, #{tcb_sa_off} + {sa_tmp_x3_x4}]
    stp x4, x3, [sp, #-16]!
    ldp x5, x6, [x0, #{tcb_sa_off} + {sa_tmp_x5_x6}]
    stp x6, x5, [sp, #-16]!
    ldp x7, x8, [x0, #{tcb_sa_off} + {sa_tmp_x7_x8}]
    stp x8, x7, [sp, #-16]!

    stp x10, x9, [sp, #-16]!
    stp x12, x11, [sp, #-16]!
    stp x14, x13, [sp, #-16]!
    stp x16, x15, [sp, #-16]!
    stp x18, x17, [sp, #-16]!
    stp x20, x19, [sp, #-16]!
    stp x22, x21, [sp, #-16]!
    stp x24, x23, [sp, #-16]!
    stp x26, x25, [sp, #-16]!
    stp x28, x27, [sp, #-16]!
    stp x30, x29, [sp, #-16]!

    // A spurious entry (w1 = -1) has no signal to handle.
    cmn w1, #1
    b.eq 10f

    str w1, [sp, #-4]
    sub sp, sp, #64

    mov x0, sp
    bl {inner}

    add sp, sp, #64
    b 11f
10:
    // Signal delivery has been inhibited since the kernel entered here;
    // allow it again, now that the saved pc and x0 are in the frame.
    // Not when the trampoline was entered by hand inside a
    // tmp_disable_signals() section (manually_enter_trampoline after
    // EINTR, or after unblocking signals): inner() leaves delivery
    // inhibited then too, and the guard allows it when dropped. Allowing
    // it here let a signal in to the rest of that section, which may hold
    // locks a handler's delivery takes (the sigaction table lock that
    // fork() holds while copying the address space).
    ldr x1, [x0, #{tcb_sa_off} + {sa_disable_depth}]
    cbnz x1, 11f
    ldr x1, [x0, #{tcb_sc_off} + {sc_flags}]
    and x1, x1, ~1
    str x1, [x0, #{tcb_sc_off} + {sc_flags}]
11:
    // sp is at the frame (ArchIntRegs: x30 down to x1, sp, nzcv, pc, x0),
    // with the FP/SIMD area after it. Restore that area here; the kernel
    // restores all general purpose registers, sp, pc and the flags
    // (SYS_SIGRETURN), as returning by ourselves would need one of them to
    // hold the address: there is no memory-indirect branch.
    add x0, sp, #{FRAME_SIZE}
    ldp q0, q1, [x0, #0]
    ldp q2, q3, [x0, #32]
    ldp q4, q5, [x0, #64]
    ldp q6, q7, [x0, #96]
    ldp q8, q9, [x0, #128]
    ldp q10, q11, [x0, #160]
    ldp q12, q13, [x0, #192]
    ldp q14, q15, [x0, #224]
    ldp q16, q17, [x0, #256]
    ldp q18, q19, [x0, #288]
    ldp q20, q21, [x0, #320]
    ldp q22, q23, [x0, #352]
    ldp q24, q25, [x0, #384]
    ldp q26, q27, [x0, #416]
    ldp q28, q29, [x0, #448]
    ldp q30, q31, [x0, #480]
    ldr x1, [x0, #512]
    msr fpcr, x1
    ldr x1, [x0, #520]
    msr fpsr, x1
    mov x0, sp
    mov x8, #{SYS_SIGRETURN}
    svc 0

    // Only reached with a kernel that has no SYS_SIGRETURN: return by
    // ourselves, which loses x18 (used as the branch register).
    ldp x30, x29, [sp], #16
    ldp x28, x27, [sp], #16
    ldp x26, x25, [sp], #16
    ldp x24, x23, [sp], #16
    ldp x22, x21, [sp], #16
    ldp x20, x19, [sp], #16
    ldp x18, x17, [sp], #16
    ldp x16, x15, [sp], #16
    ldp x14, x13, [sp], #16
    ldp x12, x11, [sp], #16
    ldp x10, x9, [sp], #16
    ldp x8, x7, [sp], #16
    ldp x6, x5, [sp], #16
    ldp x4, x3, [sp], #16
    ldp x2, x1, [sp], #16
    ldr x0, [sp, #8]
    msr nzcv, x0
    mov x18, sp
    ldr x0, [x18]
    mov sp, x0
    ldp x18, x0, [x18, #16]
    br x18
7:
    // Spurious signal, i.e. all bitsets were 0 at the time they were checked.
    // Return through a frame like for a handled signal (see 10 above).
    // The frame (about 1 KiB with the red zone) goes on the alternate
    // stack if the thread has one, as for SA_ONSTACK: no handler is known
    // here to ask for it, and the interrupted stack may not have room.
    // It got the frame below its sp before, but a program that gives every
    // handler SA_ONSTACK may run on small stacks that end just below sp:
    // Go's goroutine stacks (2 KiB at first, only checked against a guard
    // of 928 bytes; nosplit code runs nearer still), so a signal another
    // thread took first wrote over the stack, or the heap, below it.
    clrex
    mov w1, #-1
    mov x4, sp
    ldr x5, [x0, #{tcb_sa_off} + {sa_altstack_top}]
    ldr x6, [x0, #{tcb_sa_off} + {sa_altstack_bottom}]
    mrs x7, nzcv // keep the interrupted code's flags (see above)
    cmp x4, x5
    csel x4, x5, x4, hi
    cmp x4, x6
    csel x4, x5, x4, ls
    msr nzcv, x7
    b 9b
"] <= [
    pctl_pending = const (offset_of!(SigProcControl, pending)),
    pctl_actions = const (offset_of!(SigProcControl, actions)),
    pctl_sender_infos = const (offset_of!(SigProcControl, sender_infos)),
    tcb_sc_off = const (offset_of!(crate::Tcb, os_specific) + offset_of!(RtSigarea, control)),
    tcb_sa_off = const (offset_of!(crate::Tcb, os_specific) + offset_of!(RtSigarea, arch)),
    sa_tmp_x1_x2 = const offset_of!(SigArea, tmp_x1_x2),
    sa_tmp_x3_x4 = const offset_of!(SigArea, tmp_x3_x4),
    sa_tmp_x5_x6 = const offset_of!(SigArea, tmp_x5_x6),
    sa_tmp_x7_x8 = const offset_of!(SigArea, tmp_x7_x8),
    sa_tmp_sp = const offset_of!(SigArea, tmp_sp),
    sa_tmp_rt_inf = const offset_of!(SigArea, tmp_rt_inf),
    sa_tmp_id_inf = const offset_of!(SigArea, tmp_id_inf),
    sa_pctl = const offset_of!(SigArea, pctl),
    sa_disable_depth = const offset_of!(SigArea, disable_signals_depth),
    sc_saved_pc = const offset_of!(Sigcontrol, saved_ip),
    sc_saved_x0 = const offset_of!(Sigcontrol, saved_archdep_reg),
    sc_sender_infos = const offset_of!(Sigcontrol, sender_infos),
    sc_word = const offset_of!(Sigcontrol, word),
    sc_flags = const offset_of!(Sigcontrol, control_flags),
    proc_fd = sym PROC_FD,
    inner = sym inner_c,
    proc_call = sym PROC_CALL,
    sa_altstack_top = const offset_of!(SigArea, altstack_top),
    sa_altstack_bottom = const offset_of!(SigArea, altstack_bottom),

    SA_ONSTACK_BIT = const 58, // (1 << 58) >> 32 = 0x0400_0000

    SYS_CALL = const syscall::SYS_CALL,

    STACK_ALIGN = const 16,
    REDZONE_SIZE = const 128,
    RTINF_SIZE = const size_of::<RtSigInfo>(),
    FP_AREA = const 32 * 16 + 16, // q0-q31, fpcr, fpsr
    FRAME_SIZE = const size_of::<ArchIntRegs>(),
    SYS_SIGRETURN = const SYS_SIGRETURN,
]);

// The kernel enters here for a CPU exception in user code, with pc and x0
// saved in the sigcontrol struct (like for signals), the exception in
// saved_excp_code/addr, and signal delivery inhibited. The frame is the one
// __relibc_internal_sigentry builds; inner_excp maps the exception to a
// signal and runs its handler or ends the process.
asmfunction!(__relibc_internal_excpentry: ["
    clrex

    mrs x0, tpidr_el0 // ABI ptr
    ldr x0, [x0] // TCB ptr

    stp x1, x2, [x0, #{tcb_sa_off} + {sa_tmp_x1_x2}]
    stp x3, x4, [x0, #{tcb_sa_off} + {sa_tmp_x3_x4}]
    stp x5, x6, [x0, #{tcb_sa_off} + {sa_tmp_x5_x6}]
    stp x7, x8, [x0, #{tcb_sa_off} + {sa_tmp_x7_x8}]
    mov x1, sp
    str x1, [x0, #{tcb_sa_off} + {sa_tmp_sp}]

    // Use the alternate stack, unless already on it, if a handler of an
    // exception signal asked for it (SA_ONSTACK): a stack overflow cannot
    // be handled on the overflowed stack. With no alternate stack, top is
    // usize::MAX and bottom 0, so sp stays.
    adrp x2, {bitset}
    ldr w2, [x2, #:lo12:{bitset}]
    cbz w2, 1f
    ldr x3, [x0, #{tcb_sa_off} + {sa_altstack_top}]
    ldr x4, [x0, #{tcb_sa_off} + {sa_altstack_bottom}]
    // Keep the faulting code's flags, saved below (see sigentry).
    mrs x5, nzcv
    cmp x1, x3
    csel x1, x3, x1, hi
    cmp x1, x4
    csel x1, x3, x1, ls
    msr nzcv, x5
1:
    sub x1, x1, {REDZONE_SIZE}
    and x1, x1, -{STACK_ALIGN}
    mov sp, x1

    sub sp, sp, #{FP_AREA}
    stp q0, q1, [sp, #0]
    stp q2, q3, [sp, #32]
    stp q4, q5, [sp, #64]
    stp q6, q7, [sp, #96]
    stp q8, q9, [sp, #128]
    stp q10, q11, [sp, #160]
    stp q12, q13, [sp, #192]
    stp q14, q15, [sp, #224]
    stp q16, q17, [sp, #256]
    stp q18, q19, [sp, #288]
    stp q20, q21, [sp, #320]
    stp q22, q23, [sp, #352]
    stp q24, q25, [sp, #384]
    stp q26, q27, [sp, #416]
    stp q28, q29, [sp, #448]
    stp q30, q31, [sp, #480]
    mrs x2, fpcr
    mrs x3, fpsr
    str x2, [sp, #512]
    str x3, [sp, #520]

    ldr x2, [x0, #{tcb_sc_off} + {sc_saved_pc}]
    ldr x3, [x0, #{tcb_sc_off} + {sc_saved_x0}]
    stp x2, x3, [sp, #-16]!

    ldr x2, [x0, #{tcb_sa_off} + {sa_tmp_sp}]
    mrs x3, nzcv
    stp x2, x3, [sp, #-16]!

    ldp x2, x3, [x0, #{tcb_sa_off} + {sa_tmp_x1_x2}]
    stp x3, x2, [sp, #-16]!
    ldp x3, x4, [x0, #{tcb_sa_off} + {sa_tmp_x3_x4}]
    stp x4, x3, [sp, #-16]!
    ldp x5, x6, [x0, #{tcb_sa_off} + {sa_tmp_x5_x6}]
    stp x6, x5, [sp, #-16]!
    ldp x7, x8, [x0, #{tcb_sa_off} + {sa_tmp_x7_x8}]
    stp x8, x7, [sp, #-16]!

    stp x10, x9, [sp, #-16]!
    stp x12, x11, [sp, #-16]!
    stp x14, x13, [sp, #-16]!
    stp x16, x15, [sp, #-16]!
    stp x18, x17, [sp, #-16]!
    stp x20, x19, [sp, #-16]!
    stp x22, x21, [sp, #-16]!
    stp x24, x23, [sp, #-16]!
    stp x26, x25, [sp, #-16]!
    stp x28, x27, [sp, #-16]!
    stp x30, x29, [sp, #-16]!

    sub sp, sp, #64

    mov x0, sp
    bl {inner_excp}

    add sp, sp, #64

    // sp is at the frame (ArchIntRegs: x30 down to x1, sp, nzcv, pc, x0),
    // with the FP/SIMD area after it. Restore that area here; the kernel
    // restores all general purpose registers, sp, pc and the flags
    // (SYS_SIGRETURN), as returning by ourselves would need one of them to
    // hold the address: there is no memory-indirect branch.
    add x0, sp, #{FRAME_SIZE}
    ldp q0, q1, [x0, #0]
    ldp q2, q3, [x0, #32]
    ldp q4, q5, [x0, #64]
    ldp q6, q7, [x0, #96]
    ldp q8, q9, [x0, #128]
    ldp q10, q11, [x0, #160]
    ldp q12, q13, [x0, #192]
    ldp q14, q15, [x0, #224]
    ldp q16, q17, [x0, #256]
    ldp q18, q19, [x0, #288]
    ldp q20, q21, [x0, #320]
    ldp q22, q23, [x0, #352]
    ldp q24, q25, [x0, #384]
    ldp q26, q27, [x0, #416]
    ldp q28, q29, [x0, #448]
    ldp q30, q31, [x0, #480]
    ldr x1, [x0, #512]
    msr fpcr, x1
    ldr x1, [x0, #520]
    msr fpsr, x1
    mov x0, sp
    mov x8, #{SYS_SIGRETURN}
    svc 0

    // Only reached with a kernel that has no SYS_SIGRETURN: return by
    // ourselves, which loses x18 (used as the branch register).
    ldp x30, x29, [sp], #16
    ldp x28, x27, [sp], #16
    ldp x26, x25, [sp], #16
    ldp x24, x23, [sp], #16
    ldp x22, x21, [sp], #16
    ldp x20, x19, [sp], #16
    ldp x18, x17, [sp], #16
    ldp x16, x15, [sp], #16
    ldp x14, x13, [sp], #16
    ldp x12, x11, [sp], #16
    ldp x10, x9, [sp], #16
    ldp x8, x7, [sp], #16
    ldp x6, x5, [sp], #16
    ldp x4, x3, [sp], #16
    ldp x2, x1, [sp], #16
    ldr x0, [sp, #8]
    msr nzcv, x0
    mov x18, sp
    ldr x0, [x18]
    mov sp, x0
    ldp x18, x0, [x18, #16]
    br x18
"] <= [
    tcb_sc_off = const (offset_of!(crate::Tcb, os_specific) + offset_of!(RtSigarea, control)),
    tcb_sa_off = const (offset_of!(crate::Tcb, os_specific) + offset_of!(RtSigarea, arch)),
    sa_tmp_x1_x2 = const offset_of!(SigArea, tmp_x1_x2),
    sa_tmp_x3_x4 = const offset_of!(SigArea, tmp_x3_x4),
    sa_tmp_x5_x6 = const offset_of!(SigArea, tmp_x5_x6),
    sa_tmp_x7_x8 = const offset_of!(SigArea, tmp_x7_x8),
    sa_tmp_sp = const offset_of!(SigArea, tmp_sp),
    sa_altstack_top = const offset_of!(SigArea, altstack_top),
    sa_altstack_bottom = const offset_of!(SigArea, altstack_bottom),
    sc_saved_pc = const offset_of!(Sigcontrol, saved_ip),
    sc_saved_x0 = const offset_of!(Sigcontrol, saved_archdep_reg),
    bitset = sym GLOBAL_EXCP_STACK_BITSET,
    inner_excp = sym inner_excp_c,
    STACK_ALIGN = const 16,
    REDZONE_SIZE = const 128,
    FP_AREA = const 32 * 16 + 16, // q0-q31, fpcr, fpsr
    FRAME_SIZE = const size_of::<ArchIntRegs>(),
    SYS_SIGRETURN = const SYS_SIGRETURN,
]);

/// Exception signals (bit = signal number) whose handler wants the
/// alternate stack (SA_ONSTACK).
pub(crate) static GLOBAL_EXCP_STACK_BITSET: AtomicU32 = AtomicU32::new(0);

asmfunction!(__relibc_internal_rlct_clone_ret: ["
    # Load registers
    ldp x8, x0, [sp], #16
    ldp x1, x2, [sp], #16
    ldp x3, x4, [sp], #16

    # Call entry point
    blr x8

    ret
"] <= []);

pub fn current_sp() -> usize {
    let sp: usize;
    unsafe {
        core::arch::asm!("mov {}, sp", out(reg) sp);
    }
    sp
}

pub unsafe fn manually_enter_trampoline() {
    let ctl = unsafe { &Tcb::current().unwrap().os_specific.control };

    ctl.saved_archdep_reg.set(0);
    let ip_location = &raw const ctl.saved_ip as usize;

    unsafe {
        core::arch::asm!("
                bl 2f
                b 3f
            2:
                str lr, [x0]
                b __relibc_internal_sigentry
            3:
            ",
            inout("x0") ip_location => _, out("lr") _);
    }
}

#[expect(unused_variables, reason = "function not yet fully implemented")]
pub unsafe fn arch_pre(stack: &mut SigStack, os: &mut SigArea) -> PosixStackt {
    // uc_stack: the alternate stack and whether the interrupted code was on it.
    get_sigaltstack(os, stack.regs.sp).into()
}
/// map to `si_signo` and `si_code`, from the exception class (ESR_EL1.EC)
pub(crate) fn map_err_code(excp: &syscall::Exception) -> (usize, usize) {
    use redox_protocols::protocol::*;
    match excp.code {
        0x00 | 0x0e => (SIGILL, 1 /* ILL_ILLOPC */),
        0x22 | 0x26 => (SIGBUS, 1 /* BUS_ADRALN */),
        0x2f => (SIGBUS, 3 /* BUS_OBJERR: SError */),
        0x28 | 0x2c => (SIGFPE, 0),
        0x30..=0x3c => (SIGTRAP, 1 /* TRAP_BRKPT */),
        // Instruction and data aborts. The fault status is not passed on, so
        // an access to a mapped page without permission is also MAPERR.
        0x20 | 0x21 | 0x24 | 0x25 => (SIGSEGV, 1 /* SEGV_MAPERR */),
        _ => (SIGSEGV, 0),
    }
}
pub fn arch_ret_to_sig(stack: &mut SigStack, control: &Sigcontrol) {
    let orig_pc = core::mem::replace(
        &mut stack.regs.pc,
        __relibc_internal_sigentry as *const () as usize,
    );
    control.saved_ip.set(orig_pc);
    control.saved_archdep_reg.set(stack.regs.x0);
}
pub(crate) static PROC_FD: SyncUnsafeCell<usize> = SyncUnsafeCell::new(usize::MAX);
static PROC_CALL: [usize; 1] = [ProcCall::Sigdeq as usize];
