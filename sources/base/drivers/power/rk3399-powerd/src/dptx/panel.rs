//! Fan out the existing VOPL raster to the Cadence transmitter. Do not
//! program a scanout address, timing register, PLL or eDP control bit.

use super::{masked, Mmio, PMU};

const VOPL: usize = 0xff8f_0000;
const SYS_CTRL: usize = 8;
const DSP_CTRL0: usize = 0x10;
const DSP_CTRL1: usize = 0x14;
const DP_ENABLE: u32 = 1 << 11;
const EDP_ENABLE: u32 = 1 << 14;
const DP_POLARITY: u32 = 15 << 16;
const GRF_SOC_CON9: usize = 0x6224;
const VOP_LIT: u32 = 1 << 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Raster {
    horizontal: u32,
    vertical: u32,
    pixel_khz: u32,
}

pub(super) struct Panel {
    vop: Mmio,
    raster: Raster,
    // Values to restore. Preserve unrelated changes on both enable and release.
    route: Option<(u32, u32, u32)>,
}

fn running(cru: &Mmio) -> Result<(), String> {
    let pmu = Mmio::map(PMU, 0x100, false)?;
    if (pmu.r32(0x14) | pmu.r32(0x18)) & (1 << 20) != 0
        || cru.r32(0x328) & 0x2c00 != 0
        || cru.r32(0x370) & 0xf0 != 0
    {
        return Err("VOPL domain or clocks unavailable".into());
    }
    Ok(())
}

/// Decode the live integer or fractional PLL and optional VOP1 fractional
/// divider as one rational number. Round only the final kHz result.
fn pixel_clock(cru: &Mmio) -> Option<u32> {
    let src = cru.r32(0x1c8);
    let pll = match (src >> 8) & 3 {
        0 => 0xc0, // VPLL
        1 => 0x60, // CPLL
        _ => 0x80, // GPLL
    };
    let mode = cru.r32(pll + 12);
    let con2 = cru.r32(pll + 8);
    if mode & 0x301 != 0x100 || con2 & (1 << 31) == 0 {
        return None;
    }
    let scale = 1u128 << 24;
    let frac = if mode & 8 == 0 { con2 & 0xffffff } else { 0 };
    let fb = u128::from(cru.r32(pll) & 0xfff) * scale + u128::from(frac);
    let con1 = cru.r32(pll + 4);
    let div = (con1 & 63) * ((con1 >> 8) & 7) * ((con1 >> 12) & 7);
    let mut num = 24_000 * fb;
    let mut denom = scale * u128::from(div) * u128::from((src & 255) + 1);
    if src & (1 << 11) != 0 {
        let ratio = cru.r32(0x2ac);
        num *= u128::from(ratio >> 16);
        denom *= u128::from(ratio & 65535);
    }
    u32::try_from((num + denom / 2).checked_div(denom)?).ok()
}

fn axis(vop: &Mmio, reg: usize, size: u32) -> Option<u32> {
    let timing = vop.r32(reg);
    let total = (timing >> 16) & 8191;
    let pulse = timing & 8191;
    let active = vop.r32(reg + 4);
    let start = (active >> 16) & 8191;
    let end = active & 8191;
    (pulse > 0 && pulse < start && end < total && end == start + size).then_some(total)
}

impl Raster {
    fn read(vop: &Mmio, cru: &Mmio) -> Option<Self> {
        let control = vop.r32(SYS_CTRL);
        let output = vop.r32(DSP_CTRL0);
        if vop.r32(4) == 0
            || control & (EDP_ENABLE | (1 << 22)) != EDP_ENABLE
            || output & ((1 << 10) | (1 << 5) | (1 << 4)) != 0
            || !matches!(output & 15, 0 | 15)
        {
            return None;
        }
        let pixel_khz = pixel_clock(cru)?;
        let horizontal = axis(vop, 0x188, 1920)?;
        let vertical = axis(vop, 0x190, 1080)?;
        let pixels = u64::from(horizontal) * u64::from(vertical);
        // Only mirror the running 1080p60 panel (allow 59.94 and clock rounding).
        if (u64::from(pixel_khz) * 1000).abs_diff(60 * pixels) > pixels / 2 {
            return None;
        }
        Some(Self {
            horizontal,
            vertical,
            pixel_khz,
        })
    }
}

impl Panel {
    pub(super) fn inspect(cru: &Mmio) -> Result<Self, String> {
        running(cru)?;
        let vop = Mmio::map(VOPL, 0x400, true)?;
        let raster = Raster::read(&vop, cru).ok_or("expected active 1920x1080p60 eDP scanout")?;
        Ok(Self {
            vop,
            raster,
            route: None,
        })
    }

    pub(super) fn describe(&self) -> String {
        format!(
            "htotal={}\nvtotal={}\npixel_khz={}\n",
            self.raster.horizontal, self.raster.vertical, self.raster.pixel_khz
        )
    }

    fn update(&self, enable: u32, polarity: u32) {
        self.vop.w32(
            DSP_CTRL1,
            (self.vop.r32(DSP_CTRL1) & !DP_POLARITY) | polarity,
        );
        self.vop
            .w32(SYS_CTRL, (self.vop.r32(SYS_CTRL) & !DP_ENABLE) | enable);
        self.vop.w32(0, 1); // latch the two shadow registers on the next frame
    }

    pub(super) fn mirror(&mut self, cru: &Mmio, grf: &Mmio, positive: u8) -> Result<(), String> {
        running(cru)?;
        if positive > 3 || self.route.is_some() || Raster::read(&self.vop, cru) != Some(self.raster)
        {
            return Err("invalid or changed panel mode".into());
        }
        self.route = Some((
            self.vop.r32(SYS_CTRL) & DP_ENABLE,
            self.vop.r32(DSP_CTRL1) & DP_POLARITY,
            grf.r32(GRF_SOC_CON9) & VOP_LIT,
        ));
        masked(grf, GRF_SOC_CON9, VOP_LIT, VOP_LIT);
        self.update(DP_ENABLE, u32::from(positive) << 16);
        Ok(())
    }

    pub(super) fn restore(&mut self, grf: &Mmio) {
        if let Some((enable, polarity, select)) = self.route.take() {
            self.update(enable, polarity);
            masked(grf, GRF_SOC_CON9, VOP_LIT, select);
        }
    }
}
