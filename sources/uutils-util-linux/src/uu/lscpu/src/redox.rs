// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Redox has no /proc/cpuinfo or /sys; its kernel describes the CPUs in
//! /scheme/sys/cpu ("Key: value" lines, plus one "CPU N: ..." line per CPU
//! on aarch64, where big.LITTLE parts mix core models).

use crate::{CpuInfo, CpuInfos};

struct Core {
    id: usize,
    vendor: String,
    model: String,
    stepping: Option<String>,
}

pub fn cpu_infos(contents: &str, arch: &str) -> CpuInfos {
    let mut count = 0usize;
    let mut vendor = None;
    let mut implementer = None;
    let mut model = None;
    let mut part_number = None;
    let mut flags = None;
    let mut max_mhz = None;
    let mut cores: Vec<Core> = Vec::new();

    for line in contents.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "CPUs" => count = value.parse().unwrap_or(0),
            "Vendor" => vendor = Some(value.to_string()),
            "Implementer" => implementer = Some(value.to_string()),
            "Model" => model = Some(value.to_string()),
            "Part Number" => part_number = Some(value.to_string()),
            "Features" => flags = Some(value.to_string()),
            "CPU Max MHz" => max_mhz = Some(value.to_string()),
            _ => {
                if let Some(id) = key.strip_prefix("CPU ").and_then(|n| n.parse().ok()) {
                    cores.push(parse_core(id, value));
                }
            }
        }
    }

    let vendor = vendor.or(implementer).unwrap_or_default();
    if cores.is_empty() {
        // One description for every CPU (x86, riscv64, older kernels).
        let model = part_number.or(model).unwrap_or_default();
        cores = (0..count)
            .map(|id| Core {
                id,
                vendor: vendor.clone(),
                model: model.clone(),
                stepping: None,
            })
            .collect();
    }
    let count = count.max(cores.len());

    let mut infos = CpuInfos::new();

    let mut arch_info = CpuInfo::new("Architecture", arch);
    let byte_order = if cfg!(target_endian = "little") {
        "Little Endian"
    } else {
        "Big Endian"
    };
    arch_info.add_child(CpuInfo::new("Byte Order", byte_order));
    infos.push(arch_info);

    let mut cpus_info = CpuInfo::new("CPU(s)", &count.to_string());
    let ids: Vec<usize> = cores.iter().map(|c| c.id).collect();
    cpus_info.add_child(CpuInfo::new("On-line CPU(s) list", &cpu_list(&ids)));
    infos.push(cpus_info);

    // Group cores by vendor, then by model, keeping first-seen order.
    let mut vendors: Vec<String> = Vec::new();
    for core in &cores {
        if !vendors.contains(&core.vendor) {
            vendors.push(core.vendor.clone());
        }
    }
    for v in vendors {
        let mut vendor_info = CpuInfo::new("Vendor ID", &v);
        let mut models: Vec<(&str, Option<&str>)> = Vec::new();
        for core in cores.iter().filter(|c| c.vendor == v) {
            let key = (core.model.as_str(), core.stepping.as_deref());
            if !models.contains(&key) {
                models.push(key);
            }
        }
        for (m, stepping) in models {
            let mut model_info = CpuInfo::new("Model name", m);
            let ids: Vec<usize> = cores
                .iter()
                .filter(|c| c.vendor == v && c.model == m && c.stepping.as_deref() == stepping)
                .map(|c| c.id)
                .collect();
            if let Some(stepping) = stepping {
                model_info.add_child(CpuInfo::new("Stepping", stepping));
            }
            model_info.add_child(CpuInfo::new("CPU(s)", &cpu_list(&ids)));
            if let Some(mhz) = &max_mhz {
                model_info.add_child(CpuInfo::new("CPU max MHz", mhz));
            }
            if let Some(flags) = &flags {
                model_info.add_child(CpuInfo::new("Flags", flags));
            }
            vendor_info.add_child(model_info);
        }
        infos.push(vendor_info);
    }

    infos
}

/// "Arm Cortex-A72 r0p2 (MIDR 0x410fd082)"
fn parse_core(id: usize, value: &str) -> Core {
    let desc = value.split(" (").next().unwrap_or(value).trim();
    let (desc, stepping) = match desc.rsplit_once(' ') {
        Some((rest, s)) if is_stepping(s) => (rest, Some(s.to_string())),
        _ => (desc, None),
    };
    let (vendor, model) = desc.split_once(' ').unwrap_or(("", desc));
    Core {
        id,
        vendor: vendor.to_string(),
        model: model.to_string(),
        stepping,
    }
}

fn is_stepping(s: &str) -> bool {
    s.strip_prefix('r')
        .and_then(|s| s.split_once('p'))
        .is_some_and(|(r, p)| {
            !r.is_empty()
                && !p.is_empty()
                && r.bytes().all(|b| b.is_ascii_digit())
                && p.bytes().all(|b| b.is_ascii_digit())
        })
}

/// [0, 1, 2, 3, 5] -> "0-3,5"
fn cpu_list(ids: &[usize]) -> String {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let start = ids[i];
        let mut end = start;
        while i + 1 < ids.len() && ids[i + 1] == end + 1 {
            i += 1;
            end = ids[i];
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        i += 1;
    }
    out.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RK3399: &str = "CPUs: 6
DT CPUs: 6 (5 PSCI secondaries)
MIDR_EL1: 0x410fd034
Implementer: Arm
Variant: 0x0
Architecture version: v8+ (feature registers)
Part Number: Cortex-A53
Revision: 0x4
Features: crc sha2 aes
Vendor: Arm
Model: 4x Cortex-A53 + 2x Cortex-A72
CPU 0: Arm Cortex-A53 r0p4 (MIDR 0x410fd034)
CPU 1: Arm Cortex-A53 r0p4 (MIDR 0x410fd034)
CPU 2: Arm Cortex-A53 r0p4 (MIDR 0x410fd034)
CPU 3: Arm Cortex-A53 r0p4 (MIDR 0x410fd034)
CPU 4: Arm Cortex-A72 r0p2 (MIDR 0x410fd082)
CPU 5: Arm Cortex-A72 r0p2 (MIDR 0x410fd082)
";

    #[test]
    fn big_little() {
        let infos = cpu_infos(RK3399, "aarch64");
        assert_eq!(infos.lscpu[1].data, "6");
        assert_eq!(infos.lscpu[1].children[0].data, "0-5");
        let vendor = &infos.lscpu[2];
        assert_eq!(vendor.data, "Arm");
        assert_eq!(vendor.children.len(), 2);
        assert_eq!(vendor.children[0].data, "Cortex-A53");
        assert_eq!(vendor.children[0].children[0].data, "r0p4");
        assert_eq!(vendor.children[0].children[1].data, "0-3");
        assert_eq!(vendor.children[1].data, "Cortex-A72");
        assert_eq!(vendor.children[1].children[1].data, "4-5");
        assert_eq!(vendor.children[1].children[2].data, "crc sha2 aes");
    }

    #[test]
    fn old_aarch64_kernel() {
        let old = RK3399.split("Vendor:").next().unwrap();
        let infos = cpu_infos(old, "aarch64");
        assert_eq!(infos.lscpu[2].data, "Arm");
        assert_eq!(infos.lscpu[2].children[0].data, "Cortex-A53");
        assert_eq!(infos.lscpu[2].children[0].children[0].data, "0-5");
    }

    #[test]
    fn x86() {
        let s = "CPUs: 4\nVendor: GenuineIntel\nModel: Intel(R) Core(TM) i5\nCPU Max MHz: 3400\nFeatures: fpu vme\n";
        let infos = cpu_infos(s, "x86_64");
        assert_eq!(infos.lscpu[2].data, "GenuineIntel");
        let m = &infos.lscpu[2].children[0];
        assert_eq!(m.data, "Intel(R) Core(TM) i5");
        assert_eq!(m.children[0].data, "0-3");
        assert_eq!(m.children[1].data, "3400");
    }

    #[test]
    fn lists() {
        assert_eq!(cpu_list(&[5, 0, 1, 2, 3]), "0-3,5");
        assert_eq!(cpu_list(&[]), "");
        assert!(is_stepping("r0p4"));
        assert!(!is_stepping("Cortex-A53"));
    }
}
