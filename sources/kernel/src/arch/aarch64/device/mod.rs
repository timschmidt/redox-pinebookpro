use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

pub mod cpu;
pub mod generic_timer;
pub mod hangdiag;
pub mod irqchip;
pub mod psci;
pub mod rtc;
pub mod serial;
pub mod watchdog;

use crate::dtb::{irqchip::IRQ_CHIP, Fdt};
use fdt::properties::PHandle;
use irqchip::ic_for_chip;

pub static ROOT_IC_IDX: AtomicUsize = AtomicUsize::new(0);
pub static ROOT_IC_IDX_IS_SET: AtomicUsize = AtomicUsize::new(0);

unsafe fn init_root_ic(fdt: &Fdt) {
    unsafe {
        let is_set = ROOT_IC_IDX_IS_SET.load(Ordering::Relaxed);
        if is_set != 0 {
            let ic_idx = ROOT_IC_IDX.load(Ordering::Relaxed);
            info!("Already selected {} as root ic", ic_idx);
            return;
        }

        let root_irqc_phandle = fdt
            .find_node("/")
            .unwrap()
            .raw_property("interrupt-parent")
            .unwrap()
            .as_value::<u32>()
            .unwrap();
        let ic_idx = IRQ_CHIP
            .phandle_to_ic_idx(PHandle::new(root_irqc_phandle))
            .unwrap();
        info!("select {} as root ic", ic_idx);
        ROOT_IC_IDX.store(ic_idx, Ordering::Release);
        ROOT_IC_IDX_IS_SET.store(1, Ordering::Release);
    }
}

pub unsafe fn init_devicetree(fdt: &Fdt) {
    unsafe {
        info!(
            "kernel entered {:.3} s after reset, now {:.3} s",
            crate::arch::start::secs_since_reset(
                crate::arch::start::KSTART_COUNTER.load(core::sync::atomic::Ordering::Relaxed)
            ),
            crate::arch::start::secs_since_reset(crate::arch::start::counter_now()),
        );
        info!("PSCI INIT");
        psci::init(fdt);
        info!("CPU TOPOLOGY INIT");
        cpu::init_topology(fdt);
        info!("IRQCHIP INIT");
        crate::dtb::irqchip::init(&fdt);
        init_root_ic(&fdt);
        info!("GIT INIT");
        generic_timer::init(fdt);
        info!("SERIAL INIT");
        serial::init(fdt);
        info!("RTC INIT");
        rtc::init(fdt);
        hangdiag::init(fdt);
        watchdog::init(fdt);
    }
}

pub struct ArchPercpuMisc {
    pub gic_target_mask: AtomicU8,
    pub gic_affinity: AtomicU64,
    pub gic_redistributor: AtomicUsize,
    /// MIDR_EL1 of this CPU (the RK3399 mixes Cortex-A53 and A72 cores).
    pub midr: AtomicU32,
}

impl ArchPercpuMisc {
    pub const fn default() -> Self {
        Self {
            gic_target_mask: AtomicU8::new(0),
            gic_affinity: AtomicU64::new(0),
            gic_redistributor: AtomicUsize::new(0),
            midr: AtomicU32::new(0),
        }
    }
}
