//! Hardware breakpoints, watchpoints and single-step for debuggers.
//!
//! A traced thread can have its own breakpoint and watchpoint registers
//! (proc `debug-regs`) and be single-stepped (PTRACE_STOP_SINGLESTEP). The
//! state lives in the thread's arch context and is loaded into the CPU when
//! the thread is switched to; the CPU's registers are cleared again when a
//! thread without it follows. Everything matches EL0 only (MDSCR_EL1.KDE
//! stays clear), so the kernel itself never takes debug exceptions.

use core::arch::asm;

use ::syscall::DebugRegisters;

use crate::{
    arch::interrupt::InterruptStack,
    syscall::error::*,
};

/// MDSCR_EL1 bits
const MDSCR_SS: u64 = 1 << 0;
const MDSCR_MDE: u64 = 1 << 15;
/// SPSR_EL1.SS: step one instruction after the exception return.
const SPSR_SS: usize = 1 << 21;

#[derive(Clone, Debug, Default)]
pub struct HwDebug {
    pub regs: DebugRegisters,
    pub step: bool,
}

impl HwDebug {
    fn any_enabled(&self) -> bool {
        self.regs.bcr.iter().chain(self.regs.wcr.iter()).any(|c| c & 1 != 0)
    }
    pub fn is_empty(&self) -> bool {
        !self.step && !self.any_enabled()
    }
}

/// How many breakpoint and watchpoint register pairs the CPU has.
pub fn counts() -> (usize, usize) {
    let dfr0: u64;
    unsafe { asm!("mrs {}, id_aa64dfr0_el1", out(reg) dfr0, options(nomem, nostack, preserves_flags)) };
    let brps = ((dfr0 >> 12) & 0xf) as usize + 1;
    let wrps = ((dfr0 >> 20) & 0xf) as usize + 1;
    (brps.min(16), wrps.min(16))
}

/// Keeps what a debugger may set, matching EL0 only: enabled breakpoints
/// are unlinked address matches (BAS kept), enabled watchpoints keep their
/// load/store and byte-select bits.
pub fn sanitize(regs: &DebugRegisters) -> Result<DebugRegisters> {
    let (brps, wrps) = counts();
    let mut out = DebugRegisters {
        breakpoints: brps,
        watchpoints: wrps,
        ..Default::default()
    };
    for i in 0..16 {
        let bcr = regs.bcr[i];
        if bcr & 1 == 0 {
            continue;
        }
        let addr = regs.bvr[i];
        if i >= brps || addr % 4 != 0 || addr >= crate::USER_END_OFFSET {
            return Err(Error::new(EINVAL));
        }
        out.bvr[i] = addr;
        // E | PMC = EL0 | BAS
        out.bcr[i] = 1 | (0b10 << 1) | (bcr & (0xf << 5));
    }
    for i in 0..16 {
        let wcr = regs.wcr[i];
        if wcr & 1 == 0 {
            continue;
        }
        let addr = regs.wvr[i];
        let lsc = wcr & (0b11 << 3);
        let bas = wcr & (0xff << 5);
        if i >= wrps || addr % 8 != 0 || addr >= crate::USER_END_OFFSET || lsc == 0 || bas == 0 {
            return Err(Error::new(EINVAL));
        }
        out.wvr[i] = addr;
        // E | PAC = EL0 | LSC | BAS
        out.wcr[i] = 1 | (0b10 << 1) | lsc | bas;
    }
    Ok(out)
}

unsafe fn write_breakpoint(i: usize, value: usize, control: usize) {
    unsafe {
        match i {
            0 => asm!("msr dbgbvr0_el1, {0}", "msr dbgbcr0_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            1 => asm!("msr dbgbvr1_el1, {0}", "msr dbgbcr1_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            2 => asm!("msr dbgbvr2_el1, {0}", "msr dbgbcr2_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            3 => asm!("msr dbgbvr3_el1, {0}", "msr dbgbcr3_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            4 => asm!("msr dbgbvr4_el1, {0}", "msr dbgbcr4_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            5 => asm!("msr dbgbvr5_el1, {0}", "msr dbgbcr5_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            6 => asm!("msr dbgbvr6_el1, {0}", "msr dbgbcr6_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            7 => asm!("msr dbgbvr7_el1, {0}", "msr dbgbcr7_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            8 => asm!("msr dbgbvr8_el1, {0}", "msr dbgbcr8_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            9 => asm!("msr dbgbvr9_el1, {0}", "msr dbgbcr9_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            10 => asm!("msr dbgbvr10_el1, {0}", "msr dbgbcr10_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            11 => asm!("msr dbgbvr11_el1, {0}", "msr dbgbcr11_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            12 => asm!("msr dbgbvr12_el1, {0}", "msr dbgbcr12_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            13 => asm!("msr dbgbvr13_el1, {0}", "msr dbgbcr13_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            14 => asm!("msr dbgbvr14_el1, {0}", "msr dbgbcr14_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            15 => asm!("msr dbgbvr15_el1, {0}", "msr dbgbcr15_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            _ => {}
        }
    }
}

unsafe fn write_watchpoint(i: usize, value: usize, control: usize) {
    unsafe {
        match i {
            0 => asm!("msr dbgwvr0_el1, {0}", "msr dbgwcr0_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            1 => asm!("msr dbgwvr1_el1, {0}", "msr dbgwcr1_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            2 => asm!("msr dbgwvr2_el1, {0}", "msr dbgwcr2_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            3 => asm!("msr dbgwvr3_el1, {0}", "msr dbgwcr3_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            4 => asm!("msr dbgwvr4_el1, {0}", "msr dbgwcr4_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            5 => asm!("msr dbgwvr5_el1, {0}", "msr dbgwcr5_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            6 => asm!("msr dbgwvr6_el1, {0}", "msr dbgwcr6_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            7 => asm!("msr dbgwvr7_el1, {0}", "msr dbgwcr7_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            8 => asm!("msr dbgwvr8_el1, {0}", "msr dbgwcr8_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            9 => asm!("msr dbgwvr9_el1, {0}", "msr dbgwcr9_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            10 => asm!("msr dbgwvr10_el1, {0}", "msr dbgwcr10_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            11 => asm!("msr dbgwvr11_el1, {0}", "msr dbgwcr11_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            12 => asm!("msr dbgwvr12_el1, {0}", "msr dbgwcr12_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            13 => asm!("msr dbgwvr13_el1, {0}", "msr dbgwcr13_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            14 => asm!("msr dbgwvr14_el1, {0}", "msr dbgwcr14_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            15 => asm!("msr dbgwvr15_el1, {0}", "msr dbgwcr15_el1, {1}", in(reg) value, in(reg) control, options(nostack, preserves_flags)),
            _ => {}
        }
    }
}

fn mdscr() -> u64 {
    let value: u64;
    unsafe { asm!("mrs {}, mdscr_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

fn set_mdscr(value: u64) {
    unsafe { asm!("msr mdscr_el1, {}", "isb", in(reg) value, options(nostack, preserves_flags)) };
}

/// Loads a thread's debug state into this CPU (`None`: all disabled).
pub fn load(state: Option<&HwDebug>) {
    let (brps, wrps) = counts();
    let empty = DebugRegisters::default();
    let regs = state.map_or(&empty, |s| &s.regs);
    unsafe {
        for i in 0..brps {
            write_breakpoint(i, regs.bvr[i], regs.bcr[i]);
        }
        for i in 0..wrps {
            write_watchpoint(i, regs.wvr[i], regs.wcr[i]);
        }
    }
    let mut value = mdscr() & !(MDSCR_SS | MDSCR_MDE);
    if state.is_some_and(HwDebug::any_enabled) {
        value |= MDSCR_MDE;
    }
    if state.is_some_and(|s| s.step) {
        value |= MDSCR_SS;
    }
    set_mdscr(value);
}

/// Steps the current thread by one instruction when it returns to user
/// mode (`stack` is its exception frame).
pub fn arm_step(state: &mut Option<alloc::boxed::Box<HwDebug>>, stack: &mut InterruptStack) {
    state.get_or_insert_default().step = true;
    stack.iret.spsr_el1 |= SPSR_SS;
    set_mdscr(mdscr() | MDSCR_SS);
}

/// The step has happened (or is no longer wanted).
pub fn disarm_step(state: &mut Option<alloc::boxed::Box<HwDebug>>, stack: &mut InterruptStack) {
    if let Some(debug) = state {
        debug.step = false;
        if debug.is_empty() {
            *state = None;
        }
    }
    stack.iret.spsr_el1 &= !SPSR_SS;
    set_mdscr(mdscr() & !MDSCR_SS);
}
