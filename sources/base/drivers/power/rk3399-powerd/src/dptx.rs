//! RK3399 Cadence DP clock and reset ownership. The transmitter runs
//! only while a root driver holds the power scheme file open. The video
//! protocol, firmware and link training are outside the PD polling loop.
//!
//! RK3399 TRM v1.4 Part 1, CRU_CLKSEL_CON46, CRU_CLKGATE_CON11/29,
//! CRU_SOFTRST_CON15/20, GRF_SOC_CON26 and PMU_BUS_IDLE_*.

use crate::mmio::Mmio;

#[path = "dptx/panel.rs"]
mod panel;

const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;
const PMU: usize = 0xff31_0000;
const CORE: usize = 0x1b8;
const GATE11: usize = 0x32c;
const GATE29: usize = 0x374;
const RESET15: usize = 0x43c;
const RESET20: usize = 0x450;
const SOC26: usize = 0x6268;
const HPD: u32 = 3 << 12;
const HDCP_DOMAIN: u32 = 1 << 24;
const HDCP_BUS: u32 = 1 << 11;

// DP core, HDCP bus clocks, their NoC gates, PCLK_DP_CTRL and PCLK_VIO_GRF.
// Do not change any shared PLL or the USB pipe/PHY reset lines.
const CLOCKS: [(usize, u32); 5] = [
    (CORE, 0xdf),
    (GATE11, 0x1508),
    (GATE29, 0x10b8),
    (RESET15, 1 << 13),
    (RESET20, (1 << 8) | (1 << 10)),
];

fn masked(bank: &Mmio, reg: usize, mask: u32, value: u32) {
    bank.w32(reg, (mask << 16) | (value & mask));
}

fn domain_ready(pmu: &Mmio) -> bool {
    (pmu.r32(0x14) | pmu.r32(0x18)) & HDCP_DOMAIN == 0
        && (pmu.r32(0x60) | pmu.r32(0x64) | pmu.r32(0x68)) & HDCP_BUS == 0
}

/// Use a locked, integer-mode PLL with an exact 100 MHz divider. Try
/// GPLL, CPLL and NPLL in that order. The firmware takes whole MHz.
fn clock(cru: &Mmio) -> Option<u32> {
    for (base, select) in [(0x80, 2), (0x60, 1), (0xa0, 0)] {
        let mode = cru.r32(base + 12);
        if mode & 0x309 != 0x108 || cru.r32(base + 8) & (1 << 31) == 0 {
            continue;
        }
        let fb = cru.r32(base) & 0xfff;
        let con1 = cru.r32(base + 4);
        let divider = (con1 & 63) * ((con1 >> 8) & 7) * ((con1 >> 12) & 7);
        if divider == 0 || (24 * fb) % (100 * divider) != 0 {
            continue;
        }
        let divisor = 24 * fb / (100 * divider);
        if (1..=32).contains(&divisor) {
            return Some((select << 6) | (divisor - 1));
        }
    }
    None
}

pub struct Transmitter {
    cru: Mmio,
    grf: Mmio,
    saved: [u32; CLOCKS.len()],
    hpd: Option<u32>,
    panel: Option<panel::Panel>,
    pub session: u64,
    // Keep direct sys suspend requests out until Drop has restored
    // the panel, hot-plug signal and all shared clocks.
    _hold: common::resume::SuspendGuard,
}

impl Transmitter {
    pub fn open(session: u64, lock: &common::resume::SuspendLock) -> Result<Self, String> {
        let hold = lock.hold().map_err(|e| format!("suspend inhibition: {e}"))?;
        let pmu = Mmio::map(PMU, 0x100, false)?;
        if !domain_ready(&pmu) {
            return Err("HDCP domain is powered down or its bus is idle".into());
        }
        let cru = Mmio::map(CRU, 0x500, true)?;
        let grf = Mmio::map(GRF, 0x7000, true)?;
        let select = clock(&cru).ok_or("no locked 100 MHz DP clock source")?;
        let saved = CLOCKS.map(|(reg, mask)| cru.r32(reg) & mask);
        masked(&cru, GATE11, 1 << 8, 1 << 8);
        masked(&cru, CORE, 0xdf, select);
        masked(&cru, GATE11, 0x1508, 0);
        masked(&cru, GATE29, 0x10b8, 0);
        let mut tx = Self {
            _hold: hold,
            hpd: None,
            panel: None,
            session,
            cru,
            grf,
            saved,
        };
        if tx.cru.r32(CORE) & 0xdf != select
            || tx.cru.r32(GATE11) & 0x1508 != 0
            || tx.cru.r32(GATE29) & 0x10b8 != 0
            || !domain_ready(&pmu)
        {
            return Err("DP clock or bus not ready".into());
        }
        tx.hpd = Some(tx.grf.r32(SOC26) & HPD);
        // Pulse the core, UPHY0_DPTX and UPHY0_APB resets from the DT.
        for assert in [true, false] {
            for (reg, bit) in [(RESET15, 13), (RESET20, 8), (RESET20, 10)] {
                masked(&tx.cru, reg, 1 << bit, u32::from(assert) << bit);
            }
        }
        if tx.cru.r32(RESET15) & 0x2000 != 0 || tx.cru.r32(RESET20) & 0x500 != 0 {
            return Err("DP reset still asserted".into());
        }
        Ok(tx)
    }

    pub fn describe(&self) -> String {
        let mut text = format!("dp_session={}\ncore_mhz=100\n", self.session);
        if let Some(panel) = &self.panel {
            text.push_str(&panel.describe());
        }
        text
    }

    pub fn inspect_panel(&mut self) -> Result<(), String> {
        if self.panel.is_some() {
            return Err("panel already inspected".into());
        }
        self.panel = Some(panel::Panel::inspect(&self.cru)?);
        Ok(())
    }

    pub fn mirror(&mut self, positive: u8) -> Result<(), String> {
        if self.grf.r32(SOC26) & HPD != HPD {
            return Err("HPD is low".into());
        }
        self.panel
            .as_mut()
            .ok_or("inspect panel first")?
            .mirror(&self.cru, &self.grf, positive)
    }

    pub fn observe(&mut self, session: Option<u64>) {
        if self.session != 0 && session != Some(self.session) {
            self.session = 0;
            self.hpd(false);
        }
    }

    /// The USB-C connector carries HPD in Status/Attention VDMs.
    /// Forward it only once the driver has acquired the two PHY lanes.
    pub fn hpd(&mut self, high: bool) {
        if !high {
            if let Some(mut panel) = self.panel.take() {
                panel.restore(&self.grf);
            }
        }
        masked(&self.grf, SOC26, HPD, if high { HPD } else { 2 << 12 });
    }
}

impl Drop for Transmitter {
    fn drop(&mut self) {
        if let Some(saved) = self.hpd {
            self.hpd(false);
            masked(&self.cru, RESET15, 1 << 13, 1 << 13);
            masked(&self.grf, SOC26, HPD, saved);
        }
        masked(&self.cru, GATE11, 1 << 8, 1 << 8);
        for ((reg, mask), value) in CLOCKS.into_iter().zip(self.saved) {
            masked(&self.cru, reg, mask, value);
        }
    }
}
