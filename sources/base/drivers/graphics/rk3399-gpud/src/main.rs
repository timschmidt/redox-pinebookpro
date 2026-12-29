//! `rk3399-gpud`: bring-up of the RK3399's Mali-T860 MP4 GPU (Midgard).
//!
//! This is the first step towards GPU acceleration: it finds the GPU in the
//! device tree, sets its clock, resets it, powers its L2 cache, tiler and
//! shader cores, programs an address space and runs hardware jobs.
//!
//! `rk3399-gpud --selftest` prints the GPU's identity and runs a chain of
//! two Write Value jobs (one writes zero, one the GPU cycle counter) into a
//! DMA buffer, which checks clocks, power, the MMU and the job manager end
//! to end. Afterwards the cores are powered down again.
//!
//! `rk3399-gpud --serve` (run at boot) parks the GPU, then serves
//! `/scheme/mali/render`, a Panfrost-compatible DRM render node for Mesa
//! (see `drm.rs`); the GPU is powered while a client has it open.
//!
//! `rk3399-gpud --park` powers the GPU down completely: cores
//! off, bus idled, power domain off, clocks gated, as Linux does while the
//! GPU is unused. `--selftest` powers it up again first; `--status` shows
//! the domain state.
//!
//! References: Linux drivers/gpu/drm/panfrost, drivers/clk/rockchip/
//! clk-rk3399.c (aclk_gpu_pre: CLKSEL_CON13 [7:5] parent ppll/cpll/gpll/
//! npll/upll, [4:0] divider; gates CLKGATE_CON13 bit 0, CLKGATE_CON30 bit 8),
//! drivers/pmdomain/rockchip/pm-domains.c (PD_GPU: PMU power and status bit
//! 15, bus idle request bit 0), Mesa src/panfrost/genxml/v5.xml.

mod client;
mod drm;
mod hw;
mod mali;
mod mem;
mod render;

use common::resume::{DeviceAccess, DevicePower};

use std::process;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::hw::{hiword_update, Mmio};
use crate::mali::Mali;

type DtParser<'a> = (fdt::parsing::unaligned::UnalignedParser<'a>, fdt::parsing::Panic);
type Fdt<'a> = fdt::Fdt<'a, DtParser<'a>>;
type DtNode<'a> = fdt::nodes::Node<'a, DtParser<'a>>;

const CRU_BASE: usize = 0xff76_0000;
const CRU_CPLL_CON0: usize = 0x60;
const CRU_CLKSEL_CON13: usize = 0x100 + 4 * 13;
const CRU_CLKGATE_CON13: usize = 0x300 + 4 * 13;
const CRU_CLKGATE_CON30: usize = 0x300 + 4 * 30;
const PMU_BASE: usize = 0xff31_0000;
const PMU_PWRDN_ST: usize = 0x18;
const PMU_BUS_IDLE_ST: usize = 0x64;
const PMU_PWRDN_CON: usize = 0x14;
const PMU_BUS_IDLE_REQ: usize = 0x60;
const PMU_BUS_IDLE_ACK: usize = 0x68;
const PD_GPU_PWR_BIT: u32 = 15;
const PD_GPU_STATUS_BIT: u32 = 15;
const PD_GPU_IDLE_BIT: u32 = 0;
/// The GPU's NoC QoS registers (priority, mode, bandwidth, saturation,
/// ext control), lost while the domain is off; Linux saves and restores them.
const QOS_GPU_BASE: usize = 0xffae_0000;
const QOS_REGS: [usize; 5] = [0x08, 0x0c, 0x10, 0x14, 0x18];
/// GPU clock for bring-up: at most this, from CPLL. The lowest operating
/// point in the device tree is 200 MHz at 0.8 V, so this is safe at any
/// supply voltage the regulator boots with.
const GPU_CLOCK_MAX_HZ: u64 = 200_000_000;

fn prop_u32s(node: &DtNode<'_>, name: &str) -> Vec<u32> {
    node.raw_property(name)
        .map(|p| p.value.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect())
        .unwrap_or_default()
}

fn compatibles<'a>(node: &DtNode<'a>) -> Vec<&'a str> {
    node.raw_property("compatible")
        .map(|p| p.value.split(|&b| b == 0).filter(|s| !s.is_empty()).filter_map(|s| std::str::from_utf8(s).ok()).collect())
        .unwrap_or_default()
}

fn is_okay(node: &DtNode<'_>) -> bool {
    match node.raw_property("status") {
        None => true,
        Some(p) => {
            let s = p.value.split(|&b| b == 0).next().unwrap_or(&[]);
            s == b"okay" || s == b"ok"
        }
    }
}

/// Base and size of the `arm,mali-t860` node.
fn find_gpu() -> Result<(usize, usize), String> {
    static FOUND: OnceLock<(usize, usize)> = OnceLock::new();
    if let Some(&found) = FOUND.get() {
        return Ok(found);
    }
    let found = find_gpu_in_dt()?;
    Ok(*FOUND.get_or_init(|| found))
}

fn find_gpu_in_dt() -> Result<(usize, usize), String> {
    let dtb = std::fs::read("/scheme/kernel.dtb").map_err(|err| format!("no device tree: {err}"))?;
    let fdt = Fdt::new_unaligned(&dtb).map_err(|err| format!("bad device tree: {err:?}"))?;
    for (_depth, node) in fdt.all_nodes() {
        if !compatibles(&node).contains(&"arm,mali-t860") || !is_okay(&node) {
            continue;
        }
        let reg = prop_u32s(&node, "reg");
        if reg.len() >= 4 {
            let base = ((u64::from(reg[0]) << 32) | u64::from(reg[1])) as usize;
            let size = ((u64::from(reg[2]) << 32) | u64::from(reg[3])) as usize;
            return Ok((base, size));
        }
    }
    Err("no Mali-T860 in the device tree".into())
}

fn pll_hz(cru: &Mmio, con0: usize) -> u64 {
    let fbdiv = u64::from(cru.r32(con0) & 0xfff);
    let con1 = cru.r32(con0 + 4);
    let refdiv = u64::from(con1 & 0x3f).max(1);
    let post1 = u64::from((con1 >> 8) & 7).max(1);
    let post2 = u64::from((con1 >> 12) & 7).max(1);
    24_000_000 * fbdiv / refdiv / post1 / post2
}

fn wait_bits(pmu: &Mmio, off: usize, mask: u32, want: u32) -> bool {
    // Linux allows 10 ms. A sleep can overrun that on a busy system, so
    // allow more and always look at the register once after the deadline
    // (a domain that was up in time was reported as failed otherwise).
    let start = std::time::Instant::now();
    loop {
        let timed_out = start.elapsed() >= Duration::from_millis(100);
        if pmu.r32(off) & mask == want {
            return true;
        }
        if timed_out {
            return false;
        }
        std::thread::sleep(Duration::from_micros(20));
    }
}

/// Whether the GPU power domain is on and its bus not idled.
fn gpu_domain_on(pmu: &Mmio) -> bool {
    pmu.r32(PMU_PWRDN_ST) & (1 << PD_GPU_STATUS_BIT) == 0 && pmu.r32(PMU_BUS_IDLE_ST) & (1 << PD_GPU_IDLE_BIT) == 0
}

/// QoS registers saved while the domain is off: in memory for the daemon
/// (null namespace), in a file between `--park` and `--selftest` runs.
static QOS_SAVED: Mutex<Option<Vec<u8>>> = Mutex::new(None);
const QOS_FILE: &str = "/tmp/rk3399-gpud.qos";

/// Switches the GPU power domain like Linux's rockchip_pd_power: clocks
/// running throughout; off = save QoS, idle the bus, power down; on =
/// power up, release the bus, restore QoS. Gates the GPU clocks while off.
fn set_gpu_domain(on: bool) -> Result<(), String> {
    let pmu = Mmio::map(PMU_BASE, 0x100, true)?;
    let cru = Mmio::map(CRU_BASE, 0x1000, true)?;
    let qos = Mmio::map(QOS_GPU_BASE, 0x20, true)?;
    if gpu_domain_on(&pmu) == on {
        return Ok(());
    }
    let idle = 1u32 << PD_GPU_IDLE_BIT;
    let pwr = 1u32 << PD_GPU_PWR_BIT;
    let status = 1u32 << PD_GPU_STATUS_BIT;
    // Clocks on for the transition.
    cru.w32(CRU_CLKGATE_CON13, hiword_update(0, 1, 0));
    cru.w32(CRU_CLKGATE_CON30, hiword_update(0, 1, 8));
    if on {
        pmu.w32(PMU_PWRDN_CON, pmu.r32(PMU_PWRDN_CON) & !pwr);
        if !wait_bits(&pmu, PMU_PWRDN_ST, status, 0) {
            return Err("the GPU domain did not power up".into());
        }
        pmu.w32(PMU_BUS_IDLE_REQ, pmu.r32(PMU_BUS_IDLE_REQ) & !idle);
        if !wait_bits(&pmu, PMU_BUS_IDLE_ACK, idle, 0) || !wait_bits(&pmu, PMU_BUS_IDLE_ST, idle, 0) {
            return Err("the GPU bus did not leave idle".into());
        }
        let saved = QOS_SAVED.lock().unwrap().clone().or_else(|| std::fs::read(QOS_FILE).ok());
        if let Some(saved) = saved {
            for (reg, v) in QOS_REGS.iter().zip(saved.chunks_exact(4)) {
                qos.w32(*reg, u32::from_le_bytes([v[0], v[1], v[2], v[3]]));
            }
        }
    } else {
        let saved: Vec<u8> = QOS_REGS.iter().flat_map(|&r| qos.r32(r).to_le_bytes()).collect();
        let _ = std::fs::write(QOS_FILE, &saved);
        *QOS_SAVED.lock().unwrap() = Some(saved);
        pmu.w32(PMU_BUS_IDLE_REQ, pmu.r32(PMU_BUS_IDLE_REQ) | idle);
        if !wait_bits(&pmu, PMU_BUS_IDLE_ACK, idle, idle) || !wait_bits(&pmu, PMU_BUS_IDLE_ST, idle, idle) {
            return Err("the GPU bus did not go idle".into());
        }
        pmu.w32(PMU_PWRDN_CON, pmu.r32(PMU_PWRDN_CON) | pwr);
        if !wait_bits(&pmu, PMU_PWRDN_ST, status, status) {
            return Err("the GPU domain did not power down".into());
        }
        cru.w32(CRU_CLKGATE_CON30, hiword_update(1, 1, 8));
        cru.w32(CRU_CLKGATE_CON13, hiword_update(1, 1, 0));
    }
    Ok(())
}

/// Powers the GPU domain if needed, opens the clock gates and sets
/// aclk_gpu from CPLL. Returns the GPU clock in Hz.
fn setup_clock_and_power() -> Result<u64, String> {
    set_gpu_domain(true)?;
    let pmu = Mmio::map(PMU_BASE, 0x100, false)?;
    if !gpu_domain_on(&pmu) {
        return Err("the GPU power domain is off".into());
    }
    let cru = Mmio::map(CRU_BASE, 0x1000, true)?;
    let cpll = pll_hz(&cru, CRU_CPLL_CON0);
    let div = cpll.div_ceil(GPU_CLOCK_MAX_HZ).clamp(1, 32);
    // Parent 1 = CPLL; then open aclk_gpu_pre and aclk_gpu.
    cru.w32(CRU_CLKSEL_CON13, hiword_update(1, 7, 5) | hiword_update((div - 1) as u32, 0x1f, 0));
    cru.w32(CRU_CLKGATE_CON13, hiword_update(0, 1, 0));
    cru.w32(CRU_CLKGATE_CON30, hiword_update(0, 1, 8));
    Ok(cpll / div)
}

/// Powers the domain, sets the clock and resets the GPU (cores still off).
fn open_gpu() -> Result<Mali, String> {
    let (base, size) = find_gpu()?;
    setup_clock_and_power()?;
    let mut gpu = Mali::new(Mmio::map(base, size.min(0x4000), true)?);
    gpu.reset()?;
    Ok(gpu)
}

/// Cores off, bus idled, domain off, clocks gated.
fn park() -> Result<(), String> {
    let gpu = open_gpu()?;
    gpu.power_off();
    drop(gpu);
    set_gpu_domain(false)
}

/// `ready` tells init the scheme exists (`--serve`), or does nothing
/// (`--serve-fg [trace]`, for starting it by hand; `trace` prints every
/// request).
fn serve(ready: impl FnOnce(), trace: bool) -> ! {
    use redox_scheme::scheme::register_sync_scheme;
    use redox_scheme::Socket;

    common::setup_logging("graphics", "gpu", "rk3399-gpud", common::output_level(), common::file_level());
    if let Err(err) = find_gpu() {
        log::info!("rk3399-gpud: {err}, exiting");
        ready();
        process::exit(0);
    }
    let power = DevicePower::open().unwrap_or_else(|err| {
        log::error!("rk3399-gpud: cannot monitor suspend: {err}");
        process::exit(1)
    });
    let access = power.acquire().unwrap_or_else(|err| {
        log::error!("rk3399-gpud: cannot acquire GPU: {err}");
        process::exit(1)
    });
    if trace {
        step("parking");
    }
    if let Err(err) = park() {
        log::error!("rk3399-gpud: cannot power the GPU down: {err}");
    }
    drop(access);
    let mut scheme = drm::RenderScheme::new(power);
    scheme.trace = trace;
    let socket = Socket::create().unwrap_or_else(|err| {
        log::error!("rk3399-gpud: failed to create scheme socket: {err}");
        process::exit(1)
    });
    if let Err(err) = register_sync_scheme(&socket, "mali", &mut scheme) {
        log::error!("rk3399-gpud: failed to register the mali scheme: {err}");
        process::exit(1);
    }
    log::info!("rk3399-gpud: GPU parked, serving /scheme/mali/render");
    ready();
    if let Err(err) = libredox::call::setrens(0, 0) {
        log::warn!("rk3399-gpud: cannot enter the null namespace: {err}");
    }
    let Err(err) = scheme_utils::Blocking::new(&socket, 1).process_requests_blocking(scheme);
    log::error!("rk3399-gpud: scheme error: {err}");
    process::exit(1);
}

pub(crate) fn step(msg: &str) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let t = START.get_or_init(std::time::Instant::now).elapsed();
    eprintln!("gpud: [{:7.3}] {msg}", t.as_secs_f64());
}

fn selftest(which: &str) -> Result<(), String> {
    step("start");
    let (base, size) = find_gpu()?;
    let hz = setup_clock_and_power()?;
    let mut gpu = Mali::new(Mmio::map(base, size.min(0x4000), true)?);
    println!("GPU at {base:#x}, clock {} MHz", hz / 1_000_000);
    gpu.reset()?;
    println!("{}", gpu.features.name());
    gpu.power_on()?;
    println!("L2, tiler and {} shader cores powered", gpu.features.shader_present.count_ones());
    gpu.start_cycle_counter();

    let res = match which {
        "write" => write_value_test(&gpu),
        "clear" => clear_test(&gpu),
        "info" => Ok(()),
        _ => write_value_test(&gpu).and_then(|()| clear_test(&gpu)),
    };
    if res.is_err() {
        // Nothing may still be running when the buffers are freed.
        step("error: resetting the GPU");
        if let Err(err) = gpu.reset() {
            step(&format!("reset after error: {err}"));
        }
    }
    gpu.power_off();
    res
}

/// A physically contiguous DMA buffer of `N` pages, mapped at GPU address =
/// physical address in a fresh page table on address space 0.
struct GpuBuffer<const N: usize> {
    buf: common::dma::Dma<[[u32; 1024]; N]>,
    _tables: common::dma::Dma<[u64; 2048]>,
}

impl<const N: usize> GpuBuffer<N> {
    fn new(gpu: &Mali) -> Result<Self, String> {
        let buf = unsafe { common::dma::Dma::<[[u32; 1024]; N]>::zeroed().map_err(|e| format!("DMA buffer: {e}"))?.assume_init() };
        let tables = unsafe { common::dma::Dma::<[u64; 2048]>::zeroed().map_err(|e| format!("page table: {e}"))?.assume_init() };
        let mut pt = mali::SmallPageTable { entries: unsafe { &mut *tables.virt() }, phys: tables.physical() as u64, region: None };
        let phys = buf.physical() as u64;
        for page in 0..N as u64 {
            pt.map(phys + 4096 * page, phys + 4096 * page)?;
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        gpu.set_address_space(0, pt.transtab(), mali::MALI_LPAE_MEMATTR)?;
        Ok(Self { buf, _tables: tables })
    }

    fn gpu(&self, word: usize) -> u64 {
        self.buf.physical() as u64 + 4 * word as u64
    }

    fn words(&self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.buf.virt() as *mut u32, N * 1024) }
    }

    fn read(&self, word: usize) -> u32 {
        unsafe { std::ptr::read_volatile((self.buf.virt() as *const u32).add(word)) }
    }
}

/// Two chained Write Value jobs: one writes zero, one the cycle counter.
fn write_value_test(gpu: &Mali) -> Result<(), String> {
    step("write value: allocating");
    let b = GpuBuffer::<1>::new(gpu)?;
    let words = b.words();
    const T_ZERO: usize = 128; // word index (byte 512)
    const T_CYCLES: usize = 132; // byte 528
    words[T_ZERO..T_ZERO + 2].fill(0xdead_beef);
    words[T_CYCLES..T_CYCLES + 2].fill(0xdead_beef);
    mali::write_value_job(&mut words[0..16], 1, b.gpu(16), b.gpu(T_ZERO), mali::WRITE_VALUE_ZERO);
    mali::write_value_job(&mut words[16..32], 2, 0, b.gpu(T_CYCLES), mali::WRITE_VALUE_CYCLE_COUNTER);
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    gpu.run_chain(1, 0, b.gpu(0), Duration::from_secs(1))?;
    let zero = u64::from(b.read(T_ZERO)) | (u64::from(b.read(T_ZERO + 1)) << 32);
    let cycles = u64::from(b.read(T_CYCLES)) | (u64::from(b.read(T_CYCLES + 1)) << 32);
    if b.read(0) != mali::EXCEPTION_DONE || b.read(16) != mali::EXCEPTION_DONE {
        return Err(format!("write value: job statuses {:#x} {:#x}", b.read(0), b.read(16)));
    }
    if zero != 0 || cycles == 0xdead_beef_dead_beef {
        return Err(format!("write value: targets {zero:#x} {cycles:#x}"));
    }
    println!("PASS: two Write Value jobs (cycle counter {cycles})");
    Ok(())
}

/// A fragment job clears a 64×64 RGBA8 render target: the GPU's tile
/// writeback path, i.e. it draws pixels.
fn clear_test(gpu: &Mali) -> Result<(), String> {
    const W: u32 = 64;
    const H: u32 = 64;
    // Page 0: job (words 0-15), framebuffer descriptor + render target
    // (from word 64); page 1: polygon list; pages 4-7: the 64×64 image.
    step("clear: allocating");
    let b = GpuBuffer::<8>::new(gpu)?;
    step(&format!("clear: buffer at {:#x}", b.gpu(0)));
    let words = b.words();
    const FBD: usize = 64;
    const POLY: usize = 1024;
    const RT: usize = 4096;
    let color = 0xff33_6699u32; // A=ff B=33 G=66 R=99
    words[RT..RT + (W * H) as usize].fill(0x1111_1111);
    step("clear: image filled");
    mali::clear_framebuffer(&mut words[FBD..], W, H, b.gpu(POLY), b.gpu(RT), 4 * W, color);
    mali::fragment_job(&mut words[0..16], 1, 0, b.gpu(FBD), W, H);
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    step("clear: running the fragment job");
    gpu.run_chain(0, 0, b.gpu(0), Duration::from_secs(1))?;
    step("clear: job finished, checking pixels");
    if b.read(0) != mali::EXCEPTION_DONE {
        return Err(format!("clear: job status {:#x}", b.read(0)));
    }
    step("clear: pixels read");
    let wrong = (0..(W * H) as usize).filter(|&i| b.read(RT + i) != color).count();
    if wrong != 0 {
        return Err(format!(
            "clear: {wrong} of {} pixels wrong (first {:#010x}, last {:#010x})",
            W * H,
            b.read(RT),
            b.read(RT + (W * H) as usize - 1)
        ));
    }
    println!("PASS: a fragment job cleared {W}x{H} pixels to {color:#010x}");
    Ok(())
}

/// Diagnostic commands access registers directly, outside the daemon.
fn diagnostic_access() -> DeviceAccess {
    DevicePower::open().and_then(|power| power.acquire()).unwrap_or_else(|err| {
        eprintln!("cannot acquire GPU: {err}");
        process::exit(1)
    })
}

fn main() {
    common::init();
    match std::env::args().nth(1).as_deref() {
        Some("--serve") => daemon::Daemon::new(|daemon| serve(|| daemon.ready(), false)),
        Some("--serve-fg") => serve(|| (), std::env::args().nth(2).as_deref() == Some("trace")),
        Some("--client-test") => {
            let across_resume = match std::env::args().nth(2).as_deref() {
                None => false,
                Some("--wait-resume") => true,
                Some(_) => {
                    eprintln!("usage: rk3399-gpud --client-test [--wait-resume]");
                    process::exit(2);
                }
            };
            if let Err(err) = client::client_test(across_resume) {
                println!("FAIL: {err}");
                process::exit(1);
            }
        }
        Some("--park") => {
            // Only where the device tree has this GPU: the PMU and CRU
            // addresses are RK3399's.
            if find_gpu().is_err() {
                println!("no Mali-T860, nothing to do");
                return;
            }
            // Clock to the bring-up rate, cores off, then the whole domain.
            let _access = diagnostic_access();
            match park() {
                Ok(()) => println!("GPU powered down"),
                Err(err) => {
                    println!("FAIL: {err}");
                    process::exit(1);
                }
            }
        }
        Some("--status") => {
            if let Err(err) = find_gpu() {
                println!("FAIL: {err}");
                process::exit(1);
            }
            let _access = diagnostic_access();
            let pmu = Mmio::map(PMU_BASE, 0x100, false).unwrap_or_else(|e| {
                println!("FAIL: {e}");
                process::exit(1)
            });
            println!(
                "GPU domain {} (PWRDN_ST {:#x}, BUS_IDLE_ST {:#x})",
                if gpu_domain_on(&pmu) { "on" } else { "off" },
                pmu.r32(PMU_PWRDN_ST),
                pmu.r32(PMU_BUS_IDLE_ST)
            );
        }
        Some("--selftest") => {
            let which = std::env::args().nth(2).unwrap_or_default();
            let _access = diagnostic_access();
            if let Err(err) = selftest(&which) {
                println!("FAIL: {err}");
                process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: rk3399-gpud --serve | --client-test [--wait-resume] | --selftest [info|write|clear] | --park | --status");
            process::exit(2);
        }
    }
}
