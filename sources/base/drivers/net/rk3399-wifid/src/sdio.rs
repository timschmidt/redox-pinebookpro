//! SDIO host on the Synopsys DesignWare dw_mshc (RK3399 SDIO0), PIO mode,
//! polled.
//!
//! References: Linux drivers/mmc/host/dw_mmc.{c,h}, drivers/mmc/core/sdio.c,
//! sdio_ops.c and include/linux/mmc/sdio.h. Register offsets and bits match
//! dw_mmc.h; the controller parts mirror base/drivers/storage/rk3399-mmcd.

use std::time::Duration;

use log::{info, warn};

use crate::hw::{poll_until, sleep_ms, Deadline, Mmio};

// dw_mshc registers
const CTRL: usize = 0x000;
const PWREN: usize = 0x004;
const CLKDIV: usize = 0x008;
const CLKSRC: usize = 0x00c;
const CLKENA: usize = 0x010;
const TMOUT: usize = 0x014;
const CTYPE: usize = 0x018;
const BLKSIZ: usize = 0x01c;
const BYTCNT: usize = 0x020;
const INTMASK: usize = 0x024;
const CMDARG: usize = 0x028;
const CMD: usize = 0x02c;
const RESP0: usize = 0x030;
const RINTSTS: usize = 0x044;
const STATUS: usize = 0x048;
const FIFOTH: usize = 0x04c;
const VERID: usize = 0x06c;
const HCON: usize = 0x070;
const UHS_REG: usize = 0x074;
const BMOD: usize = 0x080;
const IDSTS: usize = 0x08c;
const IDINTEN: usize = 0x090;
const DATA_OFFSET: usize = 0x100;
const DATA_240A_OFFSET: usize = 0x200;
const DW_MMC_240A: u32 = 0x240a;

const CTRL_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;
const CTRL_INT_ENABLE: u32 = 1 << 4;
const CTRL_DMA_ENABLE: u32 = 1 << 5;
const CTRL_USE_IDMAC: u32 = 1 << 25;
const CTRL_ALL_RESET: u32 = CTRL_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET;

const CLKEN_ENABLE: u32 = 1 << 0;
const CTYPE_4BIT: u32 = 1 << 0;

/// SDIO card interrupt. Rockchip's dw_mshc numbers SDIO interrupts from
/// bit 24 (Linux: `sdio_id0 = 8` in dw_mmc-rockchip), not bit 16.
pub const INT_SDIO: u32 = 1 << 24;
const INT_EBE: u32 = 1 << 15;
const INT_SBE: u32 = 1 << 13;
const INT_HLE: u32 = 1 << 12;
const INT_FRUN: u32 = 1 << 11;
const INT_HTO: u32 = 1 << 10;
const INT_DRTO: u32 = 1 << 9;
const INT_RTO: u32 = 1 << 8;
const INT_DCRC: u32 = 1 << 7;
const INT_RCRC: u32 = 1 << 6;
const INT_RXDR: u32 = 1 << 5;
const INT_TXDR: u32 = 1 << 4;
const INT_DTO: u32 = 1 << 3;
const INT_CMD_DONE: u32 = 1 << 2;
const INT_RE: u32 = 1 << 1;
const INT_DATA_ERR: u32 = INT_EBE | INT_SBE | INT_FRUN | INT_HTO | INT_DRTO | INT_DCRC;
/// Everything except the SDIO card interrupt, which is level-like and
/// handled separately.
const INT_ALL_BUT_SDIO: u32 = 0xffff;

const CMD_START: u32 = 1 << 31;
const CMD_USE_HOLD_REG: u32 = 1 << 29;
const CMD_UPD_CLK: u32 = 1 << 21;
const CMD_INIT: u32 = 1 << 15;
const CMD_PRV_DAT_WAIT: u32 = 1 << 13;
const CMD_DAT_WR: u32 = 1 << 10;
const CMD_DAT_EXP: u32 = 1 << 9;
const CMD_RESP_CRC: u32 = 1 << 8;
const CMD_RESP_EXP: u32 = 1 << 6;

const STATUS_BUSY: u32 = 1 << 9;
fn status_fifo_count(status: u32) -> usize {
    ((status >> 17) & 0x1fff) as usize
}

const BMOD_SWRESET: u32 = 1 << 0;

// SDIO commands
const SD_IO_SEND_OP_COND: u32 = 5;
const SD_SEND_RELATIVE_ADDR: u32 = 3;
const MMC_SELECT_CARD: u32 = 7;
const SD_IO_RW_DIRECT: u32 = 52;
const SD_IO_RW_EXTENDED: u32 = 53;

// R5 response flags (bits 15:8)
const R5_COM_CRC_ERROR: u32 = 1 << 15;
const R5_ILLEGAL_COMMAND: u32 = 1 << 14;
const R5_ERROR: u32 = 1 << 11;
const R5_FUNCTION_NUMBER: u32 = 1 << 9;
const R5_OUT_OF_RANGE: u32 = 1 << 8;
const R5_ERRORS: u32 =
    R5_COM_CRC_ERROR | R5_ILLEGAL_COMMAND | R5_ERROR | R5_FUNCTION_NUMBER | R5_OUT_OF_RANGE;

// CCCR registers (function 0)
pub const CCCR_CCCR: u32 = 0x00;
pub const CCCR_IOEX: u32 = 0x02;
pub const CCCR_IORX: u32 = 0x03;
pub const CCCR_IENX: u32 = 0x04;
pub const CCCR_ABORT: u32 = 0x06;
pub const CCCR_IF: u32 = 0x07;
pub const CCCR_CAPS: u32 = 0x08;
pub const CCCR_CIS: u32 = 0x09;
pub const CCCR_SPEED: u32 = 0x13;

const CCCR_CAP_LSC: u8 = 0x40;
const CCCR_CAP_4BLS: u8 = 0x80;
const CCCR_SPEED_SHS: u8 = 0x01;
const CCCR_SPEED_EHS: u8 = 0x02;
const CCCR_IF_BUS_WIDTH_4: u8 = 0x02;
const CCCR_IF_BUS_WIDTH_MASK: u8 = 0x03;

/// Function Basic Registers of function `f`: block size at +0x10/+0x11.
const fn fbr_base(f: u32) -> u32 {
    f * 0x100
}

const ID_CLOCK_HZ: u32 = 400_000;
pub const DS_CLOCK_HZ: u32 = 25_000_000;
pub const HS_CLOCK_HZ: u32 = 50_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resp {
    None,
    /// 48-bit with CRC (R1, R5, R6)
    Crc,
    /// R1 with busy signalling on DAT0
    CrcBusy,
    /// 48-bit without CRC (R4)
    NoCrc,
}

// Payloads are only used through Debug formatting in logs.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum SdioError {
    Timeout,
    Crc,
    Resp,
    /// R5 error flags
    R5(u32),
    Hw(&'static str),
    Data(u32),
    Arg(&'static str),
}

pub type SdioResult<T> = std::result::Result<T, SdioError>;

pub struct CardInfo {
    pub functions: u32,
    pub vendor: u16,
    pub device: u16,
    pub high_speed: bool,
}

pub struct SdioHost {
    regs: Mmio,
    data_off: usize,
    fifo_depth: usize,
    ciu_hz: u64,
    clock_hz: u32,
    rca: u32,
    /// Function block sizes (index = function number), 0 = byte mode only.
    block_size: [usize; 8],
}

impl SdioHost {
    /// Map and reset the controller. The card is not touched.
    pub fn new(phys: usize, size: usize, ciu_hz: u64, fifo_depth: usize) -> Result<Self, String> {
        let regs = Mmio::map(phys, size.max(0x1000), true)?;
        let verid = regs.r32(VERID);
        let hcon = regs.r32(HCON);
        let data_off = if verid & 0xffff < DW_MMC_240A {
            DATA_OFFSET
        } else {
            DATA_240A_OFFSET
        };
        let hdata_width = (hcon >> 7) & 7;
        info!("sdio: dw_mshc at {phys:#x}: VERID {verid:#010x} HCON {hcon:#010x}, CIU {ciu_hz} Hz, FIFO {fifo_depth} words");
        if hdata_width != 1 {
            return Err(format!("unsupported host data width code {hdata_width}"));
        }
        let mut host = Self {
            regs,
            data_off,
            fifo_depth,
            ciu_hz,
            clock_hz: 0,
            rca: 0,
            block_size: [0; 8],
        };
        host.init_controller()?;
        Ok(host)
    }

    fn init_controller(&mut self) -> Result<(), String> {
        if self.regs.r32(PWREN) & 1 == 0 {
            self.regs.w32(PWREN, 1);
            sleep_ms(20);
        }
        let ctrl = self.regs.r32(CTRL) & !(CTRL_USE_IDMAC | CTRL_DMA_ENABLE | CTRL_INT_ENABLE);
        self.regs.w32(CTRL, ctrl);
        self.regs.w32(IDINTEN, 0);
        self.regs.w32(BMOD, BMOD_SWRESET);
        let _ = poll_until(Duration::from_millis(100), || {
            self.regs.r32(BMOD) & BMOD_SWRESET == 0
        });
        self.regs.w32(BMOD, 0);
        self.regs.w32(IDSTS, 0xffff_ffff);
        if !self.reset_ctrl(CTRL_ALL_RESET) {
            return Err("controller reset timed out".into());
        }
        // Polled operation: nothing reaches the GIC, raw status is in RINTSTS.
        self.regs.w32(INTMASK, 0);
        self.regs.w32(RINTSTS, 0xffff_ffff);
        self.regs.w32(TMOUT, 0xffff_ffff);
        let half = ((self.fifo_depth / 2) as u32).max(1);
        self.regs.w32(FIFOTH, (2 << 28) | ((half - 1) << 16) | half);
        self.regs.w32(CTYPE, 0);
        let uhs = self.regs.r32(UHS_REG);
        if uhs & (1 << 16) != 0 {
            self.regs.w32(UHS_REG, uhs & !(1 << 16));
        }
        self.set_clock(ID_CLOCK_HZ)
            .map_err(|e| format!("setting identification clock failed: {e:?}"))?;
        sleep_ms(10);
        Ok(())
    }

    fn reset_ctrl(&self, bits: u32) -> bool {
        let ctrl = self.regs.r32(CTRL);
        self.regs.w32(CTRL, ctrl | bits);
        poll_until(Duration::from_millis(500), || {
            self.regs.r32(CTRL) & bits == 0
        })
    }

    fn wait_not_busy(&self, timeout: Duration) -> bool {
        poll_until(timeout, || self.regs.r32(STATUS) & STATUS_BUSY == 0)
    }

    fn update_clock(&self) -> SdioResult<()> {
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(SdioError::Hw("CMD start bit stuck before clock update"));
        }
        self.regs.w32(CMDARG, 0);
        self.regs
            .w32(CMD, CMD_START | CMD_UPD_CLK | CMD_PRV_DAT_WAIT);
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(SdioError::Hw("clock update command not accepted"));
        }
        if self.regs.r32(RINTSTS) & INT_HLE != 0 {
            self.regs.w32(RINTSTS, INT_HLE);
            return Err(SdioError::Hw("hardware locked error during clock update"));
        }
        Ok(())
    }

    /// Program the card clock (at most `target_hz`). The clock keeps running
    /// when idle (no CLKENA low-power bit): SDIO interrupts need it.
    pub fn set_clock(&mut self, target_hz: u32) -> SdioResult<()> {
        let target = u64::from(target_hz);
        let div = if target >= self.ciu_hz {
            0
        } else {
            self.ciu_hz.div_ceil(2 * target).min(255)
        };
        let actual = if div == 0 {
            self.ciu_hz
        } else {
            self.ciu_hz / (2 * div)
        };
        if !self.wait_not_busy(Duration::from_millis(500)) {
            warn!("sdio: card busy while changing clock");
        }
        self.regs.w32(CLKENA, 0);
        self.update_clock()?;
        self.regs.w32(CLKDIV, div as u32);
        self.regs.w32(CLKSRC, 0);
        self.update_clock()?;
        self.regs.w32(CLKENA, CLKEN_ENABLE);
        self.update_clock()?;
        self.clock_hz = actual as u32;
        info!("sdio: card clock {actual} Hz (requested {target_hz} Hz, CLKDIV {div})");
        Ok(())
    }

    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    fn cmd_flags(idx: u32, resp: Resp) -> u32 {
        let mut flags = CMD_START | CMD_USE_HOLD_REG | (idx & 0x3f);
        match resp {
            Resp::None => {}
            Resp::Crc | Resp::CrcBusy => flags |= CMD_RESP_EXP | CMD_RESP_CRC,
            Resp::NoCrc => flags |= CMD_RESP_EXP,
        }
        flags
    }

    fn start_and_wait_cmd(&self, arg: u32, flags: u32, resp: Resp) -> SdioResult<u32> {
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(SdioError::Hw("CMD start bit stuck"));
        }
        self.regs.w32(CMDARG, arg);
        self.regs.w32(CMD, flags);
        let mut ints = 0;
        let done = poll_until(Duration::from_millis(1000), || {
            ints = self.regs.r32(RINTSTS);
            ints & (INT_CMD_DONE | INT_HLE) != 0
        });
        if ints & INT_HLE != 0 {
            self.regs.w32(RINTSTS, INT_HLE);
            return Err(SdioError::Hw("hardware locked error"));
        }
        if !done {
            return Err(SdioError::Hw("command done never signalled"));
        }
        self.regs
            .w32(RINTSTS, INT_CMD_DONE | INT_RTO | INT_RE | INT_RCRC);
        if ints & INT_RTO != 0 {
            return Err(SdioError::Timeout);
        }
        if ints & INT_RE != 0 {
            return Err(SdioError::Resp);
        }
        if matches!(resp, Resp::Crc | Resp::CrcBusy) && ints & INT_RCRC != 0 {
            return Err(SdioError::Crc);
        }
        Ok(if resp == Resp::None {
            0
        } else {
            self.regs.r32(RESP0)
        })
    }

    fn cmd(&self, idx: u32, arg: u32, resp: Resp) -> SdioResult<u32> {
        let mut flags = Self::cmd_flags(idx, resp);
        if idx == 0 {
            flags |= CMD_INIT;
        } else {
            flags |= CMD_PRV_DAT_WAIT;
        }
        self.regs.w32(RINTSTS, INT_ALL_BUT_SDIO);
        let r = self.start_and_wait_cmd(arg, flags, resp)?;
        if resp == Resp::CrcBusy && !self.wait_not_busy(Duration::from_secs(1)) {
            return Err(SdioError::Hw("card busy timeout after R1b command"));
        }
        Ok(r)
    }

    /// Identify and select the card, set up the bus width and speed.
    pub fn init_card(&mut self, bus_width: u32, high_speed: bool) -> Result<CardInfo, String> {
        // CMD0 with 80 init clocks. SDIO-only cards may not answer; that's fine.
        let _ = self.cmd(0, 0, Resp::None);
        sleep_ms(2);

        let ocr = self
            .cmd(SD_IO_SEND_OP_COND, 0, Resp::NoCrc)
            .map_err(|e| format!("CMD5 failed: {e:?} (no SDIO card responding)"))?;
        let functions = (ocr >> 28) & 7;
        info!(
            "sdio: CMD5 OCR {ocr:#010x}: {functions} I/O functions{}",
            if ocr & (1 << 27) != 0 {
                ", memory present"
            } else {
                ""
            }
        );
        let want = if ocr & 0x00ff_8000 != 0 {
            ocr & 0x00ff_8000
        } else {
            0x00ff_8000
        };
        let deadline = Deadline::new(Duration::from_secs(1));
        loop {
            let r = self
                .cmd(SD_IO_SEND_OP_COND, want, Resp::NoCrc)
                .map_err(|e| format!("CMD5 (voltage {want:#x}) failed: {e:?}"))?;
            if r & (1 << 31) != 0 {
                break;
            }
            if deadline.expired() {
                return Err(format!("card stayed busy in CMD5 (OCR {r:#x})"));
            }
            sleep_ms(10);
        }

        let r = self
            .cmd(SD_SEND_RELATIVE_ADDR, 0, Resp::Crc)
            .map_err(|e| format!("CMD3 failed: {e:?}"))?;
        self.rca = r >> 16;
        self.cmd(MMC_SELECT_CARD, self.rca << 16, Resp::CrcBusy)
            .map_err(|e| format!("CMD7 failed: {e:?}"))?;
        info!("sdio: card selected, RCA {:#06x}", self.rca);

        let rd = |s: &Self, a: u32| {
            s.read8(0, a)
                .map_err(|e| format!("CCCR {a:#x} read failed: {e:?}"))
        };
        let cccr = rd(self, CCCR_CCCR)?;
        let caps = rd(self, CCCR_CAPS)?;
        let speed = rd(self, CCCR_SPEED)?;
        info!("sdio: CCCR rev {cccr:#04x}, card caps {caps:#04x}, speed {speed:#04x}");

        let (vendor, device) = self.read_manfid().unwrap_or((0, 0));
        info!("sdio: vendor {vendor:#06x} device {device:#06x}");

        // Bus width: full-speed cards always do 4-bit; low-speed only if 4BLS.
        if bus_width >= 4 && (caps & CCCR_CAP_LSC == 0 || caps & CCCR_CAP_4BLS != 0) {
            let ifr = rd(self, CCCR_IF)?;
            self.write8(
                0,
                CCCR_IF,
                (ifr & !CCCR_IF_BUS_WIDTH_MASK) | CCCR_IF_BUS_WIDTH_4,
            )
            .map_err(|e| format!("setting 4-bit bus failed: {e:?}"))?;
            self.regs.w32(CTYPE, CTYPE_4BIT);
            info!("sdio: bus width 4 bit");
        }

        let mut hs = false;
        let mut target = DS_CLOCK_HZ;
        if high_speed && speed & CCCR_SPEED_SHS != 0 {
            match self.write8(0, CCCR_SPEED, speed | CCCR_SPEED_EHS) {
                Ok(()) => {
                    hs = true;
                    target = HS_CLOCK_HZ;
                }
                Err(e) => warn!("sdio: enabling high speed failed: {e:?}"),
            }
        }
        self.set_clock(target)
            .map_err(|e| format!("setting transfer clock failed: {e:?}"))?;
        Ok(CardInfo {
            functions,
            vendor,
            device,
            high_speed: hs,
        })
    }

    /// Walk the common CIS for the MANFID tuple (0x20).
    fn read_manfid(&self) -> SdioResult<(u16, u16)> {
        let mut ptr = 0u32;
        for i in 0..3 {
            ptr |= u32::from(self.read8(0, CCCR_CIS + i)?) << (8 * i);
        }
        for _ in 0..64 {
            let code = self.read8(0, ptr)?;
            if code == 0xff {
                break;
            }
            let link = u32::from(self.read8(0, ptr + 1)?);
            if code == 0x20 && link >= 4 {
                let b = |o| self.read8(0, ptr + 2 + o);
                let vendor = u16::from_le_bytes([b(0)?, b(1)?]);
                let device = u16::from_le_bytes([b(2)?, b(3)?]);
                return Ok((vendor, device));
            }
            if link == 0xff {
                break;
            }
            ptr += 2 + link;
        }
        Err(SdioError::Hw("no MANFID tuple"))
    }

    fn cmd52(&self, write: bool, func: u32, addr: u32, val: u8) -> SdioResult<u8> {
        if func > 7 || addr > 0x1_ffff {
            return Err(SdioError::Arg("CMD52 function/address out of range"));
        }
        let arg = (u32::from(write) << 31)
            | (func << 28)
            | (u32::from(write) << 27) // read-after-write for writes
            | (addr << 9)
            | u32::from(val);
        let r = self.cmd(SD_IO_RW_DIRECT, arg, Resp::Crc)?;
        if r & R5_ERRORS != 0 {
            return Err(SdioError::R5(r));
        }
        Ok(r as u8)
    }

    pub fn read8(&self, func: u32, addr: u32) -> SdioResult<u8> {
        self.cmd52(false, func, addr, 0)
    }

    pub fn write8(&self, func: u32, addr: u32, val: u8) -> SdioResult<()> {
        self.cmd52(true, func, addr, val).map(|_| ())
    }

    /// Set the block size used by CMD53 block mode for a function
    /// (function 0's lives in the CCCR, others in their FBR).
    pub fn set_block_size(&mut self, func: u32, size: usize) -> SdioResult<()> {
        if func > 7 || !(1..=2048).contains(&size) {
            return Err(SdioError::Arg("bad block size"));
        }
        let base = fbr_base(func) + 0x10;
        self.write8(0, base, size as u8)?;
        self.write8(0, base + 1, (size >> 8) as u8)?;
        self.block_size[func as usize] = size;
        Ok(())
    }

    pub fn block_size(&self, func: u32) -> usize {
        self.block_size[func as usize & 7]
    }

    /// CMD53 read. `incr` selects incrementing addresses (RAM) instead of a
    /// fixed address (FIFO). Uses block mode when the length is a multiple
    /// of the function's block size, byte mode (max 512 bytes) otherwise.
    pub fn read_ext(&mut self, func: u32, addr: u32, incr: bool, buf: &mut [u8]) -> SdioResult<()> {
        self.ext(func, addr, incr, Dir::Read(buf))
    }

    pub fn write_ext(&mut self, func: u32, addr: u32, incr: bool, buf: &[u8]) -> SdioResult<()> {
        self.ext(func, addr, incr, Dir::Write(buf))
    }

    /// Transfers that are not a whole number of blocks are split into a
    /// block-mode part and a byte-mode remainder, like the Linux MMC core.
    fn ext(&mut self, func: u32, addr: u32, incr: bool, dir: Dir<'_>) -> SdioResult<()> {
        let len = dir.len();
        let bs = self.block_size[func as usize & 7];
        if bs > 0 && len > 512 && !len.is_multiple_of(bs) {
            let head = len / bs * bs;
            let tail_addr = if incr { addr + head as u32 } else { addr };
            return match dir {
                Dir::Read(buf) => {
                    let (a, b) = buf.split_at_mut(head);
                    self.ext_one(func, addr, incr, Dir::Read(a))?;
                    self.ext(func, tail_addr, incr, Dir::Read(b))
                }
                Dir::Write(buf) => {
                    let (a, b) = buf.split_at(head);
                    self.ext_one(func, addr, incr, Dir::Write(a))?;
                    self.ext(func, tail_addr, incr, Dir::Write(b))
                }
            };
        }
        self.ext_one(func, addr, incr, dir)
    }

    fn ext_one(&mut self, func: u32, addr: u32, incr: bool, dir: Dir<'_>) -> SdioResult<()> {
        let len = dir.len();
        if func > 7 || addr > 0x1_ffff || len == 0 {
            return Err(SdioError::Arg("CMD53 function/address/length out of range"));
        }
        let bs = self.block_size[func as usize];
        let (block_mode, blksz, count) = if bs > 0 && len >= bs && len.is_multiple_of(bs) {
            let blocks = len / bs;
            if blocks > 511 {
                return Err(SdioError::Arg("CMD53 block count above 511"));
            }
            (true, bs, blocks)
        } else if len <= 512 {
            (false, len, len % 512)
        } else {
            return Err(SdioError::Arg("CMD53 byte mode above 512 bytes"));
        };
        let write = matches!(dir, Dir::Write(_));
        let arg = (u32::from(write) << 31)
            | (func << 28)
            | (u32::from(block_mode) << 27)
            | (u32::from(incr) << 26)
            | (addr << 9)
            | count as u32;
        let res = self.data_cmd(arg, blksz, len, dir);
        if res.is_err() {
            self.recover(func);
        }
        res
    }

    fn data_cmd(&self, arg: u32, blksz: usize, bytes: usize, dir: Dir<'_>) -> SdioResult<()> {
        self.regs.w32(RINTSTS, INT_ALL_BUT_SDIO);
        self.regs.w32(BLKSIZ, blksz as u32);
        self.regs.w32(BYTCNT, bytes as u32);
        if !self.reset_ctrl(CTRL_FIFO_RESET) {
            return Err(SdioError::Hw("FIFO reset timed out"));
        }
        let mut flags =
            Self::cmd_flags(SD_IO_RW_EXTENDED, Resp::Crc) | CMD_DAT_EXP | CMD_PRV_DAT_WAIT;
        if matches!(dir, Dir::Write(_)) {
            flags |= CMD_DAT_WR;
        }
        let r = self.start_and_wait_cmd(arg, flags, Resp::Crc)?;
        if r & R5_ERRORS != 0 {
            return Err(SdioError::R5(r));
        }
        let timeout = Duration::from_millis(500 + 2 * (bytes / 1024) as u64);
        let deadline = Deadline::new(timeout);
        let words = bytes.div_ceil(4);
        let fifo = self.data_off;
        match dir {
            Dir::Read(buf) => {
                let mut w = 0;
                loop {
                    let ints = self.regs.r32(RINTSTS);
                    if ints & INT_DATA_ERR != 0 {
                        return Err(SdioError::Data(ints));
                    }
                    let n = status_fifo_count(self.regs.r32(STATUS)).min(words - w);
                    for _ in 0..n {
                        put_word(buf, w, self.regs.r32(fifo));
                        w += 1;
                    }
                    if ints & INT_RXDR != 0 {
                        self.regs.w32(RINTSTS, INT_RXDR);
                    }
                    if ints & INT_DTO != 0 {
                        let n = status_fifo_count(self.regs.r32(STATUS)).min(words - w);
                        for _ in 0..n {
                            put_word(buf, w, self.regs.r32(fifo));
                            w += 1;
                        }
                        if w != words {
                            return Err(SdioError::Hw("short read"));
                        }
                        break;
                    }
                    if deadline.expired() {
                        return Err(SdioError::Hw("read data timeout"));
                    }
                }
            }
            Dir::Write(buf) => {
                let mut w = 0;
                while w < words {
                    let ints = self.regs.r32(RINTSTS);
                    if ints & INT_DATA_ERR != 0 {
                        return Err(SdioError::Data(ints));
                    }
                    let count = status_fifo_count(self.regs.r32(STATUS));
                    let n = self.fifo_depth.saturating_sub(count).min(words - w);
                    for _ in 0..n {
                        self.regs.w32(fifo, get_word(buf, w));
                        w += 1;
                    }
                    if ints & INT_TXDR != 0 {
                        self.regs.w32(RINTSTS, INT_TXDR);
                    }
                    if deadline.expired() {
                        return Err(SdioError::Hw("write FIFO fill timeout"));
                    }
                }
                let mut ints = 0;
                let ok = poll_until(timeout, || {
                    ints = self.regs.r32(RINTSTS);
                    ints & (INT_DTO | INT_DATA_ERR) != 0
                });
                if ints & INT_DATA_ERR != 0 {
                    return Err(SdioError::Data(ints));
                }
                if !ok {
                    return Err(SdioError::Hw("write data-over timeout"));
                }
            }
        }
        self.regs.w32(RINTSTS, INT_ALL_BUT_SDIO);
        Ok(())
    }

    /// Reset the controller state machines after a failed transfer and
    /// abort the function's transfer on the card side.
    fn recover(&mut self, func: u32) {
        if !self.reset_ctrl(CTRL_ALL_RESET) {
            warn!("sdio: controller reset during recovery timed out");
        }
        self.regs.w32(RINTSTS, INT_ALL_BUT_SDIO);
        if let Err(e) = self.update_clock() {
            warn!("sdio: clock update after reset failed: {e:?}");
        }
        // I/O abort (CCCR ABORT, AS bits = function).
        let _ = self.write8(0, CCCR_ABORT, func as u8 & 7);
        let _ = self.wait_not_busy(Duration::from_millis(100));
    }

    pub fn clear_card_irq(&self) {
        self.regs.w32(RINTSTS, INT_SDIO);
    }

    /// Route the card interrupt (and nothing else) to the controller's
    /// interrupt line.
    pub fn enable_card_irq(&self) {
        self.regs.w32(RINTSTS, INT_SDIO);
        self.regs.w32(INTMASK, INT_SDIO);
        let ctrl = self.regs.r32(CTRL);
        self.regs.w32(CTRL, ctrl | CTRL_INT_ENABLE);
    }
}

enum Dir<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

impl Dir<'_> {
    fn len(&self) -> usize {
        match self {
            Dir::Read(b) => b.len(),
            Dir::Write(b) => b.len(),
        }
    }
}

/// Store FIFO word `w` (little endian) into `buf`, truncating the last one.
fn put_word(buf: &mut [u8], w: usize, val: u32) {
    let off = w * 4;
    let n = (buf.len() - off).min(4);
    buf[off..off + n].copy_from_slice(&val.to_le_bytes()[..n]);
}

/// Load FIFO word `w` from `buf`, zero padding the last one.
fn get_word(buf: &[u8], w: usize) -> u32 {
    let off = w * 4;
    let n = (buf.len() - off).min(4);
    let mut b = [0u8; 4];
    b[..n].copy_from_slice(&buf[off..off + n]);
    u32::from_le_bytes(b)
}
