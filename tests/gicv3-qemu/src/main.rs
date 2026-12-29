//! Real GICv3 MMIO/CPU-interface exercise, using the kernel's source modules.
//! This is a standalone bare-metal test, not a Redox userspace boot test.
#![no_std]
#![no_main]

use core::{
    arch::{asm, global_asm},
    fmt::{self, Write},
    ptr::{read_volatile, write_volatile},
};

#[path = "../../../sources/kernel/src/arch/aarch64/device/irqchip/gicv3_cpu.rs"]
mod gicv3_cpu;
#[path = "../../../sources/kernel/src/arch/aarch64/device/irqchip/gicv3_regs.rs"]
mod gicv3_regs;
use gicv3_regs::{RegisterIo, Registers};

global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
_start:
    msr daifset, #15
    ldr x1, =__stack_top
    mrs x0, CurrentEL
    cmp x0, #8
    b.ne 2f
    msr sp_el1, x1
    mov x0, #(1 << 31)
    msr hcr_el2, x0
    mov x0, #3
    msr cnthctl_el2, x0
    msr cntvoff_el2, xzr
    mov x0, #0x3c5
    msr spsr_el2, x0
    adr x0, 2f
    msr elr_el2, x0
    eret
2:
    mov sp, x1
    ldr x0, =__bss_start
    ldr x1, =__bss_end
3:
    cmp x0, x1
    b.hs 4f
    str xzr, [x0], #8
    b 3b
4:
    bl smoke_main
5:
    wfi
    b 5b
"#
);

struct Serial;
impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            unsafe {
                while read_volatile(0x0900_0018 as *const u32) & (1 << 5) != 0 {}
                write_volatile(0x0900_0000 as *mut u32, u32::from(byte));
            }
        }
        Ok(())
    }
}

struct Mmio;
impl RegisterIo for Mmio {
    fn read32(&self, address: usize) -> u32 {
        unsafe { read_volatile(address as *const u32) }
    }
    fn read64(&self, address: usize) -> u64 {
        unsafe { read_volatile(address as *const u64) }
    }
    fn write32(&self, address: usize, value: u32) {
        unsafe { write_volatile(address as *mut u32, value) }
    }
    fn write64(&self, address: usize, value: u64) {
        unsafe { write_volatile(address as *mut u64, value) }
    }
    fn barrier(&self) {
        unsafe {
            asm!("dsb sy", options(nostack, preserves_flags));
        }
    }
}

fn counter() -> u64 {
    let value;
    unsafe {
        asm!("mrs {}, cntpct_el0", out(reg) value, options(nostack, preserves_flags));
    }
    value
}

fn expect_irq(expected: u32, frequency: u64) {
    let start = counter();
    loop {
        let irq = gicv3_cpu::acknowledge();
        if irq == expected {
            return;
        }
        assert_eq!(irq, 1023, "unexpected INTID (or truncated spurious ID)");
        assert!(
            counter().wrapping_sub(start) < frequency,
            "interrupt delivery timed out"
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn smoke_main() -> ! {
    let mpidr: u64;
    let frequency: u64;
    unsafe {
        asm!("mrs {}, mpidr_el1", "mrs {}, cntfrq_el0", out(reg) mpidr, out(reg) frequency);
    }
    let _ = writeln!(
        Serial,
        "GICv3 smoke: MPIDR={mpidr:#x} frequency={frequency}"
    );
    let regs = Registers::discover(
        Mmio,
        (0x0800_0000, 0x1_0000),
        &[(0x080a_0000, 0xf6_0000)],
        None,
        mpidr,
    )
    .expect("discover");
    unsafe {
        gicv3_cpu::enable_system_registers().expect("SRE blocked");
    }
    regs.init_distributor(mpidr).expect("distributor");
    regs.init_redistributor().expect("redistributor");
    unsafe {
        gicv3_cpu::init();
    }
    assert_eq!(gicv3_cpu::acknowledge(), 1023);

    // SGI 0 to the executing CPU, using its complete cluster affinity.
    regs.set_enabled(0, true).unwrap();
    let sgi = ((mpidr >> 32) & 0xff) << 48
        | ((mpidr >> 16) & 0xff) << 32
        | ((mpidr >> 8) & 0xff) << 16
        | (1 << (mpidr & 0xf));
    unsafe {
        asm!("dsb ishst", "msr icc_sgi1r_el1, {}", "isb", in(reg) sgi);
    }
    expect_irq(0, frequency);
    gicv3_cpu::end(0);
    let _ = writeln!(Serial, "PASS SGI0");

    // Emulate a device asserting the same SPI used by RK3399 UART2.
    regs.configure(132, 1).unwrap();
    regs.set_enabled(132, true).unwrap();
    Mmio.write32(0x0800_0210, 1 << 4);
    Mmio.barrier();
    expect_irq(132, frequency);
    gicv3_cpu::end(132);
    regs.set_enabled(132, false).unwrap();
    let _ = writeln!(Serial, "PASS SPI132");

    regs.configure(27, 8).unwrap();
    regs.set_enabled(27, true).unwrap();
    unsafe {
        asm!("msr cntv_tval_el0, {}", "msr cntv_ctl_el0, {}", "isb",
            in(reg) frequency / 100, in(reg) 1u64);
    }
    expect_irq(27, frequency);
    unsafe {
        asm!("msr cntv_ctl_el0, xzr", "isb");
    }
    gicv3_cpu::end(27);
    regs.set_enabled(27, false).unwrap();
    assert_eq!(gicv3_cpu::acknowledge(), 1023);
    let _ = writeln!(Serial, "PASS timer27 and spurious1023");
    let _ = writeln!(Serial, "PASS gicv3 hardware smoke");
    exit(0)
}

fn exit(code: u64) -> ! {
    let args = [0x20026u64, code];
    unsafe {
        asm!("hlt #0xf000", in("x0") 0x20u64, in("x1") args.as_ptr());
    }
    loop {
        unsafe {
            asm!("wfi");
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Serial, "FAIL: {info}");
    exit(1)
}
