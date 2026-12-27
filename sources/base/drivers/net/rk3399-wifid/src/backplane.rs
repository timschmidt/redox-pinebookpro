//! Silicon backplane access through SDIO function 1.
//!
//! Function 1 exposes a 32 KiB window of the chip's 32-bit backplane. The
//! window base (bits 31:15) is set through SBADDRLOW/MID/HIGH, and an
//! access to window offset `addr & 0x7fff` with bit 15 (2/4-byte flag) set
//! performs a 32-bit backplane access.
//!
//! References: Linux brcmfmac bcmsdh.c (brcmf_sdiod_set_backplane_window,
//! brcmf_sdiod_readl/writel, brcmf_sdiod_ramrw), sdio.h.

use log::debug;

use crate::sdio::{SdioHost, SdioResult};

pub const SBSDIO_FUNC1_SBADDRLOW: u32 = 0x1000a;
pub const SBSDIO_FUNC1_SBADDRMID: u32 = 0x1000b;
pub const SBSDIO_FUNC1_SBADDRHIGH: u32 = 0x1000c;
pub const SBSDIO_FUNC1_CHIPCLKCSR: u32 = 0x1000e;

const SB_OFT_ADDR_MASK: u32 = 0x07fff;
const SB_ACCESS_2_4B_FLAG: u32 = 0x08000;
const SB_WINDOW_MASK: u32 = !SB_OFT_ADDR_MASK;

pub const FUNC1: u32 = 1;
pub const FUNC2: u32 = 2;

pub struct Backplane {
    pub sdio: SdioHost,
    window: Option<u32>,
}

impl Backplane {
    pub fn new(sdio: SdioHost) -> Self {
        Self { sdio, window: None }
    }

    fn set_window(&mut self, addr: u32) -> SdioResult<()> {
        let base = addr & SB_WINDOW_MASK;
        if self.window == Some(base) {
            return Ok(());
        }
        // Write only the bytes that change, like Linux.
        let old = self.window.map_or(!base, |w| w);
        let regs = [
            SBSDIO_FUNC1_SBADDRLOW,
            SBSDIO_FUNC1_SBADDRMID,
            SBSDIO_FUNC1_SBADDRHIGH,
        ];
        for (i, reg) in regs.iter().enumerate() {
            let shift = 8 * (i as u32 + 1);
            let v = (base >> shift) as u8;
            if (old >> shift) as u8 != v {
                self.sdio.write8(FUNC1, *reg, v)?;
            }
        }
        debug!("backplane window {base:#010x}");
        self.window = Some(base);
        Ok(())
    }

    /// Linux points the window at ChipCommon for F2 frame transfers.
    pub fn set_window_for_f2(&mut self) -> SdioResult<()> {
        self.set_window(crate::chip::SI_ENUM_BASE)
    }

    pub fn read32(&mut self, addr: u32) -> SdioResult<u32> {
        self.set_window(addr)?;
        let mut b = [0u8; 4];
        let off = (addr & SB_OFT_ADDR_MASK) | SB_ACCESS_2_4B_FLAG;
        self.sdio.read_ext(FUNC1, off, true, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    pub fn write32(&mut self, addr: u32, val: u32) -> SdioResult<()> {
        self.set_window(addr)?;
        let off = (addr & SB_OFT_ADDR_MASK) | SB_ACCESS_2_4B_FLAG;
        self.sdio.write_ext(FUNC1, off, true, &val.to_le_bytes())
    }

    /// Bulk read/write of backplane memory, split at window boundaries and
    /// into chunks the host can do in one CMD53.
    pub fn ram_read(&mut self, mut addr: u32, buf: &mut [u8]) -> SdioResult<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.chunk(addr, buf.len() - done);
            self.set_window(addr)?;
            let off = (addr & SB_OFT_ADDR_MASK) | SB_ACCESS_2_4B_FLAG;
            self.sdio
                .read_ext(FUNC1, off, true, &mut buf[done..done + n])?;
            done += n;
            addr += n as u32;
        }
        Ok(())
    }

    pub fn ram_write(&mut self, mut addr: u32, buf: &[u8]) -> SdioResult<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.chunk(addr, buf.len() - done);
            self.set_window(addr)?;
            let off = (addr & SB_OFT_ADDR_MASK) | SB_ACCESS_2_4B_FLAG;
            self.sdio
                .write_ext(FUNC1, off, true, &buf[done..done + n])?;
            done += n;
            addr += n as u32;
        }
        Ok(())
    }

    /// Largest transfer at `addr` that stays in the window and is either a
    /// whole number of F1 blocks or a single byte-mode transfer.
    fn chunk(&self, addr: u32, left: usize) -> usize {
        let in_window = (SB_OFT_ADDR_MASK + 1 - (addr & SB_OFT_ADDR_MASK)) as usize;
        let n = left.min(in_window);
        let bs = self.sdio.block_size(FUNC1);
        if bs > 0 && n >= bs {
            (n / bs * bs).min(bs * 511)
        } else {
            n.min(512)
        }
    }
}
