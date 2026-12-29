//! RK3399 CPU clusters: PLL rates and supply voltages.
//!
//! LITTLE (A53 ×4): LPLL (CRU 0x00), supply RK808 BUCK2 (vdd_cpu_l).
//! big (A72 ×2): BPLL (CRU 0x20), supply SYR827 at I2C0 0x40 (vdd_cpu_b).
//!
//! Reference: Linux drivers/clk/rockchip/{clk-rk3399.c,clk-pll.c},
//! drivers/regulator/{rk808-regulator.c,fan53555.c}, rk3399.dtsi OPPs.

use std::thread;
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};

use crate::i2c::{I2c, I2cError};
use crate::mmio::{hiword_update, Mmio};

const RK808_ADDR: u8 = 0x1b;
/// Linux steps RK808 BUCK1/2 by at most 8 selectors (100 mV) per write.
const RK808_MAX_STEP: u8 = 8;
/// Never program a CPU supply above this (the highest OPP is 1.2 V).
const MAX_UV: u32 = 1_200_000;

pub const RK808_BUCK2_ON_VSEL: u8 = 0x33;
pub const SYR827_ADDR: u8 = 0x40;
pub const SYR827_VSEL0: u8 = 0x00;
pub const SYR827_VSEL1: u8 = 0x01;
const VSEL_MASK: u8 = 0x3f;

pub const fn sel_to_uv(sel: u8) -> u32 {
    712_500 + (sel & VSEL_MASK) as u32 * 12_500
}

/// Smallest selector giving at least `uv`.
fn uv_to_sel(uv: u32) -> u8 {
    (uv.saturating_sub(712_500).div_ceil(12_500)).min(u32::from(VSEL_MASK)) as u8
}

/// An operating point: PLL settings, core divider settings, supply voltage
/// (rk3399.dtsi OPPs, clk-rk3399.c PLL and cpuclk tables).
#[derive(Clone, Copy, Debug)]
pub struct Opp {
    pub mhz: u32,
    pub uv: u32,
    fbdiv: u32,
    postdiv1: u32,
    /// atclk and pclk_dbg dividers (register value, divide by n + 1).
    atclk: u32,
}

const fn opp(mhz: u32, uv: u32, fbdiv: u32, postdiv1: u32, atclk: u32) -> Opp {
    Opp { mhz, uv, fbdiv, postdiv1, atclk }
}

const LITTLE_OPPS: &[Opp] = &[
    opp(1416, 1_125_000, 59, 1, 6),
    opp(1200, 1_000_000, 50, 1, 5),
    opp(1008, 925_000, 84, 2, 5),
    opp(600, 825_000, 50, 2, 3),
];
const BIG_OPPS: &[Opp] = &[
    opp(1800, 1_200_000, 75, 1, 8),
    opp(1416, 1_025_000, 59, 1, 6),
    opp(1200, 950_000, 50, 1, 5),
    opp(600, 825_000, 50, 2, 3),
];

/// Performance level per temperature: level n is allowed below
/// `LEVEL_LIMITS[n]`; the last level has no limit.
const LEVEL_LIMITS_MILLI_C: [i32; 3] = [70_000, 75_000, 80_000];
const HYSTERESIS_MILLI_C: i32 = 3_000;

fn level_for(milli_c: i32) -> usize {
    LEVEL_LIMITS_MILLI_C.iter().filter(|l| milli_c >= **l).count()
}

/// Per-CPU load from the kernel's `/scheme/sys/stat` (opened through a
/// handle to `/scheme/sys` taken before the daemon drops its namespace;
/// the kernel generates the file once per open).
pub struct LoadSampler {
    sys: libredox::Fd,
    /// Busy and total ticks per CPU at the previous sample.
    last: Vec<(u64, u64)>,
}

impl LoadSampler {
    pub fn open() -> Result<Self, String> {
        let sys = libredox::Fd::open("/scheme/sys", libredox::flag::O_CLOEXEC | libredox::flag::O_DIRECTORY, 0)
            .map_err(|e| format!("/scheme/sys: {e}"))?;
        let mut s = Self { sys, last: Vec::new() };
        s.ticks().ok_or("no CPU lines in /scheme/sys/stat")?;
        Ok(s)
    }

    fn ticks(&mut self) -> Option<Vec<(u64, u64)>> {
        let fd = self.sys.openat("stat", libredox::flag::O_RDONLY | libredox::flag::O_CLOEXEC, 0).ok()?;
        let mut buf = vec![0u8; 8192];
        let mut len = 0;
        while len < buf.len() {
            match fd.read(&mut buf[len..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => len += n,
            }
        }
        let text = std::str::from_utf8(&buf[..len]).ok()?;
        let mut out = Vec::new();
        for line in text.lines() {
            let mut it = line.split_whitespace();
            let Some(name) = it.next() else { continue };
            // "cpuN user nice kernel idle irq ...", not the "cpu" total.
            if !name.starts_with("cpu") || name.len() == 3 {
                continue;
            }
            let v: Vec<u64> = it.take(5).filter_map(|x| x.parse().ok()).collect();
            if v.len() < 4 {
                continue;
            }
            let busy = v[0] + v[1] + v[2] + v.get(4).copied().unwrap_or(0);
            out.push((busy, busy + v[3]));
        }
        (!out.is_empty()).then_some(out)
    }

    /// Busy fraction per CPU since the previous call.
    pub fn sample(&mut self) -> Option<Vec<f32>> {
        let now = self.ticks()?;
        let util = if self.last.len() == now.len() {
            Some(
                now.iter()
                    .zip(&self.last)
                    .map(|(n, l)| {
                        let total = n.1.saturating_sub(l.1);
                        if total == 0 { 0.0 } else { n.0.saturating_sub(l.0) as f32 / total as f32 }
                    })
                    .collect(),
            )
        } else {
            None
        };
        self.last = now;
        util
    }
}

/// CPUs 0-3 are the Cortex-A53 cluster, 4-5 the Cortex-A72 cluster.
fn cluster_of(cpu: usize) -> Cluster {
    if cpu < 4 { Cluster::Little } else { Cluster::Big }
}

/// Samples (20 ms ticks) a cluster must want a lower speed before it
/// slows down.
const SLOWDOWN_SAMPLES: u32 = 15;
/// Load at which a cluster goes straight to its top OPP (Linux ondemand's
/// up_threshold): short interactive bursts should not run slowly.
const UP_THRESHOLD: f32 = 0.6;

pub struct CpuFreq {
    cru: Mmio,
    /// Highest performance allowed by temperature (an OPP index).
    thermal_level: usize,
    thermal_known: bool,
    /// Current OPP index per cluster.
    cur: [Option<usize>; 2],
    slow_votes: [u32; 2],
    load: Option<LoadSampler>,
    /// OPP changes since start.
    transitions: u64,
    /// Supply voltages found at boot; never go below them.
    boot_uv: [u32; 2],
    failed: bool,
}

impl CpuFreq {
    pub fn new(cru_base: usize, i2c: &I2c) -> Result<Self, String> {
        let cru = Mmio::map(cru_base, 0x200, true)?;
        log_state(&cru, i2c);
        let little = read_vsel(i2c, RK808_ADDR, RK808_BUCK2_ON_VSEL)
            .map_err(|e| format!("RK808 BUCK2: {e}"))?;
        let big = read_vsel(i2c, SYR827_ADDR, SYR827_VSEL0)
            .map_err(|e| format!("SYR827: {e}"))?;
        let load = LoadSampler::open()
            .inspect_err(|e| warn!("cpufreq: no CPU load ({e}); running at full speed"))
            .ok();
        Ok(Self {
            cru,
            thermal_level: 0,
            thermal_known: false,
            cur: [None, None],
            slow_votes: [0, 0],
            load,
            transitions: 0,
            boot_uv: [sel_to_uv(little), sel_to_uv(big)],
            failed: false,
        })
    }

    fn opps(c: Cluster) -> &'static [Opp] {
        match c {
            Cluster::Little => LITTLE_OPPS,
            Cluster::Big => BIG_OPPS,
        }
    }

    fn opp_at(c: Cluster, level: usize) -> Opp {
        let opps = Self::opps(c);
        opps[level.min(opps.len() - 1)]
    }

    /// `cluster=MHz` lines for the scheme.
    pub fn status(&self) -> String {
        let mut s = String::new();
        for c in [Cluster::Little, Cluster::Big] {
            let name = match c {
                Cluster::Little => "little",
                Cluster::Big => "big",
            };
            s.push_str(&format!("{name}_mhz={}\n", pll_hz(&self.cru, c) / 1_000_000));
        }
        if self.failed {
            s.push_str("cpufreq=disabled\n");
        } else {
            s.push_str(if self.load.is_some() { "governor=ondemand\n" } else { "governor=performance\n" });
        }
        s.push_str(&format!("cpufreq_transitions={}\n", self.transitions));
        s
    }

    /// Record the performance cap for a CPU temperature and apply it.
    pub fn update(&mut self, i2c: &I2c, milli_c: i32) {
        if self.failed {
            return;
        }
        let mut level = level_for(milli_c);
        if self.thermal_known && level < self.thermal_level {
            // Speed up only once clearly below the limit.
            level = level_for(milli_c + HYSTERESIS_MILLI_C).min(self.thermal_level);
        }
        if !self.thermal_known || level != self.thermal_level {
            info!(
                "cpufreq: CPU at {} mC: limit LITTLE {} MHz, big {} MHz",
                milli_c,
                Self::opp_at(Cluster::Little, level).mhz,
                Self::opp_at(Cluster::Big, level).mhz
            );
        }
        self.thermal_level = level;
        self.thermal_known = true;
        if self.load.is_none() {
            // No load information: run at the thermal limit.
            for c in [Cluster::Little, Cluster::Big] {
                self.apply(i2c, c, level);
            }
        } else {
            // Apply a tighter limit now; the governor does the rest.
            for (i, c) in [Cluster::Little, Cluster::Big].into_iter().enumerate() {
                if self.cur[i].is_none_or(|cur| cur < level) {
                    self.apply(i2c, c, level);
                }
            }
        }
    }

    /// The ondemand governor, every tick: each cluster runs at the slowest
    /// OPP with headroom for its load (schedutil's 1.25 x util x max),
    /// speeding up at once and slowing down after SLOWDOWN_SAMPLES samples.
    pub fn govern(&mut self, i2c: &I2c) {
        if self.failed || !self.thermal_known {
            return;
        }
        let Some(util) = self.load.as_mut().and_then(|l| l.sample()) else {
            return;
        };
        for (i, c) in [Cluster::Little, Cluster::Big].into_iter().enumerate() {
            let cluster: Vec<f32> = util
                .iter()
                .enumerate()
                .filter(|(cpu, _)| cluster_of(*cpu) == c)
                .map(|(_, u)| *u)
                .collect();
            // The scheduler moves busy threads between CPUs, which spreads
            // one busy thread over several CPUs: also count the cluster's
            // total busy time, up to one CPU.
            let busiest = cluster
                .iter()
                .copied()
                .fold(0.0f32, f32::max)
                .max(cluster.iter().sum::<f32>().min(1.0));
            let opps = Self::opps(c);
            let target = 1.25 * busiest * opps[0].mhz as f32;
            // OPPs are fastest first: the last one still at or above target.
            let want = if busiest >= UP_THRESHOLD {
                0
            } else {
                opps.iter().rposition(|o| o.mhz as f32 >= target).unwrap_or(0)
            };
            let want = want.max(self.thermal_level).min(opps.len() - 1);
            match self.cur[i] {
                Some(cur) if want > cur => {
                    self.slow_votes[i] += 1;
                    if self.slow_votes[i] >= SLOWDOWN_SAMPLES {
                        self.slow_votes[i] = 0;
                        self.apply(i2c, c, want);
                    }
                }
                Some(cur) if want == cur => self.slow_votes[i] = 0,
                _ => {
                    self.slow_votes[i] = 0;
                    self.apply(i2c, c, want);
                }
            }
        }
    }

    fn apply(&mut self, i2c: &I2c, c: Cluster, level: usize) {
        let i = match c {
            Cluster::Little => 0,
            Cluster::Big => 1,
        };
        let level = level.max(self.thermal_level).min(Self::opps(c).len() - 1);
        if self.cur[i] == Some(level) || self.failed {
            return;
        }
        let opp = Self::opp_at(c, level);
        if let Err(err) = self.set(i2c, c, opp, self.boot_uv[i]) {
            error!("cpufreq: {c:?}: {err}; staying at the current clocks");
            self.failed = true;
            return;
        }
        debug!("cpufreq: {c:?} at {} MHz", opp.mhz);
        self.cur[i] = Some(level);
        self.transitions += 1;
    }

    fn set(&self, i2c: &I2c, c: Cluster, opp: Opp, boot_uv: u32) -> Result<(), String> {
        let uv = opp.uv.max(boot_uv);
        if uv > MAX_UV {
            return Err(format!("refusing {uv} uV"));
        }
        let cur_hz = pll_hz(&self.cru, c);
        let new_hz = u64::from(opp.mhz) * 1_000_000;
        if new_hz > cur_hz {
            set_voltage(i2c, c, uv)?;
            self.set_dividers(c, opp);
            self.set_pll(c, opp)?;
        } else {
            self.set_pll(c, opp)?;
            self.set_dividers(c, opp);
            set_voltage(i2c, c, uv)?;
        }
        Ok(())
    }

    fn set_dividers(&self, c: Cluster, opp: Opp) {
        // CLKSEL1/3: atclk [4:0], pclk_dbg [12:8]; aclkm stays /2.
        self.cru.w32(
            c.clksel_off() + 4,
            hiword_update(opp.atclk, 0x1f, 0) | hiword_update(opp.atclk, 0x1f, 8),
        );
    }

    /// Reprogram the cluster PLL like U-Boot's rkclk_set_pll: the cluster
    /// runs from the 24 MHz oscillator (slow mode) while the PLL relocks.
    fn set_pll(&self, c: Cluster, opp: Opp) -> Result<(), String> {
        let base = c.pll_off();
        let cru = &self.cru;
        cru.w32(base + 0xc, hiword_update(0, 3, 8)); // slow mode
        cru.w32(base + 0xc, hiword_update(1, 1, 3)); // integer mode
        cru.w32(base, hiword_update(opp.fbdiv, 0xfff, 0));
        cru.w32(
            base + 4,
            hiword_update(1, 0x3f, 0) | hiword_update(opp.postdiv1, 7, 8) | hiword_update(1, 7, 12),
        );
        spin(Duration::from_micros(50));
        let start = Instant::now();
        while cru.r32(base + 8) & (1 << 31) == 0 {
            if start.elapsed() > Duration::from_millis(10) {
                // Stay in slow mode (24 MHz) rather than run an unlocked PLL.
                return Err("PLL did not lock".to_string());
            }
            std::hint::spin_loop();
        }
        cru.w32(base + 0xc, hiword_update(1, 3, 8)); // normal mode
        let hz = pll_hz(cru, c);
        if hz != u64::from(opp.mhz) * 1_000_000 {
            return Err(format!("PLL reads {hz} Hz after setting {} MHz", opp.mhz));
        }
        Ok(())
    }
}

fn spin(d: Duration) {
    let start = Instant::now();
    while start.elapsed() < d {
        std::hint::spin_loop();
    }
}

/// A selector read is idempotent. On timeout the bus driver has already
/// requested STOP and disabled the controller. Take one fresh reading
/// before giving up on frequency scaling. Never replay a regulator write
/// or bypass verification, even when its final read timed out.
fn read_vsel(i2c: &I2c, addr: u8, reg: u8) -> Result<u8, I2cError> {
    match i2c.read_reg(addr, reg) {
        Err(e @ I2cError::Timeout { .. }) => {
            warn!("cpufreq: {addr:#x} reg {reg:#x}: {e}, retrying read once");
            i2c.read_reg(addr, reg)
        }
        result => result,
    }
}

/// Set a cluster supply, in steps of at most 100 mV, and verify it.
fn set_voltage(i2c: &I2c, c: Cluster, uv: u32) -> Result<(), String> {
    let target = uv_to_sel(uv);
    if sel_to_uv(target) > MAX_UV {
        return Err(format!("refusing selector {target:#x}"));
    }
    let (addr, regs): (u8, &[u8]) = match c {
        Cluster::Little => (RK808_ADDR, &[RK808_BUCK2_ON_VSEL]),
        // VSEL0 is the run voltage; VSEL1 (suspend) is set too, so the
        // supply is right whichever the VSEL pin selects.
        Cluster::Big => (SYR827_ADDR, &[SYR827_VSEL0, SYR827_VSEL1]),
    };
    for &reg in regs {
        let old = read_vsel(i2c, addr, reg).map_err(|e| format!("read {reg:#x}: {e}"))?;
        let keep = old & !VSEL_MASK;
        let mut sel = old & VSEL_MASK;
        while sel != target {
            sel = if target > sel {
                (sel + RK808_MAX_STEP).min(target)
            } else {
                target
            };
            i2c.write_reg(addr, reg, keep | sel)
                .map_err(|e| format!("write {reg:#x}: {e}"))?;
            thread::sleep(Duration::from_micros(300));
        }
        let now = read_vsel(i2c, addr, reg).map_err(|e| format!("read {reg:#x}: {e}"))?;
        if now != keep | target {
            return Err(format!("{addr:#x} reg {reg:#x} reads {now:#04x}, wrote {:#04x}", keep | target));
        }
    }
    // Let the supply settle before the clock goes up.
    thread::sleep(Duration::from_millis(1));
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cluster {
    Little,
    Big,
}

impl Cluster {
    pub fn pll_off(self) -> usize {
        match self {
            Cluster::Little => 0x00,
            Cluster::Big => 0x20,
        }
    }
    /// CLKSEL_CON0/2: core mux and divider, aclkm divider.
    pub fn clksel_off(self) -> usize {
        match self {
            Cluster::Little => 0x100,
            Cluster::Big => 0x108,
        }
    }
}

/// PLL output in Hz (integer mode).
pub fn pll_hz(cru: &Mmio, c: Cluster) -> u64 {
    let base = c.pll_off();
    let con0 = cru.r32(base);
    let con1 = cru.r32(base + 4);
    let con3 = cru.r32(base + 0xc);
    let fbdiv = u64::from(con0 & 0xfff);
    let refdiv = u64::from(con1 & 0x3f).max(1);
    let post1 = u64::from((con1 >> 8) & 7).max(1);
    let post2 = u64::from((con1 >> 12) & 7).max(1);
    match (con3 >> 8) & 3 {
        1 => 24_000_000 * fbdiv / refdiv / post1 / post2,
        0 => 24_000_000,
        _ => 32_768,
    }
}

pub fn log_state(cru: &Mmio, i2c: &I2c) {
    for c in [Cluster::Little, Cluster::Big] {
        let sel0 = cru.r32(c.clksel_off());
        let sel1 = cru.r32(c.clksel_off() + 4);
        info!(
            "cpufreq: {c:?} PLL {} MHz, CLKSEL {sel0:#06x} {sel1:#06x}",
            pll_hz(cru, c) / 1_000_000
        );
    }
    match i2c.read_reg(RK808_ADDR, RK808_BUCK2_ON_VSEL) {
        Ok(v) => info!("cpufreq: vdd_cpu_l (RK808 BUCK2) {v:#04x} = {} uV", sel_to_uv(v)),
        Err(e) => info!("cpufreq: RK808 BUCK2: {e}"),
    }
    for reg in [SYR827_VSEL0, SYR827_VSEL1] {
        match i2c.read_reg(SYR827_ADDR, reg) {
            Ok(v) => info!(
                "cpufreq: vdd_cpu_b (SYR827) VSEL{reg} {v:#04x} = {} uV{}",
                sel_to_uv(v),
                if v & 0x80 != 0 { " enabled" } else { "" }
            ),
            Err(e) => info!("cpufreq: SYR827 VSEL{reg}: {e}"),
        }
    }
}
