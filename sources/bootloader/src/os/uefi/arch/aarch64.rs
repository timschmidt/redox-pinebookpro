use core::{arch::asm, fmt::Write, slice};
use uefi::status::Result;

use crate::{
    KernelArgs,
    arch::{ENTRY_ADDRESS_MASK, PAGE_ENTRIES, PF_PRESENT, PF_TABLE, PHYS_OFFSET},
    logger::LOGGER,
};

use super::super::{OsEfi, memory_map::memory_map};

mod handoff_asm;
mod handoff_console;

unsafe fn dump_page_tables(table_phys: u64, table_virt: u64, table_level: u64) {
    unsafe {
        let entries = slice::from_raw_parts(table_phys as *const u64, PAGE_ENTRIES);
        for (i, entry) in entries.iter().enumerate() {
            let phys = entry & ENTRY_ADDRESS_MASK;
            let flags = entry & !ENTRY_ADDRESS_MASK;
            if flags & PF_PRESENT == 0 {
                continue;
            }
            let mut shift = 39u64;
            for _ in 0..table_level {
                shift -= 9;
                print!("\t");
            }
            let virt = table_virt + (i as u64) << shift;
            println!(
                "index {} virt {:#x}: phys {:#x} flags {:#x}",
                i, virt, phys, flags
            );
            if table_level < 3 && flags & PF_TABLE == PF_TABLE {
                dump_page_tables(phys, virt, table_level + 1);
            }
        }
    }
}

unsafe extern "C" fn kernel_entry(
    page_phys: usize,
    stack: u64,
    func: u64,
    args: *const KernelArgs,
) -> ! {
    unsafe {
        let console = if (*args).acpi_rsdp_base != 0 {
            handoff_console::HandoffConsole::from_dtb(slice::from_raw_parts(
                (*args).acpi_rsdp_base as *const u8,
                (*args).acpi_rsdp_size as usize,
            ))
        } else {
            None
        };
        handoff_console::mark(&console, b"\r\nR0: before ExitBootServices\r\n");
        // Read memory map and exit boot services
        memory_map().exit_boot_services();
        handoff_console::mark(&console, b"R1: after ExitBootServices\r\n");

        handoff_asm::enter(
            page_phys,
            stack,
            func,
            args as usize,
            console.as_ref().map_or(0, |c| c.base()),
        );
    }
}

pub fn main() -> Result<()> {
    LOGGER.init();

    let mut os = OsEfi::new();

    // Disable cursor
    let _ = (os.st.ConsoleOut.EnableCursor)(os.st.ConsoleOut, false);

    let currentel: u64;
    unsafe {
        asm!(
            "mrs {0}, currentel", // Read current exception level
            out(reg) currentel,
        );
    }
    log::info!("Currently in EL{}", (currentel >> 2) & 3);

    let (page_phys, func, args) = crate::main(&mut os);

    unsafe {
        let stack = args.stack_base + args.stack_size + PHYS_OFFSET;

        // dump_page_tables(page_phys as _, 0, 0);

        // One line: each console line costs tens of ms on the Pinebook
        // Pro's firmware console (the KernelArgs dump was ~0.5 s).
        println!(
            "kernel_entry({:#x}, {:#x}, {:#x}, {:p})",
            page_phys, stack, func, &args
        );

        kernel_entry(page_phys, stack, func, &args);
    }
}

pub fn disable_interrupts() {
    unsafe {
        asm!("msr daifset, #2");
    }
}
