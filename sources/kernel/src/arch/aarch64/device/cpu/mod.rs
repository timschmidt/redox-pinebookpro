use core::fmt::{Result, Write};

use crate::{
    arch::device::cpu::registers::{control_regs, id_regs},
    dtb::Fdt,
};

pub(crate) mod boot;
pub mod registers;
mod topology;

bitfield::bitfield! {
    pub struct MachineId(u32);
    get_implementer, _: 31, 24;
    get_variant, _: 23, 20;
    get_architecture, _: 19, 16;
    get_part_number, _: 15, 4;
    get_revision, _: 3, 0;
}

enum ImplementerID {
    Unknown,
    Arm,
    Broadcom,
    Cavium,
    Digital,
    Fujitsu,
    Infineon,
    Motorola,
    Nvidia,
    AMCC,
    Qualcomm,
    Marvell,
    Intel,
    Ampere,
}

const IMPLEMENTERS: [&'static str; 14] = [
    "Unknown", "Arm", "Broadcom", "Cavium", "Digital", "Fujitsu", "Infineon", "Motorola", "Nvidia",
    "AMCC", "Qualcomm", "Marvell", "Intel", "Ampere",
];

enum ArchitectureID {
    Unknown,
    V4,
    V4T,
    V5,
    V5T,
    V5TE,
    V5TEJ,
    V6,
    FeatureRegisters,
}

const ARCHITECTURES: [&'static str; 9] = [
    "Unknown",
    "v4",
    "v4T",
    "v5",
    "v5T",
    "v5TE",
    "v5TEJ",
    "v6",
    "v8+ (feature registers)",
];

enum PartNumberID {
    Unknown,
    Thunder,
    Foundation,
    CortexA35,
    CortexA53,
    CortexA55,
    CortexA57,
    CortexA72,
    CortexA73,
    CortexA75,
}

const PART_NUMBERS: [&'static str; 10] = [
    "Unknown",
    "Thunder",
    "Foundation",
    "Cortex-A35",
    "Cortex-A53",
    "Cortex-A55",
    "Cortex-A57",
    "Cortex-A72",
    "Cortex-A73",
    "Cortex-A75",
];

struct CpuInfo {
    midr: u32,
    implementer: &'static str,
    variant: u32,
    architecture: &'static str,
    part_number: &'static str,
    revision: u32,
    aa64isar0: id_regs::AA64Isar0,
    aa64isar1: id_regs::AA64Isar1,
}

impl CpuInfo {
    fn new() -> CpuInfo {
        Self::from_midr(unsafe { control_regs::midr() })
    }

    fn from_midr(midr_raw: u32) -> CpuInfo {
        let midr = MachineId(midr_raw);

        let implementer = match midr.get_implementer() {
            0x41 => IMPLEMENTERS[ImplementerID::Arm as usize],
            0x42 => IMPLEMENTERS[ImplementerID::Broadcom as usize],
            0x43 => IMPLEMENTERS[ImplementerID::Cavium as usize],
            0x44 => IMPLEMENTERS[ImplementerID::Digital as usize],
            0x46 => IMPLEMENTERS[ImplementerID::Fujitsu as usize],
            0x49 => IMPLEMENTERS[ImplementerID::Infineon as usize],
            0x4d => IMPLEMENTERS[ImplementerID::Motorola as usize],
            0x4e => IMPLEMENTERS[ImplementerID::Nvidia as usize],
            0x50 => IMPLEMENTERS[ImplementerID::AMCC as usize],
            0x51 => IMPLEMENTERS[ImplementerID::Qualcomm as usize],
            0x56 => IMPLEMENTERS[ImplementerID::Marvell as usize],
            0x69 => IMPLEMENTERS[ImplementerID::Intel as usize],
            0xc0 => IMPLEMENTERS[ImplementerID::Ampere as usize],
            _ => IMPLEMENTERS[ImplementerID::Unknown as usize],
        };

        let variant = midr.get_variant();

        let architecture = match midr.get_architecture() {
            0b0001 => ARCHITECTURES[ArchitectureID::V4 as usize],
            0b0010 => ARCHITECTURES[ArchitectureID::V4T as usize],
            0b0011 => ARCHITECTURES[ArchitectureID::V5 as usize],
            0b0100 => ARCHITECTURES[ArchitectureID::V5T as usize],
            0b0101 => ARCHITECTURES[ArchitectureID::V5TE as usize],
            0b0110 => ARCHITECTURES[ArchitectureID::V5TEJ as usize],
            0b0111 => ARCHITECTURES[ArchitectureID::V6 as usize],
            // Arm reserves 0xf to mean that the architectural version is
            // described by the feature ID registers. On AArch64 this is the
            // normal ARMv8-or-later encoding, not an unknown architecture.
            0b1111 => ARCHITECTURES[ArchitectureID::FeatureRegisters as usize],
            _ => ARCHITECTURES[ArchitectureID::Unknown as usize],
        };

        let part_number = match midr.get_part_number() {
            0x0a1 => PART_NUMBERS[PartNumberID::Thunder as usize],
            0xd00 => PART_NUMBERS[PartNumberID::Foundation as usize],
            0xd04 => PART_NUMBERS[PartNumberID::CortexA35 as usize],
            0xd03 => PART_NUMBERS[PartNumberID::CortexA53 as usize],
            0xd05 => PART_NUMBERS[PartNumberID::CortexA55 as usize],
            0xd07 => PART_NUMBERS[PartNumberID::CortexA57 as usize],
            0xd08 => PART_NUMBERS[PartNumberID::CortexA72 as usize],
            0xd09 => PART_NUMBERS[PartNumberID::CortexA73 as usize],
            0xd0a => PART_NUMBERS[PartNumberID::CortexA75 as usize],
            _ => PART_NUMBERS[PartNumberID::Unknown as usize],
        };

        let revision = midr.get_revision();

        let aa64isar0 = id_regs::aa64isar0();
        let aa64isar1 = id_regs::aa64isar1();

        CpuInfo {
            midr: midr_raw,
            implementer,
            variant,
            architecture,
            part_number,
            revision,
            aa64isar0,
            aa64isar1,
        }
    }
}

/// The CPU features user code may use, as Linux's `AT_HWCAP` bits for
/// aarch64 (`HWCAP_FP` is bit 0 ... `HWCAP_SB` is bit 29), for
/// `getauxval(AT_HWCAP)`. User code cannot read the ID registers itself.
///
/// Features that need the kernel to enable them for EL0 (SVE, pointer
/// authentication) or to emulate something (`HWCAP_CPUID`, the timer event
/// stream) are not reported, as the kernel does neither.
pub fn hwcap() -> u64 {
    let isar0 = id_regs::aa64isar0();
    let isar1 = id_regs::aa64isar1();
    let pfr0 = id_regs::aa64pfr0();

    let mut caps = 0;
    let mut set = |bit: u32, present: bool| {
        if present {
            caps |= 1 << bit;
        }
    };
    // FP and AdvSIMD are 0xF when absent, 1 with half-precision support.
    set(0, pfr0.fp() != 0xf);
    set(1, pfr0.advsimd() != 0xf);
    set(3, isar0.aes() >= 1);
    set(4, isar0.aes() >= 2);
    set(5, isar0.sha1() >= 1);
    set(6, isar0.sha2() >= 1);
    set(7, isar0.crc32() >= 1);
    set(8, isar0.atomic() >= 2);
    set(9, pfr0.fp() == 1);
    set(10, pfr0.advsimd() == 1);
    set(12, isar0.rdm() >= 1);
    set(13, isar1.jscvt() >= 1);
    set(14, isar1.fcma() >= 1);
    set(15, isar1.lrcpc() >= 1);
    set(16, isar1.dpb() >= 1);
    set(17, isar0.sha3() >= 1);
    set(18, isar0.sm3() >= 1);
    set(19, isar0.sm4() >= 1);
    set(20, isar0.dp() >= 1);
    set(21, isar0.sha2() >= 2);
    set(23, isar0.fhm() >= 1);
    set(24, pfr0.dit() >= 1);
    set(26, isar1.lrcpc() >= 2);
    set(27, isar0.ts() >= 1);
    set(29, isar1.sb() >= 1);
    caps
}

pub fn cpu_info<W: Write>(w: &mut W) -> Result {
    let cpuinfo = CpuInfo::new();

    if let Some((source, described, psci_secondaries)) = topology::summary() {
        writeln!(
            w,
            "{} CPUs: {} ({} PSCI secondaries)",
            source.name(),
            described,
            psci_secondaries
        )?;
    }
    writeln!(w, "MIDR_EL1: 0x{:08x}", cpuinfo.midr)?;
    writeln!(w, "Implementer: {}", cpuinfo.implementer)?;
    writeln!(w, "Variant: 0x{:x}", cpuinfo.variant)?;
    writeln!(w, "Architecture version: {}", cpuinfo.architecture)?;
    writeln!(w, "Part Number: {}", cpuinfo.part_number)?;
    writeln!(w, "Revision: 0x{:x}", cpuinfo.revision)?;

    // Print detected CPU features.
    // Follow the naming convention estabilished by `std::arch::is_aarch64_feature_detected`.
    write!(w, "Features:")?;

    // ID_AA64ISAR0_EL1
    if cpuinfo.aa64isar0.has_feat_rng() {
        write!(w, " rand")?;
    }
    if cpuinfo.aa64isar0.has_feat_flagm() {
        write!(w, " flagm")?;
    }
    if cpuinfo.aa64isar0.has_feat_flagm2() {
        write!(w, " flagm2")?;
    }
    if cpuinfo.aa64isar0.has_feat_fhm() {
        write!(w, " fhm")?;
    }
    if cpuinfo.aa64isar0.has_feat_dotprod() {
        write!(w, " dotprod")?;
    }
    if cpuinfo.aa64isar0.has_feat_sm3() && cpuinfo.aa64isar0.has_feat_sm4() {
        write!(w, " sm4")?;
    }
    if cpuinfo.aa64isar0.has_feat_sha512() && cpuinfo.aa64isar0.has_feat_sha3() {
        write!(w, " sha3")?;
    }
    if cpuinfo.aa64isar0.has_feat_rdm() {
        write!(w, " rdm")?;
    }
    if cpuinfo.aa64isar0.has_feat_lse() {
        write!(w, " lse")?;
    }
    if cpuinfo.aa64isar0.has_feat_lse128() {
        write!(w, " lse128")?;
    }
    if cpuinfo.aa64isar0.has_feat_crc() {
        write!(w, " crc")?;
    }
    if cpuinfo.aa64isar0.has_feat_sha1() && cpuinfo.aa64isar0.has_feat_sha256() {
        write!(w, " sha2")?;
    }
    if cpuinfo.aa64isar0.has_feat_aes() && cpuinfo.aa64isar0.has_feat_pmull() {
        write!(w, " aes")?;
    }

    // ID_AA64ISAR1_EL1
    if cpuinfo.aa64isar1.has_feat_i8mm() {
        write!(w, " i8mm")?;
    }
    if cpuinfo.aa64isar1.has_feat_bf16() {
        write!(w, " bf16")?;
    }
    if cpuinfo.aa64isar1.has_feat_sb() {
        write!(w, " sb")?;
    }
    if cpuinfo.aa64isar1.has_feat_frintts() {
        write!(w, " frintts")?;
    }
    if cpuinfo.aa64isar1.gpi() != 0 || cpuinfo.aa64isar1.gpa() != 0 {
        write!(w, " pacg")?;
    }
    if cpuinfo.aa64isar1.has_feat_lrcpc() {
        write!(w, " rcpc")?;
    }
    if cpuinfo.aa64isar1.has_feat_lrcpc2() {
        write!(w, " rcpc2")?;
    }
    if cpuinfo.aa64isar1.has_feat_lrcpc3() {
        write!(w, " rcpc3")?;
    }
    if cpuinfo.aa64isar1.has_feat_fcma() {
        write!(w, " fcma")?;
    }
    if cpuinfo.aa64isar1.has_feat_jscvt() {
        write!(w, " jsconv")?;
    }
    if cpuinfo.aa64isar1.api() != 0 || cpuinfo.aa64isar1.apa() != 0 {
        write!(w, " paca")?;
    }
    if cpuinfo.aa64isar1.has_feat_dpb() {
        write!(w, " dpb")?;
    }
    if cpuinfo.aa64isar1.has_feat_dpb2() {
        write!(w, " dpb2")?;
    }

    writeln!(w)?;

    // Per-CPU models: big.LITTLE parts (RK3399: 4x Cortex-A53 + 2x
    // Cortex-A72) differ between cores, and the lines above describe only
    // the CPU that serves this read.
    let mut models: alloc::vec::Vec<&'static str> = alloc::vec::Vec::new();
    let mut cpus: alloc::vec::Vec<(u32, CpuInfo)> = alloc::vec::Vec::new();
    for block in crate::percpu::all_percpu_blocks() {
        let midr = block
            .misc_arch_info
            .midr
            .load(core::sync::atomic::Ordering::Relaxed);
        let info = if midr == 0 {
            CpuInfo::new()
        } else {
            CpuInfo::from_midr(midr)
        };
        if !models.contains(&info.part_number) {
            models.push(info.part_number);
        }
        cpus.push((block.cpu_id.get(), info));
    }
    writeln!(w, "Vendor: {}", cpuinfo.implementer)?;
    write!(w, "Model: ")?;
    for (i, model) in models.iter().enumerate() {
        let count = cpus.iter().filter(|(_, c)| c.part_number == *model).count();
        if i > 0 {
            write!(w, " + ")?;
        }
        write!(w, "{}x {}", count, model)?;
    }
    writeln!(w)?;
    for (id, info) in cpus.iter() {
        writeln!(
            w,
            "CPU {}: {} {} r{}p{} (MIDR 0x{:08x})",
            id, info.implementer, info.part_number, info.variant, info.revision, info.midr
        )?;
    }

    Ok(())
}

pub fn init_topology(fdt: &Fdt<'_>) {
    let Some(topology) = topology::init(fdt) else {
        return;
    };
    boot::prepare(topology);
}

pub(crate) fn init_topology_acpi(madt: &crate::acpi::madt::Madt) {
    let Some(topology) = topology::init_acpi(madt, super::psci::available()) else {
        return;
    };
    boot::prepare(topology);
}

pub fn start_secondaries(max_cpus: u32) {
    boot::start_secondaries(max_cpus);
}
