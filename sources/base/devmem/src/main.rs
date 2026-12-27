//! `devmem ADDR [COUNT]` reads COUNT (default 1) 32-bit words at physical ADDR.
//! `devmem -w ADDR VALUE` writes VALUE, then reads it back.
//!
//! Addresses and values are hexadecimal (an optional 0x prefix is accepted).
//! Accessing a device whose clock or power is off can stall the CPU on the bus:
//! this tool is meant for hardware bring-up only.

use std::process::exit;

fn hex(s: &str) -> usize {
    let t = s.trim_start_matches("0x").trim_start_matches("0X");
    usize::from_str_radix(t, 16).unwrap_or_else(|_| {
        eprintln!("devmem: invalid hex number {s:?}");
        exit(2)
    })
}

fn map(addr: usize, words: usize) -> (*mut u32, usize) {
    let page = addr & !0xfff;
    let len = ((addr + words * 4 - page) + 0xfff) & !0xfff;
    let base = unsafe {
        common::physmap(page, len, common::Prot::RW, common::MemoryType::DeviceMemory)
    }
    .unwrap_or_else(|err| {
        eprintln!("devmem: failed to map {page:#x}: {err}");
        exit(1)
    });
    ((base as usize + (addr - page)) as *mut u32, len)
}

fn main() {
    common::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [w, addr, value] if w == "-w" => {
            let (addr, value) = (hex(addr), hex(value));
            let (ptr, _) = map(addr, 1);
            unsafe {
                ptr.write_volatile(value as u32);
                println!("{addr:#010x}: {:#010x}", ptr.read_volatile());
            }
        }
        [addr] | [addr, _] => {
            let addr = hex(addr);
            let count = args.get(1).map_or(1, |c| hex(c)).max(1);
            let (ptr, _) = map(addr, count);
            for i in 0..count {
                if i % 4 == 0 {
                    if i != 0 {
                        println!();
                    }
                    print!("{:#010x}:", addr + i * 4);
                }
                print!(" {:08x}", unsafe { ptr.add(i).read_volatile() });
            }
            println!();
        }
        _ => {
            eprintln!("usage: devmem ADDR [COUNT_HEX] | devmem -w ADDR VALUE");
            exit(2)
        }
    }
}
