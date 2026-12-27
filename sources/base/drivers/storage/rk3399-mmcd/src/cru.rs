//! The RK3399 clock and reset unit (CRU), as far as the MMC controllers
//! need it.
//!
//! The firmware (U-Boot) has already configured the clocks feeding the SD
//! and eMMC controllers. For the eMMC we only read back the mux/divider
//! settings and the PLL configuration, to compute the controller input
//! clock. For the SD card the driver sets clk_sdmmc and the sample/drive
//! phases itself (`set_clk_sdmmc`, `set_sdmmc_phases`), as Linux does:
//! U-Boot leaves clk_sdmmc at GPLL/15 (a 19.8 MHz card clock) and a 180°
//! drive phase.
//!
//! Register layout (Linux drivers/clk/rockchip/clk-rk3399.c, clk-pll.c and
//! U-Boot drivers/clk/rockchip/clk_rk3399.c):
//! - PLL n configuration: CRU + n*0x20 (CON0..CON3); CPLL = 0x60,
//!   GPLL = 0x80, NPLL = 0xa0. PPLL lives in PMUCRU + 0x00.
//!   CON0[11:0] fbdiv, CON1[5:0] refdiv, CON1[10:8] postdiv1,
//!   CON1[14:12] postdiv2, CON2[23:0] frac, CON3[3] dsmpd,
//!   CON3[9:8] mode (0 = slow/24 MHz, 1 = normal, 2 = deep slow/32.768 kHz).
//! - CLKSEL_CON(n) = CRU + 0x100 + 4*n
//!   - CON16: clk_sdmmc, mux [10:8] {cpll, gpll, npll, ppll, upll, xin24m},
//!     div [6:0] (+1)
//!   - CON22: clk_emmc, mux [10:8] {cpll, gpll, npll, upll, xin24m},
//!     div [6:0] (+1)
//! - CLKGATE_CON(n) = CRU + 0x300 + 4*n; CON6 bit 1 = clk_sdmmc gate,
//!   bit 14 = clk_emmc gate (1 = gated).
//! - SDMMC_CON0/1 = CRU + 0x580/0x584: drive/sample phase, degrees/90 in
//!   bits [2:1], fine delay [10:3], delay select bit 11 (clk-mmc-phase.c).

use log::{info, warn};

use crate::hw::{hiword_update, Mmio};

const OSC_HZ: u64 = 24_000_000;
/// USB PHY 480 MHz output ("upll"); not a CRU PLL, assumed nominal.
const UPLL_HZ: u64 = 480_000_000;

pub const CRU_DEFAULT_BASE: usize = 0xff76_0000;
pub const PMUCRU_DEFAULT_BASE: usize = 0xff75_0000;

const CLKSEL_CON16: usize = 0x100 + 4 * 16;
const CLKSEL_CON22: usize = 0x100 + 4 * 22;
const CLKGATE_CON6: usize = 0x300 + 4 * 6;
const SDMMC_CON0: usize = 0x580;
const SDMMC_CON1: usize = 0x584;
const CLK_SDMMC_MUX_GPLL: u32 = 1;

#[derive(Clone, Copy, Debug)]
enum Src {
    Cpll,
    Gpll,
    Npll,
    Ppll,
    Upll,
    Xin24m,
}

pub struct Cru {
    cru: Mmio,
    pmucru: Option<Mmio>,
}

impl Cru {
    /// `writable` allows `set_clk_sdmmc` and `set_sdmmc_phases`.
    pub fn new(
        cru_base: usize,
        pmucru_base: Option<usize>,
        writable: bool,
    ) -> Result<Self, String> {
        let cru = Mmio::map(cru_base, 0x1000, writable)?;
        let pmucru = match pmucru_base {
            Some(base) => match Mmio::map(base, 0x100, false) {
                Ok(m) => Some(m),
                Err(err) => {
                    warn!("rk3399-mmcd: cannot map PMUCRU: {err}");
                    None
                }
            },
            None => None,
        };
        Ok(Self { cru, pmucru })
    }

    fn pll_rate(regs: &Mmio, off: usize, name: &str) -> Option<u64> {
        let con0 = regs.r32(off);
        let con1 = regs.r32(off + 4);
        let con2 = regs.r32(off + 8);
        let con3 = regs.r32(off + 12);
        let mode = (con3 >> 8) & 3;
        let fbdiv = u64::from(con0 & 0xfff);
        let refdiv = u64::from(con1 & 0x3f);
        let postdiv1 = u64::from((con1 >> 8) & 7);
        let postdiv2 = u64::from((con1 >> 12) & 7);
        let frac = u64::from(con2 & 0xff_ffff);
        let dsmpd = (con3 >> 3) & 1;
        let pwrdown = con3 & 1;
        let rate = match mode {
            0 => Some(OSC_HZ),
            2 => Some(32_768),
            1 => {
                if pwrdown != 0 || refdiv == 0 || postdiv1 == 0 || postdiv2 == 0 || fbdiv == 0 {
                    None
                } else {
                    let mut rate = OSC_HZ * fbdiv / refdiv;
                    if dsmpd == 0 {
                        rate += ((OSC_HZ * frac) / refdiv) >> 24;
                    }
                    Some(rate / postdiv1 / postdiv2)
                }
            }
            _ => None,
        };
        info!(
            "rk3399-mmcd: {name}: CON0-3 {con0:#010x} {con1:#010x} {con2:#010x} {con3:#010x} -> mode {mode} fbdiv {fbdiv} refdiv {refdiv} postdiv {postdiv1}/{postdiv2} dsmpd {dsmpd} => {}",
            rate.map_or("unknown".to_string(), |r| format!("{} Hz", r))
        );
        rate
    }

    fn src_rate(&self, src: Src) -> Option<u64> {
        match src {
            Src::Cpll => Self::pll_rate(&self.cru, 0x60, "CPLL"),
            Src::Gpll => Self::pll_rate(&self.cru, 0x80, "GPLL"),
            Src::Npll => Self::pll_rate(&self.cru, 0xa0, "NPLL"),
            Src::Ppll => self
                .pmucru
                .as_ref()
                .and_then(|p| Self::pll_rate(p, 0x00, "PPLL")),
            Src::Upll => Some(UPLL_HZ),
            Src::Xin24m => Some(OSC_HZ),
        }
    }

    /// Rate of `clk_sdmmc` (the dw_mshc "ciu" clock, before the
    /// controller-internal fixed divide-by-two).
    pub fn clk_sdmmc_hz(&self) -> Option<u64> {
        let con = self.cru.r32(CLKSEL_CON16);
        let gate = self.cru.r32(CLKGATE_CON6);
        let sel = (con >> 8) & 7;
        let div = u64::from(con & 0x7f) + 1;
        let src = match sel {
            0 => Src::Cpll,
            1 => Src::Gpll,
            2 => Src::Npll,
            3 => Src::Ppll,
            4 => Src::Upll,
            5 => Src::Xin24m,
            _ => {
                warn!("rk3399-mmcd: CLKSEL_CON16 {con:#010x}: invalid clk_sdmmc mux {sel}");
                return None;
            }
        };
        if gate & (1 << 1) != 0 {
            warn!("rk3399-mmcd: clk_sdmmc is gated in CLKGATE_CON6 ({gate:#010x})");
        }
        let parent = self.src_rate(src)?;
        let rate = parent / div;
        info!(
            "rk3399-mmcd: CLKSEL_CON16 {con:#010x}: clk_sdmmc = {src:?} ({parent} Hz) / {div} = {rate} Hz"
        );
        Some(rate)
    }

    /// Rate of `clk_emmc` (the Arasan "clk_xin" / SDHCI base clock).
    pub fn clk_emmc_hz(&self) -> Option<u64> {
        let con = self.cru.r32(CLKSEL_CON22);
        let gate = self.cru.r32(CLKGATE_CON6);
        let sel = (con >> 8) & 7;
        let div = u64::from(con & 0x7f) + 1;
        let src = match sel {
            0 => Src::Cpll,
            1 => Src::Gpll,
            2 => Src::Npll,
            3 => Src::Upll,
            4 => Src::Xin24m,
            _ => {
                warn!("rk3399-mmcd: CLKSEL_CON22 {con:#010x}: invalid clk_emmc mux {sel}");
                return None;
            }
        };
        if gate & (1 << 14) != 0 {
            warn!("rk3399-mmcd: clk_emmc is gated in CLKGATE_CON6 ({gate:#010x})");
        }
        let parent = self.src_rate(src)?;
        let rate = parent / div;
        info!(
            "rk3399-mmcd: CLKSEL_CON22 {con:#010x}: clk_emmc = {src:?} ({parent} Hz) / {div} = {rate} Hz"
        );
        Some(rate)
    }

    /// Set clk_emmc (the SDHCI base clock) from GPLL to at most `max_hz`
    /// and ungate it, like Linux's assigned-clock-rates of 200 MHz. Must be
    /// called before the controller is initialized. Returns the new rate.
    pub fn set_clk_emmc(&self, max_hz: u64) -> Option<u64> {
        let gpll = self.src_rate(Src::Gpll)?;
        let div = gpll.div_ceil(max_hz).clamp(1, 128);
        let before = self.cru.r32(CLKSEL_CON22);
        self.cru.w32(
            CLKSEL_CON22,
            hiword_update(1, 7, 8) | hiword_update((div - 1) as u32, 0x7f, 0),
        );
        self.cru.w32(CLKGATE_CON6, hiword_update(0, 1, 14));
        let rate = gpll / div;
        info!(
            "rk3399-mmcd: clk_emmc = GPLL ({gpll} Hz) / {div} = {rate} Hz (CLKSEL_CON22 {before:#010x} -> {:#010x})",
            self.cru.r32(CLKSEL_CON22)
        );
        Some(rate)
    }

    /// Set clk_sdmmc from GPLL to at most `max_hz` and ungate it. Returns
    /// the new rate.
    pub fn set_clk_sdmmc(&self, max_hz: u64) -> Option<u64> {
        let gpll = self.src_rate(Src::Gpll)?;
        let div = gpll.div_ceil(max_hz).clamp(1, 128);
        let before = self.cru.r32(CLKSEL_CON16);
        self.cru.w32(
            CLKSEL_CON16,
            hiword_update(CLK_SDMMC_MUX_GPLL, 7, 8) | hiword_update((div - 1) as u32, 0x7f, 0),
        );
        self.cru.w32(CLKGATE_CON6, hiword_update(0, 1, 1));
        let rate = gpll / div;
        info!(
            "rk3399-mmcd: clk_sdmmc = GPLL ({gpll} Hz) / {div} = {rate} Hz (CLKSEL_CON16 {before:#010x} -> {:#010x})",
            self.cru.r32(CLKSEL_CON16)
        );
        Some(rate)
    }

    /// Drive and sample clock phases of the SD controller, in multiples of
    /// 90 degrees, without fine delay.
    pub fn set_sdmmc_phases(&self, drive_deg: u32, sample_deg: u32) {
        self.cru
            .w32(SDMMC_CON0, hiword_update(drive_deg / 90 % 4, 0x7ff, 1));
        self.cru
            .w32(SDMMC_CON1, hiword_update(sample_deg / 90 % 4, 0x7ff, 1));
    }
}
