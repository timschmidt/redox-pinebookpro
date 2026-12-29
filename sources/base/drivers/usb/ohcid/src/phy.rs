//! On RK3399 even a revision read can stall the bus indefinitely when
//! the USB2 UTMI clock is off. Bring the host PHY back before either
//! member of the EHCI/OHCI pair accesses its controller.
//!
//! See Linux clk-rk3399.c (SCLK_USB2PHY{0,1}_REF) and
//! phy-rockchip-inno-usb2.c (rk3399_phy_cfgs, host port phy_sus).

use common::io::MmioRegion;

const CRU_CLKGATE_CON6: usize = 0xff76_0318;
const GRF: usize = 0xff77_0000;

#[derive(Clone, Copy, Debug)]
pub struct HostPhy {
    gate: u32,
    control: usize,
}

impl HostPhy {
    pub fn rk3399(phys: usize) -> Option<Self> {
        let (bit, offset) = match phys {
            0xfe38_0000 | 0xfe3a_0000 => (5, 0xe458),
            0xfe3c_0000 | 0xfe3e_0000 => (6, 0xe468),
            _ => return None,
        };
        Some(Self {
            gate: 1 << bit,
            control: GRF + offset,
        })
    }

    pub fn power_on(self) -> Result<(), String> {
        let clock = MmioRegion::map(CRU_CLKGATE_CON6, 4, true)?;
        let port = MmioRegion::map(self.control, 4, true)?;

        // The upper halfword selects the bits changed by each write.
        // The reference clock and GRF page are shared with other ports.
        if clock.r32(0) & self.gate != 0 {
            clock.w32(0, self.gate << 16);
            if clock.r32(0) & self.gate != 0 {
                return Err("USB2 PHY reference clock is gated".into());
            }
        }
        // PHY_SUS = 1 suspends the port, 2 selects normal operation.
        port.w32(0, (3 << 16) | 2);
        if port.r32(0) & 3 != 2 {
            return Err(format!(
                "USB2 PHY at {:#x} is still suspended",
                self.control
            ));
        }
        // Each companion must wait even if the other just did the write.
        std::thread::sleep(std::time::Duration::from_millis(2));
        Ok(())
    }
}
