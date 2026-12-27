//! lspci: list PCI devices from pcid's read-only configuration space files
//! (/scheme/pci/SEGMENT--BUS--DEV.FN/config), in the format of pciutils.
//!
//! There is no pci.ids database: classes are named from the class codes,
//! vendors from a short table, devices by number. Unprivileged users see the
//! 64-byte header only (like Linux), so -v shows capabilities to root only.

use std::fs;
use std::process::ExitCode;

struct Function {
    segment: u16,
    bus: u8,
    dev: u8,
    func: u8,
    config: Vec<u8>,
}

impl Function {
    fn u8(&self, off: usize) -> u8 {
        self.config.get(off).copied().unwrap_or(0xff)
    }
    fn u16(&self, off: usize) -> u16 {
        u16::from_le_bytes([self.u8(off), self.u8(off + 1)])
    }
    fn u32(&self, off: usize) -> u32 {
        u32::from_le_bytes([
            self.u8(off),
            self.u8(off + 1),
            self.u8(off + 2),
            self.u8(off + 3),
        ])
    }
    fn vendor(&self) -> u16 {
        self.u16(0x00)
    }
    fn device(&self) -> u16 {
        self.u16(0x02)
    }
    fn class(&self) -> (u8, u8, u8) {
        (self.u8(0x0b), self.u8(0x0a), self.u8(0x09))
    }
    fn revision(&self) -> u8 {
        self.u8(0x08)
    }
    fn header_type(&self) -> u8 {
        self.u8(0x0e) & 0x7f
    }
    fn slot(&self, domain: bool) -> String {
        let s = format!("{:02x}:{:02x}.{}", self.bus, self.dev, self.func);
        if domain || self.segment != 0 {
            format!("{:04x}:{}", self.segment, s)
        } else {
            s
        }
    }
}

fn class_name(class: u8, subclass: u8, prog_if: u8) -> String {
    let name = match (class, subclass) {
        (0x00, 0x01) => "VGA compatible unclassified device",
        (0x00, _) => "Unclassified device",
        (0x01, 0x00) => "SCSI storage controller",
        (0x01, 0x01) => "IDE interface",
        (0x01, 0x04) => "RAID bus controller",
        (0x01, 0x06) => "SATA controller",
        (0x01, 0x07) => "Serial Attached SCSI controller",
        (0x01, 0x08) => "Non-Volatile memory controller",
        (0x01, _) => "Mass storage controller",
        (0x02, 0x00) => "Ethernet controller",
        (0x02, 0x80) => "Network controller",
        (0x02, _) => "Network controller",
        (0x03, 0x00) => "VGA compatible controller",
        (0x03, 0x02) => "3D controller",
        (0x03, _) => "Display controller",
        (0x04, 0x01) => "Multimedia audio controller",
        (0x04, 0x03) => "Audio device",
        (0x04, _) => "Multimedia controller",
        (0x05, _) => "Memory controller",
        (0x06, 0x00) => "Host bridge",
        (0x06, 0x01) => "ISA bridge",
        (0x06, 0x04) => "PCI bridge",
        (0x06, _) => "Bridge",
        (0x07, 0x00) => "Serial controller",
        (0x07, _) => "Communication controller",
        (0x08, _) => "System peripheral",
        (0x09, _) => "Input device controller",
        (0x0c, 0x03) => match prog_if {
            0x00 => "USB controller (UHCI)",
            0x10 => "USB controller (OHCI)",
            0x20 => "USB controller (EHCI)",
            0x30 => "USB controller (xHCI)",
            _ => "USB controller",
        },
        (0x0c, 0x05) => "SMBus",
        (0x0c, _) => "Serial bus controller",
        (0x0d, _) => "Wireless controller",
        (0x10, _) => "Encryption controller",
        (0x11, _) => "Signal processing controller",
        (0x12, _) => "Processing accelerators",
        _ => "",
    };
    if name.is_empty() {
        format!("Class {:02x}{:02x}", class, subclass)
    } else {
        name.to_string()
    }
}

fn vendor_name(vendor: u16) -> Option<&'static str> {
    Some(match vendor {
        0x1002 => "Advanced Micro Devices, Inc. [AMD/ATI]",
        0x1022 => "Advanced Micro Devices, Inc. [AMD]",
        0x10de => "NVIDIA Corporation",
        0x10ec => "Realtek Semiconductor Co., Ltd.",
        0x1179 => "Toshiba Corporation",
        0x126f => "Silicon Motion, Inc.",
        0x144d => "Samsung Electronics Co Ltd",
        0x14e4 => "Broadcom Inc. and subsidiaries",
        0x15b7 => "Sandisk Corp",
        0x168c => "Qualcomm Atheros",
        0x17cb => "Qualcomm Technologies, Inc",
        0x1987 => "Phison Electronics Corporation",
        0x1b21 => "ASMedia Technology Inc.",
        0x1b4b => "Marvell Technology Group Ltd.",
        0x1c5c => "SK hynix",
        0x1cc1 => "ADATA Technology Co., Ltd.",
        0x1d87 => "Rockchip Electronics Co., Ltd",
        0x1e0f => "KIOXIA Corporation",
        0x1e4b => "MAXIO Technology (Hangzhou) Ltd.",
        0x2646 => "Kingston Technology Company, Inc.",
        0x8086 => "Intel Corporation",
        0xc0a9 => "Micron/Crucial Technology",
        _ => return None,
    })
}

/// One-line description; devices are named by number (no database).
fn description(f: &Function, numeric: u8) -> String {
    let (class, subclass, prog_if) = f.class();
    let class = class_name(class, subclass, prog_if);
    let (c, s, _) = f.class();
    let ids = format!("{:04x}:{:04x}", f.vendor(), f.device());
    let mut out = match numeric {
        1 => format!("{:02x}{:02x}: {}", c, s, ids),
        2 => match vendor_name(f.vendor()) {
            Some(v) => format!("{} [{:02x}{:02x}]: {} Device [{}]", class, c, s, v, ids),
            None => format!("{} [{:02x}{:02x}]: Device [{}]", class, c, s, ids),
        },
        _ => match vendor_name(f.vendor()) {
            Some(v) => format!("{}: {} Device {:04x}", class, v, f.device()),
            None => format!("{}: Device {}", class, ids),
        },
    };
    if f.revision() != 0 {
        out.push_str(&format!(" (rev {:02x})", f.revision()));
    }
    if numeric == 2 && prog_if != 0 {
        out.push_str(&format!(" (prog-if {:02x})", prog_if));
    }
    out
}

fn link_speed(code: u32) -> &'static str {
    match code {
        1 => "2.5GT/s",
        2 => "5GT/s",
        3 => "8GT/s",
        4 => "16GT/s",
        5 => "32GT/s",
        6 => "64GT/s",
        _ => "unknown",
    }
}

fn print_verbose(f: &Function) {
    let sub_vendor = f.u16(0x2c);
    let sub_device = f.u16(0x2e);
    if f.header_type() == 0 && sub_vendor != 0 && sub_vendor != 0xffff {
        match vendor_name(sub_vendor) {
            Some(v) => println!("\tSubsystem: {} Device {:04x}", v, sub_device),
            None => println!("\tSubsystem: Device {:04x}:{:04x}", sub_vendor, sub_device),
        }
    }
    let command = f.u16(0x04);
    let flag = |bit: u16| if command & bit != 0 { '+' } else { '-' };
    println!(
        "\tControl: I/O{} Mem{} BusMaster{} DisINTx{}",
        flag(1),
        flag(2),
        flag(4),
        flag(1 << 10)
    );
    let pin = f.u8(0x3d);
    if pin != 0 && pin <= 4 {
        println!("\tInterrupt: pin {}", (b'A' + pin - 1) as char);
    }

    let bar_count = match f.header_type() {
        0 => 6,
        1 => 2,
        _ => 0,
    };
    let mut i = 0;
    while i < bar_count {
        let off = 0x10 + i * 4;
        let low = f.u32(off);
        if low == 0 {
            i += 1;
            continue;
        }
        if low & 1 != 0 {
            println!("\tRegion {}: I/O ports at {:x}", i, low & !3);
            i += 1;
            continue;
        }
        let is64 = (low >> 1) & 3 == 2;
        let prefetch = low & 8 != 0;
        let mut addr = u64::from(low & !0xf);
        if is64 {
            addr |= u64::from(f.u32(off + 4)) << 32;
        }
        println!(
            "\tRegion {}: Memory at {:x} ({}-bit, {}prefetchable)",
            i,
            addr,
            if is64 { 64 } else { 32 },
            if prefetch { "" } else { "non-" }
        );
        i += if is64 { 2 } else { 1 };
    }
    if f.header_type() == 1 {
        println!(
            "\tBus: primary={:02x}, secondary={:02x}, subordinate={:02x}",
            f.u8(0x18),
            f.u8(0x19),
            f.u8(0x1a)
        );
    }

    if f.config.len() <= 64 {
        println!("\tCapabilities: <access denied>");
        return;
    }
    // Capabilities list present (status bit 4).
    if f.u16(0x06) & 0x10 == 0 {
        return;
    }
    let mut ptr = usize::from(f.u8(0x34) & !3);
    let mut seen = 0;
    while ptr >= 0x40 && ptr < f.config.len() && seen < 48 {
        seen += 1;
        let id = f.u8(ptr);
        let next = usize::from(f.u8(ptr + 1) & !3);
        match id {
            0x01 => println!(
                "\tCapabilities: [{:02x}] Power Management version {}",
                ptr,
                f.u16(ptr + 2) & 7
            ),
            0x05 => {
                let ctrl = f.u16(ptr + 2);
                println!(
                    "\tCapabilities: [{:02x}] MSI: Enable{} Count={}/{} 64bit{}",
                    ptr,
                    if ctrl & 1 != 0 { '+' } else { '-' },
                    1 << ((ctrl >> 4) & 7),
                    1 << ((ctrl >> 1) & 7),
                    if ctrl & 0x80 != 0 { '+' } else { '-' }
                );
            }
            0x09 => println!("\tCapabilities: [{:02x}] Vendor Specific Information", ptr),
            0x10 => {
                let caps = f.u16(ptr + 2);
                let kind = match (caps >> 4) & 0xf {
                    0 => "Endpoint",
                    1 => "Legacy Endpoint",
                    4 => "Root Port",
                    5 => "Upstream Port",
                    6 => "Downstream Port",
                    7 => "PCI-Express to PCI/PCI-X Bridge",
                    9 => "Root Complex Integrated Endpoint",
                    _ => "Unknown type",
                };
                println!(
                    "\tCapabilities: [{:02x}] Express (v{}) {}",
                    ptr,
                    caps & 0xf,
                    kind
                );
                let lnkcap = f.u32(ptr + 0x0c);
                let lnksta = u32::from(f.u16(ptr + 0x12));
                println!(
                    "\t\tLnkCap:\tSpeed {}, Width x{}",
                    link_speed(lnkcap & 0xf),
                    (lnkcap >> 4) & 0x3f
                );
                println!(
                    "\t\tLnkSta:\tSpeed {}, Width x{}",
                    link_speed(lnksta & 0xf),
                    (lnksta >> 4) & 0x3f
                );
            }
            0x11 => {
                let ctrl = f.u16(ptr + 2);
                println!(
                    "\tCapabilities: [{:02x}] MSI-X: Enable{} Count={}",
                    ptr,
                    if ctrl & 0x8000 != 0 { '+' } else { '-' },
                    (ctrl & 0x7ff) + 1
                );
            }
            0x12 => println!("\tCapabilities: [{:02x}] SATA HBA", ptr),
            0x13 => println!("\tCapabilities: [{:02x}] PCI Advanced Features", ptr),
            other => println!("\tCapabilities: [{:02x}] Capability {:02x}", ptr, other),
        }
        if next == 0 || next == ptr {
            break;
        }
        ptr = next;
    }
}

fn hex_dump(f: &Function, len: usize) {
    for (row, chunk) in f.config.chunks(16).take(len / 16).enumerate() {
        let bytes: Vec<String> = chunk.iter().map(|b| format!("{:02x}", b)).collect();
        println!("{:02x}: {}", row * 16, bytes.join(" "));
    }
}

/// Parses "SEGMENT--BUS--DEV.FN" (pcid's directory names).
fn parse_name(name: &str) -> Option<(u16, u8, u8, u8)> {
    let mut parts = name.split("--");
    let segment = u16::from_str_radix(parts.next()?, 16).ok()?;
    let bus = u8::from_str_radix(parts.next()?, 16).ok()?;
    let (dev, func) = parts.next()?.split_once('.')?;
    Some((
        segment,
        bus,
        u8::from_str_radix(dev, 16).ok()?,
        u8::from_str_radix(func, 16).ok()?,
    ))
}

/// -s [[[[domain]:]bus]:][slot][.[func]]
fn slot_matches(filter: &str, f: &Function) -> bool {
    let (rest, func) = match filter.rsplit_once('.') {
        Some((r, fun)) => (r, Some(fun)),
        None => (filter, None),
    };
    let mut fields: Vec<&str> = rest.split(':').collect();
    let slot = fields.pop().unwrap_or("");
    let bus = fields.pop();
    let domain = fields.pop();
    let check = |field: Option<&str>, value: u32| -> bool {
        match field {
            None | Some("") | Some("*") => true,
            Some(s) => u32::from_str_radix(s, 16).ok() == Some(value),
        }
    };
    check(domain, f.segment.into())
        && check(bus, f.bus.into())
        && check(Some(slot), f.dev.into())
        && check(func, f.func.into())
}

/// -d [vendor]:[device][:class]
fn id_matches(filter: &str, f: &Function) -> bool {
    let mut fields = filter.split(':');
    let check = |field: Option<&str>, value: u16| -> bool {
        match field {
            None | Some("") | Some("*") => true,
            Some(s) => u16::from_str_radix(s, 16).ok() == Some(value),
        }
    };
    let (c, s, _) = f.class();
    check(fields.next(), f.vendor())
        && check(fields.next(), f.device())
        && check(fields.next(), u16::from(c) << 8 | u16::from(s))
}

fn usage() -> ExitCode {
    eprintln!("usage: lspci [-n|-nn] [-v] [-x|-xxx] [-D] [-s [[domain:]bus:][slot][.func]] [-d [vendor]:[device][:class]]");
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let mut numeric = 0u8;
    let mut verbose = false;
    let mut hex = 0usize;
    let mut domain = false;
    let mut slot_filter = None;
    let mut id_filter = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" => match args.next() {
                Some(v) => slot_filter = Some(v),
                None => return usage(),
            },
            "-d" => match args.next() {
                Some(v) => id_filter = Some(v),
                None => return usage(),
            },
            "--version" => {
                println!("lspci (Redox) {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                usage();
                return ExitCode::SUCCESS;
            }
            a if a.starts_with('-') && a.len() > 1 => {
                for c in a[1..].chars() {
                    match c {
                        'n' => numeric += 1,
                        'v' => verbose = true,
                        'x' => hex += 1,
                        'D' => domain = true,
                        'k' | 'm' => {}
                        _ => return usage(),
                    }
                }
            }
            _ => return usage(),
        }
    }

    let mut names: Vec<(u16, u8, u8, u8)> = match fs::read_dir("/scheme/pci") {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|name| parse_name(&name))
            .collect(),
        Err(err) => {
            eprintln!("lspci: /scheme/pci: {}", err);
            return ExitCode::from(1);
        }
    };
    names.sort();

    for (segment, bus, dev, func) in names {
        let path = format!(
            "/scheme/pci/{:04x}--{:02x}--{:02x}.{}/config",
            segment, bus, dev, func
        );
        let config = match fs::read(&path) {
            Ok(c) if c.len() >= 64 => c,
            Ok(_) => continue,
            Err(err) => {
                eprintln!("lspci: {}: {}", path, err);
                continue;
            }
        };
        let f = Function {
            segment,
            bus,
            dev,
            func,
            config,
        };
        if slot_filter.as_deref().is_some_and(|s| !slot_matches(s, &f))
            || id_filter.as_deref().is_some_and(|d| !id_matches(d, &f))
        {
            continue;
        }
        println!("{} {}", f.slot(domain), description(&f, numeric.min(2)));
        if verbose {
            print_verbose(&f);
        }
        if hex > 0 {
            hex_dump(&f, if hex >= 3 { 256 } else { 64 });
        }
        if verbose || hex > 0 {
            println!();
        }
    }
    ExitCode::SUCCESS
}
