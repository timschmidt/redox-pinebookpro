//! lsusb: list the USB devices of every host controller scheme
//! (/scheme/usb.*), in the format of Linux's lsusb.
//!
//! Buses are the controllers in name order, numbered from 1. Devices are
//! numbered from 2 on each bus, in port order (1 is the root hub on Linux).
//! There is no usb.ids database: names come from the device's own strings.

use std::fs;
use std::process::ExitCode;

use xhcid_interface::{DevDesc, EndpDirection, EndpointTy};

struct Device {
    bus: usize,
    num: usize,
    controller: String,
    port: String,
    state: String,
    desc: Option<DevDesc>,
}

fn class_name(class: u8) -> &'static str {
    match class {
        0x00 => "(Defined at Interface level)",
        0x01 => "Audio",
        0x02 => "Communications",
        0x03 => "Human Interface Device",
        0x05 => "Physical Interface Device",
        0x06 => "Imaging",
        0x07 => "Printer",
        0x08 => "Mass Storage",
        0x09 => "Hub",
        0x0a => "CDC Data",
        0x0b => "Chip/SmartCard",
        0x0d => "Content Security",
        0x0e => "Video",
        0x0f => "Personal Healthcare",
        0x10 => "Audio/Video",
        0x11 => "Billboard",
        0x12 => "Type-C Bridge",
        0xdc => "Diagnostic",
        0xe0 => "Wireless",
        0xef => "Miscellaneous Device",
        0xfe => "Application Specific Interface",
        0xff => "Vendor Specific Class",
        _ => "",
    }
}

/// Sorts "port2" before "port10" and "port1.2" after "port1".
fn port_key(port: &str) -> Vec<u32> {
    port.trim_start_matches("port")
        .split('.')
        .map(|n| n.parse().unwrap_or(u32::MAX))
        .collect()
}

fn read_dir_names(path: &str) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(path) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

fn devices() -> Vec<Device> {
    let controllers: Vec<String> = read_dir_names("/scheme")
        .into_iter()
        .filter(|name| name.starts_with("usb."))
        .collect();
    let mut devices = Vec::new();
    for (bus_index, controller) in controllers.iter().enumerate() {
        let mut ports: Vec<String> = read_dir_names(&format!("/scheme/{}", controller))
            .into_iter()
            .filter(|name| name.starts_with("port"))
            .collect();
        ports.sort_by_key(|p| port_key(p));
        for (i, port) in ports.into_iter().enumerate() {
            let dir = format!("/scheme/{}/{}", controller, port);
            let desc = fs::read(format!("{}/descriptors", dir))
                .ok()
                .and_then(|json| serde_json::from_slice::<DevDesc>(&json).ok());
            let state = fs::read_to_string(format!("{}/state", dir))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            devices.push(Device {
                bus: bus_index + 1,
                num: i + 2,
                controller: controller.clone(),
                port: port.trim_start_matches("port").to_string(),
                state,
                desc,
            });
        }
    }
    devices
}

fn name(desc: &DevDesc) -> String {
    let parts: Vec<&str> = [&desc.manufacturer_str, &desc.product_str]
        .into_iter()
        .filter_map(|s| s.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    parts.join(" ")
}

fn bcd(v: u16) -> String {
    format!("{:x}.{:02x}", v >> 8, v & 0xff)
}

fn print_verbose(dev: &Device, desc: &DevDesc) {
    let opt = |s: &Option<String>| s.clone().unwrap_or_default();
    println!("Device Descriptor:");
    println!("  bcdUSB              {:>5}", bcd(desc.usb));
    println!(
        "  bDeviceClass        {:>5} {}",
        desc.class,
        class_name(desc.class)
    );
    println!("  bDeviceSubClass     {:>5}", desc.sub_class);
    println!("  bDeviceProtocol     {:>5}", desc.protocol);
    println!("  bMaxPacketSize0     {:>5}", desc.packet_size);
    println!("  idVendor           0x{:04x}", desc.vendor);
    println!("  idProduct          0x{:04x}", desc.product);
    println!("  bcdDevice           {:>5}", bcd(desc.release));
    println!("  iManufacturer       {}", opt(&desc.manufacturer_str));
    println!("  iProduct            {}", opt(&desc.product_str));
    println!("  iSerial             {}", opt(&desc.serial_str));
    println!("  bNumConfigurations  {:>5}", desc.config_descs.len());
    for conf in &desc.config_descs {
        println!("  Configuration Descriptor:");
        let mut numbers: Vec<u8> = conf.interface_descs.iter().map(|i| i.number).collect();
        numbers.dedup();
        println!("    bNumInterfaces      {:>5}", numbers.len());
        println!("    bConfigurationValue {:>5}", conf.configuration_value);
        println!("    iConfiguration      {}", opt(&conf.configuration));
        println!("    bmAttributes         0x{:02x}", conf.attributes);
        if conf.attributes & 0x40 != 0 {
            println!("      Self Powered");
        }
        if conf.attributes & 0x20 != 0 {
            println!("      Remote Wakeup");
        }
        // USB 3 counts max power in 8 mA units, earlier versions in 2 mA.
        let unit = if desc.usb >= 0x0300 { 8 } else { 2 };
        println!(
            "    MaxPower           {:>5}mA",
            conf.max_power as u32 * unit
        );
        for intf in &conf.interface_descs {
            println!("    Interface Descriptor:");
            println!("      bInterfaceNumber    {:>5}", intf.number);
            println!("      bAlternateSetting   {:>5}", intf.alternate_setting);
            println!("      bNumEndpoints       {:>5}", intf.endpoints.len());
            println!(
                "      bInterfaceClass     {:>5} {}",
                intf.class,
                class_name(intf.class)
            );
            println!("      bInterfaceSubClass  {:>5}", intf.sub_class);
            println!("      bInterfaceProtocol  {:>5}", intf.protocol);
            println!("      iInterface          {}", opt(&intf.interface_str));
            for ep in &intf.endpoints {
                let dir = match ep.direction() {
                    EndpDirection::In => "IN",
                    EndpDirection::Out => "OUT",
                    EndpDirection::Bidirectional => "",
                };
                let ty = match ep.ty() {
                    EndpointTy::Ctrl => "Control",
                    EndpointTy::Isoch => "Isochronous",
                    EndpointTy::Bulk => "Bulk",
                    EndpointTy::Interrupt => "Interrupt",
                };
                println!("      Endpoint Descriptor:");
                println!(
                    "        bEndpointAddress     0x{:02x}  EP {} {}",
                    ep.address,
                    ep.address & 0x0f,
                    dir
                );
                println!("        bmAttributes        {:>5}", ep.attributes);
                println!("          Transfer Type            {}", ty);
                println!("        wMaxPacketSize     0x{:04x}", ep.max_packet_size);
                println!("        bInterval           {:>5}", ep.interval);
            }
        }
    }
    println!("Device Status:     {}", dev.state);
}

fn usage() -> ExitCode {
    eprintln!("usage: lsusb [-v] [-t] [-s [bus]:[devnum]] [-d [vendor]:[product]]");
    ExitCode::from(1)
}

fn parse_hex_pair(s: &str) -> Option<(Option<u16>, Option<u16>)> {
    let (a, b) = s.split_once(':')?;
    let hex = |v: &str| -> Option<Option<u16>> {
        if v.is_empty() {
            Some(None)
        } else {
            u16::from_str_radix(v, 16).ok().map(Some)
        }
    };
    Some((hex(a)?, hex(b)?))
}

fn parse_dec_pair(s: &str) -> Option<(Option<usize>, Option<usize>)> {
    let (a, b) = s.split_once(':').unwrap_or(("", s));
    let dec = |v: &str| -> Option<Option<usize>> {
        if v.is_empty() {
            Some(None)
        } else {
            v.parse().ok().map(Some)
        }
    };
    Some((dec(a)?, dec(b)?))
}

fn main() -> ExitCode {
    let mut verbose = false;
    let mut tree = false;
    let mut id_filter = None;
    let mut dev_filter = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            "-t" | "--tree" => tree = true,
            "-d" => match args.next().as_deref().and_then(parse_hex_pair) {
                Some(f) => id_filter = Some(f),
                None => return usage(),
            },
            "-s" => match args.next().as_deref().and_then(parse_dec_pair) {
                Some(f) => dev_filter = Some(f),
                None => return usage(),
            },
            "-V" | "--version" => {
                println!("lsusb (Redox) {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                usage();
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }

    let devices = devices();

    if tree {
        let mut last_bus = 0;
        for dev in &devices {
            if dev.bus != last_bus {
                println!("/:  Bus {:03}.Port 1: Dev 1, {}", dev.bus, dev.controller);
                last_bus = dev.bus;
            }
            let depth = dev.port.matches('.').count() + 1;
            let indent = "    ".repeat(depth);
            match &dev.desc {
                Some(desc) => {
                    for conf in desc.config_descs.iter().take(1) {
                        for intf in conf
                            .interface_descs
                            .iter()
                            .filter(|intf| intf.alternate_setting == 0)
                        {
                            println!(
                                "{}|__ Port {}: Dev {}, If {}, Class={}, ID {:04x}:{:04x} {}",
                                indent,
                                dev.port,
                                dev.num,
                                intf.number,
                                class_name(intf.class),
                                desc.vendor,
                                desc.product,
                                name(desc)
                            );
                        }
                    }
                }
                None => println!("{}|__ Port {}: Dev {}", indent, dev.port, dev.num),
            }
        }
        return ExitCode::SUCCESS;
    }

    let mut found = false;
    for dev in &devices {
        if let Some((bus, num)) = dev_filter {
            if bus.is_some_and(|b| b != dev.bus) || num.is_some_and(|n| n != dev.num) {
                continue;
            }
        }
        if let Some((vendor, product)) = id_filter {
            let Some(desc) = &dev.desc else { continue };
            if vendor.is_some_and(|v| v != desc.vendor)
                || product.is_some_and(|p| p != desc.product)
            {
                continue;
            }
        }
        found = true;
        match &dev.desc {
            Some(desc) => {
                println!(
                    "Bus {:03} Device {:03}: ID {:04x}:{:04x} {}",
                    dev.bus,
                    dev.num,
                    desc.vendor,
                    desc.product,
                    name(desc)
                );
                if verbose {
                    println!("Controller:          {} port {}", dev.controller, dev.port);
                    print_verbose(dev, desc);
                    println!();
                }
            }
            None => println!(
                "Bus {:03} Device {:03}: ID ????:???? (port {}, no descriptors)",
                dev.bus, dev.num, dev.port
            ),
        }
    }
    if found || (id_filter.is_none() && dev_filter.is_none()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
