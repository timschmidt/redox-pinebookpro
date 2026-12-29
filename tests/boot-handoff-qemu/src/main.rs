//! Execute the production loader's cache/MMU handoff from EL1 and EL2.
#![no_std]
#![no_main]
#![feature(sync_unsafe_cell)]

use core::{
    arch::{asm, global_asm},
    cell::SyncUnsafeCell,
    fmt::{self, Write},
};

#[path = "../../../sources/bootloader/src/os/uefi/arch/aarch64/handoff_asm.rs"]
mod handoff_asm;

const HIGH: usize = 0xffff800000000000;
const MAGIC: usize = 0x123456789abcdef0;

#[repr(C, align(4096))]
struct Table([u64; 512]);
#[repr(C, align(16))]
struct Stack([u8; 16384]);

static ROOT: SyncUnsafeCell<Table> = SyncUnsafeCell::new(Table([0; 512]));
static LEVEL1: SyncUnsafeCell<Table> = SyncUnsafeCell::new(Table([0; 512]));
static KERNEL_STACK: SyncUnsafeCell<Stack> = SyncUnsafeCell::new(Stack([0; 16384]));
static PAYLOAD: SyncUnsafeCell<[usize; 3]> = SyncUnsafeCell::new([0; 3]);

global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
_start:
    msr daifset, #15
    ldr x1, =__stack_top
    mov sp, x1
    ldr x0, =__bss_start
    ldr x1, =__bss_end
2:
    cmp x0, x1
    b.hs 3f
    str xzr, [x0], #8
    b 2b
3:
    bl firmware_main
4:
    wfi
    b 4b
"#
);

struct Serial;
impl Write for Serial {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            unsafe {
                while core::ptr::read_volatile(0x09000018 as *const u32) & (1 << 5) != 0 {}
                core::ptr::write_volatile(0x09000000 as *mut u32, byte.into());
            }
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "C" fn firmware_main() -> ! {
    unsafe {
        let initial_el: usize;
        let ccidx: usize;
        asm!("mrs {}, CurrentEL", "mrs {}, id_aa64mmfr2_el1", out(reg) initial_el, out(reg) ccidx);
        let _ = writeln!(
            Serial,
            "Handoff: EL{} caches={} CCIDX={}",
            initial_el >> 2,
            cfg!(feature = "caches-on"),
            (ccidx >> 20) & 15
        );
        let root = ROOT.get();
        let level1 = LEVEL1.get();
        (*root).0[0] = level1 as u64 | 3;
        (*root).0[256] = level1 as u64 | 3;
        // Device at 0..1 GiB; normal WB RAM at 1..2 GiB. Attribute indices
        // match the production MAIR. The second L0 slot tests TTBR1 too.
        (*level1).0[0] = 0x609;
        (*level1).0[1] = 0x40000701;
        #[cfg(feature = "caches-on")]
        {
            let tcr: u64 = if initial_el == 8 {
                0x80803510
            } else {
                0x10b5103510
            };
            let sctlr: u64;
            if initial_el == 8 {
                asm!("msr mair_el2, {mair}", "msr tcr_el2, {tcr}",
                    // TTBR0_EL2's architectural encoding (the pinned Rust
                    // assembler rejects its symbolic name on this target).
                    "msr S3_4_C2_C0_0, {table}", "dsb sy", "isb",
                    "mrs {sctlr}, sctlr_el2", "orr {sctlr}, {sctlr}, #1",
                    "orr {sctlr}, {sctlr}, #4", "orr {sctlr}, {sctlr}, #0x1000",
                    "msr sctlr_el2, {sctlr}", "isb",
                    mair=in(reg) 0xbb0044ffu64, tcr=in(reg) tcr, table=in(reg) root,
                    sctlr=out(reg) sctlr);
            } else {
                asm!("msr mair_el1, {mair}", "msr tcr_el1, {tcr}",
                    "msr ttbr0_el1, {table}", "msr ttbr1_el1, {table}", "dsb sy", "isb",
                    "mrs {sctlr}, sctlr_el1", "orr {sctlr}, {sctlr}, #1",
                    "orr {sctlr}, {sctlr}, #4", "orr {sctlr}, {sctlr}, #0x1000",
                    "msr sctlr_el1, {sctlr}", "isb",
                    mair=in(reg) 0xbb0044ffu64, tcr=in(reg) tcr, table=in(reg) root,
                    sctlr=out(reg) sctlr);
            }
            let _ = sctlr;
        }
        // Dirty payload and page-table writes after caches are enabled.
        core::ptr::write_volatile(PAYLOAD.get(), [MAGIC, root as usize, initial_el]);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*level1).0[1]), 0x40000701);
        handoff_asm::enter(
            root as usize,
            (KERNEL_STACK.get() as usize + 16384 + HIGH) as u64,
            (kernel_main as *const () as usize + HIGH) as u64,
            PAYLOAD.get() as usize,
            0,
        )
    }
}

extern "C" fn kernel_main(args: *const [usize; 3]) -> ! {
    unsafe {
        let el: usize;
        let sctlr: usize;
        let root0: usize;
        let root1: usize;
        let stack: usize;
        let daif: usize;
        asm!("mrs {}, CurrentEL", "mrs {}, sctlr_el1", "mrs {}, ttbr0_el1",
            "mrs {}, ttbr1_el1", "mov {}, sp", "mrs {}, daif",
            out(reg) el, out(reg) sctlr, out(reg) root0, out(reg) root1,
            out(reg) stack, out(reg) daif);
        let payload = core::ptr::read_volatile(args);
        assert_eq!(el, 4);
        assert_eq!(sctlr & 0x1005, 0x1005);
        assert_eq!(root0, payload[1]);
        assert_eq!(root1, payload[1]);
        assert_eq!(payload[0], MAGIC);
        assert_eq!(
            core::ptr::read_volatile((args as usize + HIGH) as *const usize),
            MAGIC
        );
        assert!(stack >= HIGH);
        assert_eq!(stack & 15, 0);
        assert_eq!(daif & 0x3c0, 0x3c0);
        let _ = writeln!(
            Serial,
            "PASS production handoff: EL1, MMU/I/D, TTBR0/1, x0, high stack, payload, DAIF"
        );
        exit(0)
    }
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
    let _ = writeln!(Serial, "FAIL {info}");
    exit(1)
}
