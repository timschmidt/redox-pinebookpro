//! Non-secure EL1 GICv3 CPU interface. Local DAIF.I must be masked during init.
use core::arch::asm;

pub(crate) unsafe fn enable_system_registers() -> Result<(), ()> {
    let mut sre: u64;
    unsafe {
        asm!("mrs {}, icc_sre_el1", out(reg) sre, options(nostack, preserves_flags));
        sre |= 1;
        asm!("msr icc_sre_el1, {}", "isb", in(reg) sre, options(nostack, preserves_flags));
        asm!("mrs {}, icc_sre_el1", out(reg) sre, options(nostack, preserves_flags));
    }
    if sre & 1 == 0 {
        return Err(());
    }
    Ok(())
}

pub(crate) unsafe fn init() {
    let ctlr: u64;
    unsafe {
        asm!("msr icc_igrpen1_el1, xzr", "isb", "mrs {}, icc_ctlr_el1", out(reg) ctlr, options(nostack, preserves_flags));
        // Firmware can leave stale priority state. The number of implemented
        // active-priority registers follows ICC_CTLR_EL1.PRIbits.
        let priority_bits = ((ctlr >> 8) & 7) + 1;
        asm!("msr icc_ap1r0_el1, xzr", options(nostack, preserves_flags));
        if priority_bits > 5 {
            asm!("msr icc_ap1r1_el1, xzr", options(nostack, preserves_flags));
        }
        if priority_bits > 6 {
            asm!(
                "msr icc_ap1r2_el1, xzr",
                "msr icc_ap1r3_el1, xzr",
                options(nostack, preserves_flags)
            );
        }
        // EOImode=1: EOIR only drops the running priority and DIR
        // deactivates. Interrupts handed to userspace drop priority at once
        // and stay active (not redelivered) until the driver acknowledges
        // them; with EOImode=0 a pending driver would block every interrupt
        // of equal or lower priority, timer ticks and IPIs included, on
        // the CPU that took it.
        asm!("msr icc_ctlr_el1, {}", "msr icc_bpr1_el1, xzr", "msr icc_pmr_el1, {}",
            "isb", "msr icc_igrpen1_el1, {}", "isb",
            in(reg) ICC_CTLR_EOIMODE, in(reg) 0xffu64, in(reg) 1u64,
            options(nostack, preserves_flags));
    }
}

pub(crate) fn acknowledge() -> u32 {
    let iar: u64;
    unsafe {
        asm!("mrs {}, icc_iar1_el1", "dsb sy", out(reg) iar, options(nostack, preserves_flags));
    }
    // INTID occupies 24 bits. In particular, retain special IDs 1020..1023.
    (iar & 0x00ff_ffff) as u32
}

const ICC_CTLR_EOIMODE: u64 = 1 << 1;

/// Complete an interrupt handled in the kernel: drop priority, deactivate.
pub(crate) fn end(irq: u32) {
    if irq >= 1020 {
        return;
    }
    unsafe {
        asm!("dsb sy", "msr icc_eoir1_el1, {0}", "isb", "msr icc_dir_el1, {0}", "isb",
            in(reg) u64::from(irq), options(nostack, preserves_flags));
    }
}

/// Drop the running priority only; the interrupt stays active.
pub(crate) fn priority_drop(irq: u32) {
    if irq >= 1020 {
        return;
    }
    unsafe {
        asm!("msr icc_eoir1_el1, {}", "isb", in(reg) u64::from(irq), options(nostack, preserves_flags));
    }
}

/// Deactivate an interrupt whose priority was already dropped.
pub(crate) fn deactivate(irq: u32) {
    if irq >= 1020 {
        return;
    }
    unsafe {
        asm!("dsb sy", "msr icc_dir_el1, {}", "isb", in(reg) u64::from(irq), options(nostack, preserves_flags));
    }
}

pub(crate) fn supports_range_selector() -> bool {
    let ctlr: u64;
    unsafe {
        asm!("mrs {}, icc_ctlr_el1", out(reg) ctlr, options(nostack, preserves_flags));
    }
    ctlr & (1 << 18) != 0
}

pub(crate) fn send_sgi(value: u64) {
    unsafe {
        asm!("dsb ishst", "msr icc_sgi1r_el1, {}", "isb",
            in(reg) value, options(nostack, preserves_flags));
    }
}
