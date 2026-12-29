//! RK3399 Type-C PHY (Cadence) in USB 3 mode, for SuperSpeed on a DWC3.
//!
//! Port of Linux drivers/phy/rockchip/phy-rockchip-typec.c (tcphy_phy_init
//! and rockchip_usb3_phy_power_on): the Pinebook Pro's USB-A port on Type-C
//! PHY 1 (fixed, unflipped) and its USB-C port on PHY 0, whose plug
//! orientation comes from the FUSB302 (rk3399-powerd).

use std::thread;
use std::time::{Duration, Instant};

use log::info;

use crate::platform::{hiword, Mmio};

const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;

// PMA registers (word index << 2).
const fn lane(reg: usize, n: usize) -> usize {
    (reg | (n << 9)) << 2
}
const PMA_CMN_CTRL1: usize = 0xc800 << 2;
const CMN_READY: u32 = 1 << 0;
const CMN_DIAG_HSCLK_SEL: usize = 0x1e0 << 2;
const CLK_PLL_MASK: u32 = 0x33;
const CLK_PLL_CONFIG: u32 = 0x30;
const TX_ANA_CTRL_REG_1: usize = 0x5020 << 2;
const AUXDA_POLARITY: u32 = 1 << 12;
const PMA_LANE_CFG: usize = 0xc000 << 2;
const PIN_ASSIGN_D_F: u32 = 0x5100;
const DP_MODE_CTL: usize = 0xc008 << 2;
const DP_MODE_ENTER_A2: u32 = 0xc104;
const DP_CLK_CTL: usize = 0xc009 << 2;
const DP_PLL_CLOCK_ENABLE: u32 = 1 << 2;
const DP_PLL_ENABLE: u32 = 1 << 0;
const DP_PLL_DATA_RATE_RBR: u32 = (2 << 12) | (4 << 8);

const XCVR_PSM_RCTRL: usize = 0x4001;
const TX_TXCC_CAL_SCLR_MULT: usize = 0x4047;
const TX_TXCC_CPOST_MULT: [usize; 4] = [0x404c, 0x404d, 0x404e, 0x404f];
const TX_TXCC_MGNFS_MULT_000: usize = 0x4050;
const XCVR_DIAG_PLLDRC_CTRL: usize = 0x40e0;
const XCVR_DIAG_BIDI_CTRL: usize = 0x40e8;
const XCVR_DIAG_LANE_FCM_EN_MGN: usize = 0x40f2;
const TX_PSC_A: [usize; 4] = [0x4100, 0x4101, 0x4102, 0x4103];
const TX_RCVDET_EN_TMR: usize = 0x4122;
const TX_RCVDET_ST_TMR: usize = 0x4123;
const TX_DIAG_TX_DRV: usize = 0x41e1;
const RX_PSC_A: [usize; 4] = [0x8000, 0x8001, 0x8002, 0x8003];
const RX_PSC_CAL: usize = 0x8006;
const RX_PSC_RDY: usize = 0x8007;
const RX_SIGDET_HL_FILT_TMR: usize = 0x8090;
const RX_REE_CTRL_DATA_MASK: usize = 0x81bb;
const RX_DIAG_SIGDET_TUNE: usize = 0x81dc;

/// (value, word index) for PLL0 (USB 3) and PLL1 (DP).
const USB3_PLL_CFG: &[(u32, usize)] = &[
    (0xf0, 0x84),
    (0x18, 0x85),
    (0xd0, 0x94),
    (0x4a4a, 0x95),
    (0x34, 0x96),
    (0x1ee, 0x98),
    (0x7f03, 0x99),
    (0x20, 0x97),
    (0, 0x1c2),
    (0, 0x1c0),
    (0, 0x1c1),
    (0x7, 0x1c5),
    (0x45, 0x1c6),
    (0x8, 0x1c7),
];
const DP_PLL_CFG: &[(u32, usize)] = &[
    (0xf0, 0xa4),
    (0x18, 0xa5),
    (0x30b9, 0xa1),
    (0x21c, 0xb4),
    (0, 0xb5),
    (0x5, 0xb6),
    (0x35, 0xb8),
    (0x7f1e, 0xb9),
    (0x20, 0xb7),
    (0, 0x37),
    (0, 0x1d2),
    (0, 0x1d0),
    (0, 0x1d1),
    (0x6, 0x1d5),
    (0x45, 0x1d6),
    (0x8, 0x1d7),
    (0x100, 0x1d8),
    (0x7, 0x1d9),
    (0x4, 0x1da),
];

/// Per-PHY registers: PMA base, GRF bits and CRU clocks/resets.
struct Cfg {
    base: usize,
    conn_dir: (usize, u32),
    usb3tousb2_en: (usize, u32),
    external_psm: (usize, u32),
    pipe_status: (usize, u32),
    usb3otg_con1: usize,
    /// CLKSEL_CON for tcpdcore (mux [7:6], div [4:0]) and tcpdphy-ref
    /// (mux bit 15, div [12:8]).
    clksel: usize,
    /// CLKGATE_CON13 bits: tcpdphy-ref, tcpdcore.
    gate_ref: u32,
    gate_core: u32,
    /// SOFTRST_CON9 bits (pipe, uphy) and SOFTRST_CON20 bit (tcphy).
    rst_pipe: u32,
    rst_uphy: u32,
    rst_tcphy: u32,
}

fn cfg_for(phy: u8) -> Cfg {
    match phy {
        0 => Cfg {
            base: 0xff7c_0000,
            conn_dir: (0xe580, 0),
            usb3tousb2_en: (0xe580, 3),
            external_psm: (0xe588, 14),
            pipe_status: (0xe5c0, 0),
            usb3otg_con1: 0x2434,
            clksel: 0x100 + 64 * 4,
            gate_ref: 4,
            gate_core: 5,
            rst_pipe: 4,
            rst_uphy: 5,
            rst_tcphy: 12,
        },
        _ => Cfg {
            base: 0xff80_0000,
            conn_dir: (0xe58c, 0),
            usb3tousb2_en: (0xe58c, 3),
            external_psm: (0xe594, 14),
            pipe_status: (0xe5c0, 16),
            usb3otg_con1: 0x2444,
            clksel: 0x100 + 65 * 4,
            gate_ref: 6,
            gate_core: 7,
            rst_pipe: 12,
            rst_uphy: 13,
            rst_tcphy: 13,
        },
    }
}

const CRU_CLKGATE_CON13: usize = 0x300 + 13 * 4;
const CRU_SOFTRST_CON9: usize = 0x400 + 9 * 4;
const CRU_SOFTRST_CON20: usize = 0x400 + 20 * 4;
const CRU_GPLL_CON0: usize = 0x80;

fn set_bit(grf: &Mmio, (reg, bit): (usize, u32), on: bool) {
    grf.w32(reg, hiword(u32::from(on), 1, bit));
}

/// GPLL rate in Hz (integer mode).
fn gpll_hz(cru: &Mmio) -> u64 {
    let con0 = cru.r32(CRU_GPLL_CON0);
    let con1 = cru.r32(CRU_GPLL_CON0 + 4);
    let fbdiv = u64::from(con0 & 0xfff);
    let refdiv = u64::from(con1 & 0x3f).max(1);
    let post1 = u64::from((con1 >> 8) & 7).max(1);
    let post2 = u64::from((con1 >> 12) & 7).max(1);
    24_000_000 * fbdiv / refdiv / post1 / post2
}

/// Bring Type-C PHY `phy` up in USB 3 mode (`flip`: plug reversed) and
/// route the DWC3's SuperSpeed port to it. Must run before the DWC3 core
/// reset.
pub fn usb3_power_on(phy: u8, flip: bool) -> Result<(), String> {
    let c = cfg_for(phy);
    let cru = Mmio::map(CRU, 0x1000)?;
    let grf = Mmio::map(GRF, 0x10000)?;
    let pma = Mmio::map(c.base, 0x40000)?;

    // typec_phy_pre_init: all resets asserted, external PSM clock.
    cru.w32(CRU_SOFTRST_CON20, hiword(1, 1, c.rst_tcphy));
    cru.w32(CRU_SOFTRST_CON9, hiword(1, 1, c.rst_uphy) | hiword(1, 1, c.rst_pipe));
    set_bit(&grf, c.external_psm, true);
    set_bit(&grf, c.usb3tousb2_en, false);

    // Clocks: tcpdcore 50 MHz from GPLL, tcpdphy-ref 24 MHz.
    let gpll = gpll_hz(&cru);
    if gpll < 50_000_000 {
        return Err(format!("GPLL reads {gpll} Hz"));
    }
    let div = (gpll.div_ceil(50_000_000) - 1).min(31) as u32;
    cru.w32(c.clksel, hiword(3, 3, 6) | hiword(div, 0x1f, 0) | hiword(0, 1, 15) | hiword(0, 0x1f, 8));
    cru.w32(CRU_CLKGATE_CON13, hiword(0, 1, c.gate_ref) | hiword(0, 1, c.gate_core));
    info!(
        "Type-C PHY{phy}: tcpdcore {} MHz (GPLL {} MHz / {}), ref 24 MHz",
        gpll / u64::from(div + 1) / 1_000_000,
        gpll / 1_000_000,
        div + 1
    );

    // tcphy_phy_init(MODE_DFP_USB)
    cru.w32(CRU_SOFTRST_CON20, hiword(0, 1, c.rst_tcphy));
    thread::sleep(Duration::from_micros(100));
    set_bit(&grf, c.conn_dir, flip);
    // tcphy_dp_aux_set_flip
    let aux = pma.r32(TX_ANA_CTRL_REG_1);
    pma.w32(
        TX_ANA_CTRL_REG_1,
        if flip { aux & !AUXDA_POLARITY } else { aux | AUXDA_POLARITY },
    );

    // tcphy_cfg_24m
    pma.w32(PMA_CMN_CTRL1, 0x830);
    for i in 0..4 {
        pma.w32(lane(XCVR_DIAG_LANE_FCM_EN_MGN, i), 0x90);
        pma.w32(lane(TX_RCVDET_EN_TMR, i), 0x960);
        pma.w32(lane(TX_RCVDET_ST_TMR, i), 0x30);
    }
    let sel = pma.r32(CMN_DIAG_HSCLK_SEL);
    pma.w32(CMN_DIAG_HSCLK_SEL, (sel & !CLK_PLL_MASK) | CLK_PLL_CONFIG);

    for &(val, reg) in USB3_PLL_CFG {
        pma.w32(reg << 2, val);
    }
    pma.w32(DP_CLK_CTL, DP_PLL_CLOCK_ENABLE | DP_PLL_ENABLE | DP_PLL_DATA_RATE_RBR);
    for &(val, reg) in DP_PLL_CFG {
        pma.w32(reg << 2, val);
    }

    // USB 3 TX on lane 0, RX on lane 1, DP on lanes 2 and 3; reversed:
    // TX on 3, RX on 2, DP on 0 and 1.
    let (tx, rx, dp) = if flip { (3, 2, [0, 1]) } else { (0, 1, [2, 3]) };
    for (i, val) in [0x7799, 0x7798, 0x5098, 0x5098].iter().copied().enumerate() {
        pma.w32(lane(TX_PSC_A[i], tx), val);
    }
    pma.w32(lane(TX_TXCC_MGNFS_MULT_000, tx), 0);
    pma.w32(lane(XCVR_DIAG_BIDI_CTRL, tx), 0xbf);

    for (i, val) in [0xa6fd, 0xa6fd, 0xa410, 0x2410].iter().copied().enumerate() {
        pma.w32(lane(RX_PSC_A[i], rx), val);
    }
    pma.w32(lane(RX_PSC_CAL, rx), 0x23ff);
    pma.w32(lane(RX_SIGDET_HL_FILT_TMR, rx), 0x13);
    pma.w32(lane(RX_REE_CTRL_DATA_MASK, rx), 0x03e7);
    pma.w32(lane(RX_DIAG_SIGDET_TUNE, rx), 0x1004);
    pma.w32(lane(RX_PSC_RDY, rx), 0x2010);
    pma.w32(lane(XCVR_DIAG_BIDI_CTRL, rx), 0xfb);

    for n in dp {
        pma.w32(lane(XCVR_PSM_RCTRL, n), 0xbefc);
        for (i, val) in [0x6799, 0x6798, 0x98, 0x98].iter().copied().enumerate() {
            pma.w32(lane(TX_PSC_A[i], n), val);
        }
        for k in 0..8 {
            pma.w32(lane(TX_TXCC_MGNFS_MULT_000 + k, n), 0);
        }
        for reg in TX_TXCC_CPOST_MULT {
            pma.w32(lane(reg, n), 0);
        }
        pma.w32(lane(TX_TXCC_CAL_SCLR_MULT, n), 0x128);
        pma.w32(lane(TX_DIAG_TX_DRV, n), 0x400);
        let v = pma.r32(lane(XCVR_DIAG_PLLDRC_CTRL, n));
        pma.w32(lane(XCVR_DIAG_PLLDRC_CTRL, n), (v & 0x8fff) | 0x6000);
    }

    pma.w32(PMA_LANE_CFG, PIN_ASSIGN_D_F);
    pma.w32(DP_MODE_CTL, DP_MODE_ENTER_A2);

    cru.w32(CRU_SOFTRST_CON9, hiword(0, 1, c.rst_uphy));
    let start = Instant::now();
    while pma.r32(PMA_CMN_CTRL1) & CMN_READY == 0 {
        if start.elapsed() > Duration::from_millis(100) {
            return Err(format!(
                "PMA not ready (PMA_CMN_CTRL1 {:#x})",
                pma.r32(PMA_CMN_CTRL1)
            ));
        }
        thread::sleep(Duration::from_micros(10));
    }
    cru.w32(CRU_SOFTRST_CON9, hiword(0, 1, c.rst_pipe));

    // rockchip_usb3_phy_power_on: wait for the PIPE interface.
    let start = Instant::now();
    while grf.r32(c.pipe_status.0) & (1 << c.pipe_status.1) != 0 {
        if start.elapsed() > Duration::from_millis(100) {
            return Err(format!(
                "PIPE not ready (GRF {:#x} = {:#x})",
                c.pipe_status.0,
                grf.r32(c.pipe_status.0)
            ));
        }
        thread::sleep(Duration::from_micros(20));
    }
    // Enable the USB 3 host port.
    set_bit(&grf, c.usb3tousb2_en, false);
    grf.w32(c.usb3otg_con1, hiword(0, 1, 0) | hiword(1, 1, 12));
    info!(
        "Type-C PHY{phy}: USB 3 ready in {} us (PMA_CMN_CTRL1 {:#x})",
        start.elapsed().as_micros(),
        pma.r32(PMA_CMN_CTRL1)
    );
    Ok(())
}

pub(crate) mod dp;

/// The orientation worker owns both USB setup and the DP subset of
/// PHY0. Keep these views local to that worker for the duration of use.
pub(crate) struct DisplayPhy {
    pma: Mmio,
    grf: Mmio,
}

impl DisplayPhy {
    pub(crate) fn map() -> Result<Self, String> {
        Ok(Self {
            pma: Mmio::map(cfg_for(0).base, 0x40000)?,
            grf: Mmio::map(GRF, 0x10000)?,
        })
    }
}

impl dp::Registers for DisplayPhy {
    fn read(&self, index: usize) -> u32 {
        self.pma.r32(index << 2)
    }
    fn write(&self, index: usize, value: u32) {
        self.pma.w32(index << 2, value);
    }
    fn route_to_phy0(&self) {
        // GRF_SOC_CON26[3] UPHY_DP_SEL. Leave the USB route alone.
        self.grf.w32(0x6268, hiword(0, 1, 3));
    }
    fn delay(&self, delay: Duration) {
        thread::sleep(delay);
    }
}
