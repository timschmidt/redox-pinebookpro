//! Lock-free hang diagnostics for SMP bring-up.
//!
//! - Every CPU counts its own timer ticks.
//! - CoreSight external debug (EDPCSR) samples each core's PC without halting
//!   it, so a CPU stuck with interrupts masked can still be located.
//! - `report` writes straight to the UART registers, never taking a lock,
//!   because the stuck CPU may hold the console lock.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::dtb::{get_mmio_address, Fdt};

const MAX_CPUS: usize = 8;
static TICKS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static LAST_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static REPORTING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// RK3399 per-core CoreSight debug blocks (cpu_l0-3, cpu_b0-1), from Linux
/// rk3399.dtsi; firmware DTBs often omit these nodes.
const RK3399_DEBUG: [usize; 6] = [0xfe43_0000, 0xfe43_2000, 0xfe43_4000, 0xfe43_6000, 0xfe61_0000, 0xfe71_0000];

fn cntpct() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) v, options(nostack)) };
    v
}
static DEBUG_BASES: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
static DEBUG_COUNT: AtomicUsize = AtomicUsize::new(0);
static UART: AtomicUsize = AtomicUsize::new(0);
static PL011: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

const EDPCSR_LO: usize = 0x0a0;
const EDPCSR_HI: usize = 0x0ac;
const EDPRSR: usize = 0x314;
const EDLAR: usize = 0xfb0;

#[inline]
pub fn tick(cpu: usize) {
    if let Some(t) = TICKS.get(cpu) {
        t.fetch_add(1, Ordering::Relaxed);
        LAST_TICK[cpu].store(cntpct(), Ordering::Relaxed);
    }
}

/// Clear the OS lock and OS double lock on the calling CPU so external debug
/// (PC sampling) can observe it. Call once on every CPU.
pub fn os_unlock_current() {
    unsafe {
        core::arch::asm!(
            "msr osdlr_el1, xzr",
            "msr oslar_el1, xzr",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}

fn map(phys: usize, len: usize) -> usize {
    unsafe { crate::memory::map_device_memory(rmm::PhysicalAddress::new(phys), len) }.data()
}

pub unsafe fn init(fdt: &Fdt<'_>) {
    os_unlock_current();
    let mut n = 0;
    for node in fdt.all_compatible(&["arm,coresight-cpu-debug"]) {
        if n >= MAX_CPUS {
            break;
        }
        let Some(phys) = node
            .reg()
            .and_then(|iter| iter.iter::<usize, usize>().next())
            .and_then(|region| region.ok())
            .and_then(|region| get_mmio_address(fdt, &node, &region))
        else {
            continue;
        };
        let virt = map(phys, 0x1000);
        unsafe { write_volatile((virt + EDLAR) as *mut u32, 0xc5ac_ce55) };
        DEBUG_BASES[n].store(virt, Ordering::Relaxed);
        n += 1;
    }
    if n == 0 && fdt.root().compatible().all().any(|c| c == "rockchip,rk3399") {
        for phys in RK3399_DEBUG {
            let virt = map(phys, 0x1000);
            unsafe { write_volatile((virt + EDLAR) as *mut u32, 0xc5ac_ce55) };
            DEBUG_BASES[n].store(virt, Ordering::Relaxed);
            n += 1;
        }
    }
    DEBUG_COUNT.store(n, Ordering::Release);
    if fdt.root().compatible().all().any(|c| c == "rockchip,rk3399") {
        dump_rk3399_clocks();
    }
    if let Some((phys, size, _, _, compatible)) = crate::dtb::diag_uart_range(fdt)
        && let Some(node) = crate::dtb::diag_uart_node(fdt)
        && phys.data().is_multiple_of(4)
    {
        let property = |name| node.raw_property(name).and_then(|p| p.as_value::<u32>().ok());
        let pl011 = compatible.compatible_with("arm,pl011");
        let wide_16550 = (compatible.compatible_with("snps,dw-apb-uart")
            || compatible.compatible_with("ns16550a"))
            && property("reg-io-width") == Some(4)
            && property("reg-shift") == Some(2);
        let span = if pl011 { 0x1c } else { 0x18 };
        if (pl011 || wide_16550) && size >= span {
            PL011.store(pl011, Ordering::Relaxed);
            UART.store(map(phys.data(), span), Ordering::Release);
        }
    }
    info!("hang diagnostics: {} CoreSight debug interfaces", n);
}

/// Optional Pinebook Pro suspend progress indicator. The requester lights
/// red. Turn green on at resume entry and clear red after local GIC/timer
/// setup. Only a request on the matching board may use this register.
static PBP_GPIO0: AtomicUsize = AtomicUsize::new(0);
static RESUME_LED: AtomicUsize = AtomicUsize::new(0);

/// Called before parking, under the suspend exclusion flag. Keep the
/// mapping across cycles but never reuse a previous request's enable.
pub(crate) fn prepare_resume_led(enable: bool) -> bool {
    if !enable {
        RESUME_LED.store(0, Ordering::Relaxed);
        return true;
    }
    let mut reg = PBP_GPIO0.load(Ordering::Relaxed);
    if reg == 0 {
        let Some(Ok(dt)) = crate::dtb::global_dtb() else {
            return false;
        };
        let compatible = |name| dt.root().compatible().all().any(|c| c == name);
        if !compatible("pine64,pinebook-pro") || !compatible("rockchip,rk3399") {
            return false;
        }
        reg = map(0xff72_0000, 0x100);
        PBP_GPIO0.store(reg, Ordering::Relaxed);
    }
    RESUME_LED.store(reg, Ordering::Relaxed);
    true
}

pub(crate) fn resume_led(entering: bool) {
    let reg = RESUME_LED.load(Ordering::Relaxed) as *mut u32;
    if !reg.is_null() {
        unsafe {
            let value = read_volatile(reg);
            write_volatile(reg, if entering { value | (1 << 11) } else { value & !(1 << 2) });
        }
    }
}

fn putc(c: u8) {
    let base = UART.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    unsafe {
        // PL011 FR.TXFF is set when full. A 32-bit DesignWare/16550
        // exposes LSR.THRE at a different offset with opposite polarity.
        let (offset, ready) = if PL011.load(Ordering::Relaxed) {
            (0x18, 0)
        } else {
            (0x14, 1 << 5)
        };
        let status = (base + offset) as *const u32;
        for _ in 0..1_000_000 {
            if read_volatile(status) & (1 << 5) == ready {
                write_volatile(base as *mut u32, c as u32);
                break;
            }
            core::hint::spin_loop();
        }
    }
}

pub(crate) struct Raw;
impl core::fmt::Write for Raw {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        crate::plog::write(s.as_bytes());
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

/// Print per-CPU tick counts and PC samples, lock-free.
pub fn report(reason: &str) {
    use core::fmt::Write;
    if REPORTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut w = Raw;
    let me = crate::cpu_id().get();
    let now = cntpct();
    let freq: u64;
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nostack)) };
    let freq = freq.max(1);
    let _ = writeln!(w, "\n==== hang report ({}) from cpu {} ====", reason, me);
    let cpus = (crate::cpu_count() as usize).min(MAX_CPUS);
    for cpu in 0..cpus {
        let last = LAST_TICK[cpu].load(Ordering::Relaxed);
        let _ = write!(
            w,
            "cpu{} ticks={} last_tick_ago={}ms",
            cpu,
            TICKS[cpu].load(Ordering::Relaxed),
            now.saturating_sub(last) * 1000 / freq
        );
        if cpu < DEBUG_COUNT.load(Ordering::Acquire) {
            let base = DEBUG_BASES[cpu].load(Ordering::Relaxed);
            let prsr = unsafe { read_volatile((base + EDPRSR) as *const u32) };
            let _ = write!(w, " edprsr={:#x} pc:", prsr);
            for _ in 0..6 {
                let lo = unsafe { read_volatile((base + EDPCSR_LO) as *const u32) };
                let hi = unsafe { read_volatile((base + EDPCSR_HI) as *const u32) };
                let _ = write!(w, " {:x}", (u64::from(hi) << 32) | u64::from(lo));
                for _ in 0..20000 {
                    core::hint::spin_loop();
                }
            }
        }
        let _ = writeln!(w);
    }
    let _ = writeln!(w, "==== end hang report ====");
    REPORTING.store(false, Ordering::Release);
}

/// Log RK3399 clock gates and USB PHY state as left by firmware (read-only).
fn dump_rk3399_clocks() {
    let cru = map(0xff76_0000, 0x1000);
    let grf = map(0xff77_e000, 0x1000);
    let mut line = alloc::string::String::new();
    for i in 0..35usize {
        let v = unsafe { read_volatile((cru + 0x300 + i * 4) as *const u32) };
        line.push_str(&alloc::format!(" {:04x}", v & 0xffff));
    }
    info!("rk3399 CRU CLKGATE_CON0-34:{}", line);
    let mut line = alloc::string::String::new();
    for off in [0x450usize, 0x454, 0x458, 0x45c, 0x460, 0x464, 0x468, 0x46c] {
        let v = unsafe { read_volatile((grf + off) as *const u32) };
        line.push_str(&alloc::format!(" {:x}={:04x}", 0xe000 + off, v & 0xffff));
    }
    info!("rk3399 GRF usb2phy:{}", line);
}
