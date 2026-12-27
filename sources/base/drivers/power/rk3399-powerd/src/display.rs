//! Bring the Pinebook Pro panel back after a system suspend.
//!
//! TF-A powers down the VO and EDP domains while suspended, so VOPL and the
//! eDP transmitter lose their registers (GRF and CRU keep theirs). There is
//! no native display driver: U-Boot set the panel up and the framebuffer
//! driver only uses the resulting scanout buffer. Before suspending, the
//! VOPL registers are saved; afterwards they are written back and U-Boot's
//! eDP sequence (rk_edp_probe: analog setup, AUX, link training, video
//! configuration) is replayed.

use std::thread;
use std::time::{Duration, Instant};

use log::{info, warn};

use crate::mmio::Mmio;

const VOPL_BASE: usize = 0xff8f_0000;
const VOP_LEN: usize = 0x400;
const EDP_BASE: usize = 0xff97_0000;
const EDP_LEN: usize = 0x1000;

const VOP_REG_CFG_DONE: usize = 0x0;
const VOP_VERSION: usize = 0x4;
const VOP_SYS_CTRL: usize = 0x8;
const VOP_STANDBY: u32 = 1 << 22;
/// Interrupt status/clear registers are not restored.
const VOP_INTR: std::ops::Range<usize> = 0x280..0x2b0;

// eDP transmitter registers (U-Boot rk_edp.h).
const FUNC_EN_1: usize = 0x18;
const FUNC_EN_2: usize = 0x1c;
const VIDEO_CTL_1: usize = 0x20;
const VIDEO_CTL_8: usize = 0x3c;
const VIDEO_CTL_10: usize = 0x44;
const PLL_REG_1: usize = 0xfc;
const SSC_REG: usize = 0x104;
const TX_COMMON: usize = 0x114;
const DP_AUX: usize = 0x120;
const DP_BIAS: usize = 0x124;
const DP_PD: usize = 0x12c;
const DP_RESERV2: usize = 0x134;
const ANALOG_CTL_2: usize = 0x374;
const COMMON_INT_STA_1: usize = 0x3c4;
const COMMON_INT_STA_2: usize = 0x3c8;
const COMMON_INT_STA_3: usize = 0x3cc;
const COMMON_INT_STA_4: usize = 0x3d0;
const DP_INT_STA: usize = 0x3dc;
const COMMON_INT_MASK: [usize; 4] = [0x3e0, 0x3e4, 0x3e8, 0x3ec];
const INT_STA_MASK: usize = 0x3f8;
const INT_CTL: usize = 0x3fc;
const SYS_CTL_1: usize = 0x600;
const SYS_CTL_2: usize = 0x604;
const SYS_CTL_3: usize = 0x608;
const SYS_CTL_4: usize = 0x60c;
const LINK_BW_SET: usize = 0x680;
const LANE_COUNT_SET: usize = 0x684;
const TRAINING_PTN_SET: usize = 0x688;
const LN_TRN: usize = 0x68c;
const HW_LT: usize = 0x6a0;
const DEBUG_CTL: usize = 0x6c0;
const N_VID: [usize; 3] = [0x70c, 0x710, 0x714];
const AUX_CH_DEFER: usize = 0x788;
const BUF_DATA_CTL: usize = 0x790;
const AUX_CH_CTL_1: usize = 0x794;
const AUX_ADDR: [usize; 3] = [0x798, 0x79c, 0x7a0];
const AUX_CH_CTL_2: usize = 0x7a4;
const BUF_DATA: usize = 0x7c0;
const PLL_REG_2: usize = 0x9e4;
const PLL_REG_3: usize = 0x9e8;
const PLL_REG_5: usize = 0xa00;

fn wait(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if cond() {
            return true;
        }
        thread::yield_now();
    }
    cond()
}

pub struct Display {
    vop: Mmio,
    edp: Mmio,
    saved: Vec<(usize, u32)>,
}

impl Display {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            vop: Mmio::map(VOPL_BASE, VOP_LEN, true)?,
            edp: Mmio::map(EDP_BASE, EDP_LEN, true)?,
            saved: Vec::new(),
        })
    }

    fn set(&self, mmio: &Mmio, off: usize, bits: u32) {
        mmio.w32(off, mmio.r32(off) | bits);
    }

    fn clear(&self, mmio: &Mmio, off: usize, bits: u32) {
        mmio.w32(off, mmio.r32(off) & !bits);
    }

    /// Save VOPL's registers if it is scanning out (U-Boot left it on).
    pub fn save(&mut self) {
        self.saved.clear();
        let ctrl = self.vop.r32(VOP_SYS_CTRL);
        if ctrl & VOP_STANDBY != 0 || self.vop.r32(VOP_VERSION) == 0 {
            info!("display: VOPL not active (SYS_CTRL {ctrl:#x}), not saving");
            return;
        }
        self.saved = (0..VOP_LEN)
            .step_by(4)
            .filter(|o| *o != VOP_REG_CFG_DONE && *o != VOP_VERSION && !VOP_INTR.contains(o))
            .map(|o| (o, self.vop.r32(o)))
            .collect();
    }

    /// Restore VOPL and retrain the eDP link. Does nothing if the
    /// registers survived (no power-down) or nothing was saved.
    pub fn restore(&self) {
        if self.saved.is_empty() {
            return;
        }
        let ctrl = self.saved.iter().find(|(o, _)| *o == VOP_SYS_CTRL).map(|(_, v)| *v);
        if Some(self.vop.r32(VOP_SYS_CTRL)) == ctrl && self.edp.r32(SYS_CTL_3) & 0x4 == 0 {
            info!("display: registers kept, nothing to restore");
            return;
        }
        // Write everything back in standby, then leave standby.
        for &(off, val) in &self.saved {
            let val = if off == VOP_SYS_CTRL { val | VOP_STANDBY } else { val };
            self.vop.w32(off, val);
        }
        self.vop.w32(VOP_REG_CFG_DONE, 1);
        thread::sleep(Duration::from_millis(30));
        self.clear(&self.vop, VOP_SYS_CTRL, VOP_STANDBY);
        self.vop.w32(VOP_REG_CFG_DONE, 1);
        match self.edp_init() {
            Ok(()) => info!("display: restored"),
            Err(err) => warn!("display: eDP restore failed: {err}"),
        }
    }

    fn aux(&self, addr: u32, write: Option<&[u8]>, read: &mut [u8]) -> Result<(), String> {
        let e = &self.edp;
        let n = write.map_or(read.len(), <[u8]>::len);
        for _ in 0..10 {
            e.w32(BUF_DATA_CTL, 0x80);
            e.w32(AUX_ADDR[0], addr & 0xff);
            e.w32(AUX_ADDR[1], (addr >> 8) & 0xff);
            e.w32(AUX_ADDR[2], (addr >> 16) & 0xf);
            if let Some(data) = write {
                for (i, b) in data.iter().enumerate() {
                    e.w32(BUF_DATA + 4 * i, u32::from(*b));
                }
            }
            e.w32(AUX_CH_CTL_1, ((n as u32 - 1) << 4) | 0x8 | u32::from(write.is_none()));
            self.set(e, AUX_CH_CTL_2, 0x1);
            if !wait(Duration::from_millis(20), || e.r32(AUX_CH_CTL_2) & 1 == 0) {
                continue;
            }
            if !wait(Duration::from_millis(10), || e.r32(DP_INT_STA) & 0x2 != 0) {
                continue;
            }
            e.w32(DP_INT_STA, 0x2);
            let st = e.r32(DP_INT_STA);
            if st & 0x1 != 0 {
                e.w32(DP_INT_STA, 0x1);
                continue;
            }
            if st & 0xf != 0 {
                continue;
            }
            if write.is_none() {
                for (i, b) in read.iter_mut().enumerate() {
                    *b = e.r32(BUF_DATA + 4 * i) as u8;
                }
            }
            return Ok(());
        }
        Err(format!(
            "AUX {} at {addr:#x} failed",
            if write.is_some() { "write" } else { "read" }
        ))
    }

    fn aux_read<const N: usize>(&self, addr: u32) -> Result<[u8; N], String> {
        let mut buf = [0; N];
        self.aux(addr, None, &mut buf)?;
        Ok(buf)
    }

    fn aux_write(&self, addr: u32, data: &[u8]) -> Result<(), String> {
        self.aux(addr, Some(data), &mut [])
    }

    fn edp_init(&self) -> Result<(), String> {
        let e = &self.edp;
        // Hot plug detect, else force it.
        if !wait(Duration::from_millis(200), || e.r32(SYS_CTL_3) & 0x40 != 0) {
            self.set(e, SYS_CTL_3, 0x30);
        }
        e.w32(ANALOG_CTL_2, 0x8);
        e.w32(PLL_REG_1, 0x1);
        e.w32(PLL_REG_2, 0x95);
        e.w32(PLL_REG_3, 0x40);
        e.w32(PLL_REG_5, 0x22);
        e.w32(SSC_REG, 0x19);
        e.w32(TX_COMMON, 0x87);
        e.w32(DP_AUX, 0x3);
        e.w32(DP_BIAS, 0x46);
        e.w32(DP_RESERV2, 0x55);
        e.w32(INT_CTL, 0x3);
        for (reg, val) in [
            (COMMON_INT_STA_1, 0xff),
            (COMMON_INT_STA_2, 0x4f),
            (COMMON_INT_STA_3, 0xff),
            (COMMON_INT_STA_4, 0x27),
            (DP_INT_STA, 0x7f),
        ] {
            e.w32(reg, val);
        }
        for reg in COMMON_INT_MASK.into_iter().chain([INT_STA_MASK]) {
            e.w32(reg, 0);
        }
        self.clear(e, FUNC_EN_1, 0x1);
        e.w32(DP_PD, 0);
        e.w32(COMMON_INT_STA_1, 0x40);
        self.clear(e, DEBUG_CTL, 0xc);
        if !wait(Duration::from_millis(20), || e.r32(DEBUG_CTL) & 0x10 != 0) {
            warn!("display: eDP PLL not locked");
        }
        self.clear(e, FUNC_EN_2, 0x87);
        e.w32(DP_INT_STA, 0x4);
        self.set(e, FUNC_EN_2, 0x4);
        e.w32(AUX_CH_DEFER, 0x81);
        self.clear(e, FUNC_EN_2, 0x4);

        let [rev, rate, lanes] = self.aux_read::<3>(0x0)?;
        let lanes = usize::from(lanes & 0x1f).clamp(1, 4);
        if rev >= 0x11 {
            let [p] = self.aux_read::<1>(0x600)?;
            self.aux_write(0x600, &[(p & !3) | 1])?;
            thread::sleep(Duration::from_millis(1));
        }
        self.aux_write(0x100, &[rate, lanes as u8])?;
        e.w32(LINK_BW_SET, u32::from(rate));
        e.w32(LANE_COUNT_SET, lanes as u32);

        let lane_status = |s: &[u8; 6], l: usize| (s[l >> 1] >> ((l & 1) * 4)) & 0xf;
        let adjust = |s: &[u8; 6]| {
            let (mut v, mut p) = (0u8, 0u8);
            for l in 0..lanes {
                let a = s[4 + (l >> 1)];
                v = v.max((a >> if l & 1 != 0 { 4 } else { 0 }) & 3);
                p = p.max(((a >> if l & 1 != 0 { 6 } else { 2 }) & 3) << 3);
            }
            if v >= 3 {
                v |= 0x4;
            }
            if p >= 0x18 {
                p |= 0x20;
            }
            [v | p; 4]
        };
        let set_train = |ts: &[u8; 4]| -> Result<(), String> {
            for (l, t) in ts.iter().enumerate().take(lanes) {
                e.w32(LN_TRN + 4 * l, u32::from(*t));
            }
            self.aux_write(0x103, &ts[..lanes])
        };

        // Clock recovery.
        e.w32(TRAINING_PTN_SET, 1);
        self.aux_write(0x102, &[1])?;
        let (mut ts, mut tries, mut volt, mut cr) = ([0u8; 4], 0, 0xffu8, false);
        loop {
            set_train(&ts)?;
            thread::sleep(Duration::from_millis(1));
            let s = self.aux_read::<6>(0x202)?;
            if (0..lanes).all(|l| lane_status(&s, l) & 1 != 0) {
                cr = true;
                break;
            }
            if (0..lanes).all(|l| ts[l] & 0x4 != 0) {
                break;
            }
            if ts[0] & 3 == volt {
                tries += 1;
                if tries == 5 {
                    break;
                }
            } else {
                tries = 0;
            }
            volt = ts[0] & 3;
            ts = adjust(&s);
        }
        // Channel equalisation.
        e.w32(TRAINING_PTN_SET, 2);
        self.aux_write(0x102, &[2])?;
        let mut eq = false;
        for _ in 0..5 {
            set_train(&ts)?;
            thread::sleep(Duration::from_micros(400));
            let s = self.aux_read::<6>(0x202)?;
            if s[2] & 1 != 0 && (0..lanes).all(|l| lane_status(&s, l) & 7 == 7) {
                eq = true;
                break;
            }
            ts = adjust(&s);
        }
        info!(
            "display: eDP rate {rate:#x} x{lanes}: clock recovery {cr}, equalisation {eq}, swing/pre-emphasis {:#x}",
            ts[0]
        );
        e.w32(HW_LT, 0x1);
        wait(Duration::from_millis(10), || e.r32(HW_LT) & 1 == 0);

        // Video (rk_edp_init_video, rk_edp_config_video).
        e.w32(COMMON_INT_STA_1, 0x8a);
        e.w32(SYS_CTL_2, 0x41);
        e.w32(VIDEO_CTL_8, 0x20);
        self.clear(e, FUNC_EN_1, 0x60);
        let clock_on = || {
            e.w32(SYS_CTL_1, e.r32(SYS_CTL_1));
            if e.r32(SYS_CTL_1) & 0x4 == 0 {
                return false;
            }
            e.w32(SYS_CTL_2, e.r32(SYS_CTL_2));
            e.r32(SYS_CTL_2) & 0x4 == 0
        };
        if !wait(Duration::from_millis(100), clock_on) {
            warn!("display: no eDP video clock");
        }
        self.clear(e, SYS_CTL_4, 0x4);
        e.w32(N_VID[0], 0);
        e.w32(N_VID[1], 0x80);
        e.w32(N_VID[2], 0);
        self.clear(e, VIDEO_CTL_10, 0x10);
        self.clear(e, VIDEO_CTL_1, 0x40);
        self.set(e, VIDEO_CTL_1, 0x80);
        let stream = || {
            e.w32(SYS_CTL_3, e.r32(SYS_CTL_3));
            e.r32(SYS_CTL_3) & 0x4 == 0
        };
        if wait(Duration::from_millis(100), stream) {
            Ok(())
        } else {
            Err(format!("video stream not valid (SYS_CTL_3 {:#x})", e.r32(SYS_CTL_3)))
        }
    }
}
