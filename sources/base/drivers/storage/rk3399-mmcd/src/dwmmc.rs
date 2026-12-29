//! Synopsys DesignWare Mobile Storage Host Controller (dw_mshc) driver for
//! the RK3399 SD card slot, polled. Block reads and writes use the internal
//! DMA controller (IDMAC) through a bounce buffer; other data commands
//! (CMD6, ACMD51) and controllers without an IDMAC use PIO.
//!
//! References: Linux drivers/mmc/host/dw_mmc.{c,h}, dw_mmc-rockchip.c and
//! U-Boot drivers/mmc/dw_mmc.c. Register offsets/bits below match dw_mmc.h.

use std::time::Duration;

use common::dma::Dma;
use driver_block::Disk;
use log::{debug, error, info, warn};
use syscall::{Error, Result, EINVAL, EIO, EOVERFLOW};

use crate::card::{self, Reg128, BLOCK_SIZE, MAX_BLOCKS_PER_CMD};
use crate::hw::{poll_backoff, poll_until, sleep_ms, Deadline, IrqWaiter, Mmio};

// Registers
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
const CDETECT: usize = 0x050;
const WRTPRT: usize = 0x054;
const VERID: usize = 0x06c;
const HCON: usize = 0x070;
const UHS_REG: usize = 0x074;
const BMOD: usize = 0x080;
const PLDMND: usize = 0x084;
const DBADDR: usize = 0x088;
const IDSTS: usize = 0x08c;
const IDINTEN: usize = 0x090;
const DATA_OFFSET: usize = 0x100;
const DATA_240A_OFFSET: usize = 0x200;
const DW_MMC_240A: u32 = 0x240a;

// CTRL bits
const CTRL_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;
const CTRL_INT_ENABLE: u32 = 1 << 4;
const CTRL_DMA_ENABLE: u32 = 1 << 5;
const CTRL_USE_IDMAC: u32 = 1 << 25;
const CTRL_ALL_RESET: u32 = CTRL_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET;

// CLKENA
const CLKEN_ENABLE: u32 = 1 << 0;

// CTYPE
const CTYPE_4BIT: u32 = 1 << 0;

// RINTSTS bits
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

// CMD bits
const CMD_START: u32 = 1 << 31;
const CMD_USE_HOLD_REG: u32 = 1 << 29;
const CMD_UPD_CLK: u32 = 1 << 21;
const CMD_INIT: u32 = 1 << 15;
const CMD_STOP: u32 = 1 << 14;
const CMD_PRV_DAT_WAIT: u32 = 1 << 13;
const CMD_DAT_WR: u32 = 1 << 10;
const CMD_DAT_EXP: u32 = 1 << 9;
const CMD_RESP_CRC: u32 = 1 << 8;
const CMD_RESP_LONG: u32 = 1 << 7;
const CMD_RESP_EXP: u32 = 1 << 6;

// STATUS bits
const STATUS_BUSY: u32 = 1 << 9;
fn status_fifo_count(status: u32) -> usize {
    ((status >> 17) & 0x1fff) as usize
}

// BMOD
const BMOD_SWRESET: u32 = 1 << 0;
const BMOD_FB: u32 = 1 << 1;
const BMOD_DE: u32 = 1 << 7;

// IDSTS
const IDSTS_TI: u32 = 1 << 0;
const IDSTS_RI: u32 = 1 << 1;
const IDSTS_FBE: u32 = 1 << 2;
const IDSTS_DU: u32 = 1 << 4;
const IDSTS_CES: u32 = 1 << 5;
const IDSTS_ERR: u32 = IDSTS_FBE | IDSTS_DU | IDSTS_CES;
const IDSTS_NI: u32 = 1 << 8;
const IDSTS_AI: u32 = 1 << 9;

// HCON
const fn hcon_trans_mode(hcon: u32) -> u32 {
    (hcon >> 16) & 3
}
const HCON_ADDR_64BIT: u32 = 1 << 27;

// IDMAC descriptor (32-bit addressing): des0 flags, des1 buffer 1 size,
// des2 buffer 1 address, des3 next descriptor (chained mode).
const DES0_OWN: u32 = 1 << 31;
const DES0_ER: u32 = 1 << 5;
const DES0_CH: u32 = 1 << 4;
const DES0_FS: u32 = 1 << 3;
const DES0_LD: u32 = 1 << 2;
const DES0_DIC: u32 = 1 << 1;
/// Bytes per descriptor (Linux DW_MCI_DESC_DATA_LENGTH).
const DESC_DATA_LEN: usize = 4096;
/// Bounce buffer: the largest single block command.
const BOUNCE_LEN: usize = MAX_BLOCKS_PER_CMD * BLOCK_SIZE;
const NDESC: usize = BOUNCE_LEN / DESC_DATA_LEN;

/// IDMAC descriptor ring and bounce buffer, both in uncached DMA memory
/// below 4 GiB.
struct Idmac {
    desc: Dma<[[u32; 4]; NDESC]>,
    buf: Dma<[u8; BOUNCE_LEN]>,
}

impl Idmac {
    fn new() -> std::result::Result<Self, String> {
        let desc = Dma::<[[u32; 4]; NDESC]>::zeroed()
            .map(|d| unsafe { d.assume_init() })
            .map_err(|e| format!("descriptor allocation failed: {e}"))?;
        let buf = Dma::<[u8; BOUNCE_LEN]>::zeroed()
            .map(|d| unsafe { d.assume_init() })
            .map_err(|e| format!("bounce buffer allocation failed: {e}"))?;
        if desc.physical() + size_of::<[[u32; 4]; NDESC]>() > 1 << 32
            || buf.physical() + BOUNCE_LEN > 1 << 32
        {
            return Err("DMA memory above 4 GiB".into());
        }
        Ok(Self { desc, buf })
    }

    /// True once the IDMAC has handed descriptor `i` back to the CPU.
    fn released(&self, i: usize) -> bool {
        let des0 = unsafe { std::ptr::read_volatile(&self.desc[i][0]) };
        des0 & DES0_OWN == 0
    }

    /// Describe the first `len` bytes of the bounce buffer as one chain.
    /// Returns the index of the last descriptor.
    fn prepare(&mut self, len: usize) -> usize {
        let desc_phys = self.desc.physical() as u32;
        let buf_phys = self.buf.physical() as u32;
        let n = len.div_ceil(DESC_DATA_LEN);
        for i in 0..n {
            let size = (len - i * DESC_DATA_LEN).min(DESC_DATA_LEN) as u32;
            let mut flags = DES0_OWN | DES0_CH | DES0_DIC;
            if i == 0 {
                flags |= DES0_FS;
            }
            if i == n - 1 {
                flags = (flags & !(DES0_CH | DES0_DIC)) | DES0_LD;
            }
            if i == NDESC - 1 {
                flags |= DES0_ER;
            }
            let next = desc_phys + (((i + 1) % NDESC) * 16) as u32;
            let d = &mut self.desc[i];
            unsafe {
                std::ptr::write_volatile(&mut d[1], size);
                std::ptr::write_volatile(&mut d[2], buf_phys + (i * DESC_DATA_LEN) as u32);
                std::ptr::write_volatile(&mut d[3], next);
                std::ptr::write_volatile(&mut d[0], flags);
            }
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        n - 1
    }
}

const ID_CLOCK_HZ: u32 = 400_000;
const DS_CLOCK_HZ: u32 = 25_000_000;
pub const HS_CLOCK_HZ: u32 = 50_000_000;
/// Used when the CIU clock rate cannot be determined: assuming a higher
/// rate than the real one only makes the card clock slower than intended.
pub const CIU_HZ_FALLBACK: u64 = 200_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resp {
    None,
    /// 48-bit with CRC (R1, R6, R7)
    R1,
    /// R1 with busy signalling on DAT0
    R1b,
    /// 136-bit (R2)
    R2,
    /// 48-bit without CRC (R3)
    R3,
}

// Variant payloads are only used through Debug formatting in logs.
#[allow(dead_code)]
#[derive(Debug)]
enum CmdError {
    Timeout,
    Crc,
    Resp,
    Hw(&'static str),
    Data(u32),
}

type CmdResult<T> = std::result::Result<T, CmdError>;

enum DataDir<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

#[derive(Clone)]
pub struct Options {
    /// Use PIO even if the controller has an IDMAC.
    pub pio: bool,
    pub high_speed: bool,
    pub max_hz: Option<u32>,
    pub bus_width: u32,
    pub fifo_depth: Option<u32>,
    /// The CRU, to move the sample clock phase when high speed gives data
    /// CRC errors (the RK3399 SD slot).
    pub sample_phase: Option<std::rc::Rc<crate::cru::Cru>>,
}

pub struct DwMmc {
    regs: Mmio,
    data_off: usize,
    fifo_depth: usize,
    ciu_hz: u64,
    clock_hz: u32,
    rca: u32,
    card: crate::media::Card,
    recovery: crate::media::Recovery,
    name: String,
    idmac: Option<Idmac>,
    /// The controller interrupt, for DMA completion (polled without it).
    irq: Option<IrqWaiter>,
    opts: Options,
    /// The IDMAC, set aside while a card is brought up with PIO.
    has_idmac: bool,
}

impl DwMmc {
    /// Probe the controller. No card is touched: see `insert_card`.
    pub fn new(
        phys: usize,
        size: usize,
        ciu_hz: u64,
        opts: &Options,
        name: String,
    ) -> std::result::Result<Self, String> {
        let (recovery, _setup) = crate::media::Recovery::open()?;
        let regs = Mmio::map(phys, size.max(0x1000), true)?;

        let verid = regs.r32(VERID);
        let hcon = regs.r32(HCON);
        let ver = verid & 0xffff;
        let data_off = if ver < DW_MMC_240A {
            DATA_OFFSET
        } else {
            DATA_240A_OFFSET
        };
        let hdata_width = (hcon >> 7) & 7;
        info!(
            "{name}: dw_mshc at {phys:#x}: VERID {verid:#010x} HCON {hcon:#010x}, data FIFO at +{data_off:#x}, host data width code {hdata_width}"
        );
        if hdata_width != 1 {
            return Err(format!(
                "unsupported host data width code {hdata_width} (only 32-bit FIFO supported)"
            ));
        }
        if data_off + 4 > size.max(0x1000) {
            return Err("register window too small for data FIFO".to_string());
        }

        let fifoth = regs.r32(FIFOTH);
        let fifo_depth = match opts.fifo_depth {
            Some(d) if (8..=4096).contains(&d) => d as usize,
            _ => {
                // After firmware programmed FIFOTH, RX_WMARK+1 is at most the
                // depth (usually depth/2); using a smaller depth is safe.
                let d = (((fifoth >> 16) & 0xfff) + 1) as usize;
                warn!("{name}: no fifo-depth in DT, using conservative depth {d}");
                d
            }
        };

        info!(
            "{name}: firmware state: CTRL {:#010x} PWREN {:#x} CLKDIV {:#x} CLKSRC {:#x} CLKENA {:#x} CTYPE {:#x} FIFOTH {fifoth:#010x} STATUS {:#010x} CDETECT {:#x} WRTPRT {:#x} UHS_REG {:#x} BMOD {:#x}",
            regs.r32(CTRL),
            regs.r32(PWREN),
            regs.r32(CLKDIV),
            regs.r32(CLKSRC),
            regs.r32(CLKENA),
            regs.r32(CTYPE),
            regs.r32(STATUS),
            regs.r32(CDETECT),
            regs.r32(WRTPRT),
            regs.r32(UHS_REG),
            regs.r32(BMOD),
        );
        let fw_div = regs.r32(CLKDIV) & 0xff;
        let fw_card_hz = if fw_div == 0 {
            ciu_hz
        } else {
            ciu_hz / (2 * u64::from(fw_div))
        };
        info!(
            "{name}: CIU clock {ciu_hz} Hz, fifo depth {fifo_depth} words; firmware card clock was ~{fw_card_hz} Hz"
        );

        let mut host = Self {
            regs,
            data_off,
            fifo_depth,
            ciu_hz,
            clock_hz: 0,
            rca: 0,
            card: crate::media::Card::default(),
            recovery,
            idmac: None,
            irq: None,
            name,
            opts: opts.clone(),
            has_idmac: false,
        };
        if opts.pio {
            info!("{}: PIO requested", host.name);
        } else if hcon_trans_mode(hcon) != 0 || hcon & HCON_ADDR_64BIT != 0 {
            info!(
                "{}: no 32-bit internal DMA controller (HCON {hcon:#010x}); using PIO",
                host.name
            );
        } else {
            match Idmac::new() {
                Ok(idmac) => host.idmac = Some(idmac),
                Err(err) => warn!("{}: {err}; using PIO", host.name),
            }
        }
        host.has_idmac = host.idmac.is_some();
        Ok(host)
    }

    pub fn replaced(&self) -> bool {
        self.recovery.replaced()
    }

    fn check_resume(&mut self) -> Result<()> {
        if !self.recovery.needs_reset()? {
            return Ok(());
        }
        let expected = self.card;
        if let Some(cru) = &self.opts.sample_phase {
            let hz = cru.set_clk_sdmmc(2 * u64::from(HS_CLOCK_HZ)).ok_or(Error::new(EIO))?;
            self.ciu_hz = hz / 2;
            cru.set_sdmmc_phases(90, 0);
        }
        // Only identification, tuning and reads until the previous
        // card has been positively matched. Never run a write probe.
        let result = self.reset_card();
        self.recovery.verify(&self.name, &mut self.card, expected, result)?;
        info!("{}: SD re-initialized after resume, clock {} Hz", self.name, self.clock_hz);
        Ok(())
    }

    /// Reset the controller and initialize a (newly inserted) card.
    pub fn insert_card(&mut self) -> std::result::Result<(), String> {
        let _insert = self.recovery.hold().map_err(|e| e.to_string())?;
        self.reset_card()
    }

    fn reset_card(&mut self) -> std::result::Result<(), String> {
        self.card = crate::media::Card::default();
        self.clock_hz = 0;
        self.rca = 0;
        if self.has_idmac && self.idmac.is_none() {
            match Idmac::new() {
                Ok(idmac) => self.idmac = Some(idmac),
                Err(err) => warn!("{}: {err}; using PIO", self.name),
            }
        }
        self.init_controller()?;
        // Bring the card up with PIO; DMA is only used once it has passed
        // the self-test.
        let idmac = self.idmac.take();
        let opts = self.opts.clone();
        let result = self.init_card(&opts);
        self.idmac = idmac;
        if let Err(err) = result {
            self.card.blocks = 0;
            return Err(err);
        }
        self.dma_self_test();
        Ok(())
    }

    /// Forget the card (it was removed): stop the card clock and cut card
    /// power, so the next card starts from a clean power-on.
    pub fn remove_card(&mut self) {
        self.recovery.removed();
        self.card = crate::media::Card::default();
        self.clock_hz = 0;
        self.rca = 0;
        let Ok(_remove) = self.recovery.hold() else {
            return;
        };
        self.idmac_stop();
        self.regs.w32(CLKENA, 0);
        let _ = self.update_clock();
        self.regs.w32(PWREN, 0);
    }

    /// Compare PIO and IDMAC reads of the same blocks. Card insertion
    /// never grants write access, even to write back identical data.
    fn dma_self_test(&mut self) {
        let Some(mut idmac) = self.idmac.take() else {
            return;
        };
        let Some(lba) = self.card.blocks.checked_sub(MAX_BLOCKS_PER_CMD as u64) else {
            warn!("{}: card smaller than DMA probe, using PIO", self.name);
            return;
        };
        let mut orig = vec![0u8; BOUNCE_LEN];
        if let Err(e) = self.read_blocks(lba, &mut orig) {
            warn!("{}: DMA probe: PIO read failed ({e:?}), using PIO", self.name);
            return;
        }
        // Force every byte to change, even on a blank card. A stale
        // bounce buffer must not pass for a successful DMA transfer.
        for (byte, &expected) in idmac.buf.iter_mut().zip(&orig) {
            *byte = !expected;
        }
        self.idmac = Some(idmac);
        let mut check = vec![0u8; BOUNCE_LEN];
        let start = std::time::Instant::now();
        let read = self.read_blocks(lba, &mut check);
        let read_time = start.elapsed();
        if read.is_err() || check != orig {
            error!("{}: DMA probe: read differs from PIO ({read:?}), using PIO", self.name);
            self.idmac = None;
            return;
        }
        info!(
            "{}: DMA read probe passed at block {lba} ({} KiB in {read_time:?})",
            self.name,
            BOUNCE_LEN / 1024
        );
    }

    fn init_controller(&mut self) -> std::result::Result<(), String> {
        let name = self.name.clone();
        if self.regs.r32(PWREN) & 1 == 0 {
            info!("{name}: card power was off, enabling PWREN");
            self.regs.w32(PWREN, 1);
            sleep_ms(20);
        }

        // Stop any IDMAC activity left by the firmware and use PIO.
        let ctrl = self.regs.r32(CTRL) & !(CTRL_USE_IDMAC | CTRL_DMA_ENABLE | CTRL_INT_ENABLE);
        self.regs.w32(CTRL, ctrl);
        self.regs.w32(IDINTEN, 0);
        self.regs.w32(BMOD, BMOD_SWRESET);
        if !poll_until(Duration::from_millis(100), || {
            self.regs.r32(BMOD) & BMOD_SWRESET == 0
        }) {
            warn!("{name}: IDMAC software reset did not complete");
        }
        self.regs.w32(BMOD, 0);
        self.regs.w32(IDSTS, 0xffff_ffff);

        if !self.reset_ctrl(CTRL_ALL_RESET) {
            return Err("controller reset timed out".to_string());
        }

        // Polled operation: mask all interrupts, clear raw status.
        self.regs.w32(INTMASK, 0);
        self.regs.w32(RINTSTS, 0xffff_ffff);
        self.regs.w32(TMOUT, 0xffff_ffff);
        let half = ((self.fifo_depth / 2) as u32).max(1);
        self.regs.w32(FIFOTH, (2 << 28) | ((half - 1) << 16) | half);
        self.regs.w32(CTYPE, 0);

        let uhs = self.regs.r32(UHS_REG);
        if uhs & (1 << 16) != 0 {
            // DDR mode left enabled; we only do SDR.
            self.regs.w32(UHS_REG, uhs & !(1 << 16));
        }
        if uhs & 1 != 0 {
            warn!("{name}: UHS_REG reports 1.8 V signalling ({uhs:#x}); expecting 3.3 V card I/O");
        }

        self.set_clock(ID_CLOCK_HZ)
            .map_err(|e| format!("setting identification clock failed: {e:?}"))?;
        // Give the card at least 74 clocks + power ramp time.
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
        poll_backoff(timeout, || self.regs.r32(STATUS) & STATUS_BUSY == 0)
    }

    /// Issue a "update clock registers only" command.
    fn update_clock(&self) -> CmdResult<()> {
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(CmdError::Hw("CMD start bit stuck before clock update"));
        }
        self.regs.w32(CMDARG, 0);
        self.regs
            .w32(CMD, CMD_START | CMD_UPD_CLK | CMD_PRV_DAT_WAIT);
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(CmdError::Hw("clock update command not accepted"));
        }
        if self.regs.r32(RINTSTS) & INT_HLE != 0 {
            self.regs.w32(RINTSTS, INT_HLE);
            return Err(CmdError::Hw("hardware locked error during clock update"));
        }
        Ok(())
    }

    fn set_clock(&mut self, target_hz: u32) -> CmdResult<()> {
        let target = u64::from(target_hz);
        // card clock = ciu / (2 * div), div = 0 means bypass (ciu).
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
        if actual > target {
            warn!(
                "{}: card clock {actual} Hz exceeds requested {target_hz} Hz (CIU clock too high for the divider)",
                self.name
            );
        }

        if !self.wait_not_busy(Duration::from_millis(500)) {
            warn!("{}: card busy while changing clock", self.name);
        }
        self.regs.w32(CLKENA, 0);
        self.update_clock()?;
        self.regs.w32(CLKDIV, div as u32);
        self.regs.w32(CLKSRC, 0);
        self.update_clock()?;
        self.regs.w32(CLKENA, CLKEN_ENABLE);
        self.update_clock()?;
        self.clock_hz = actual as u32;
        info!(
            "{}: card clock {actual} Hz (requested {target_hz} Hz, CLKDIV {div})",
            self.name
        );
        Ok(())
    }

    fn cmd_flags(idx: u32, resp: Resp) -> u32 {
        let mut flags = CMD_START | CMD_USE_HOLD_REG | (idx & 0x3f);
        match resp {
            Resp::None => {}
            Resp::R1 | Resp::R1b => flags |= CMD_RESP_EXP | CMD_RESP_CRC,
            Resp::R2 => flags |= CMD_RESP_EXP | CMD_RESP_LONG | CMD_RESP_CRC,
            Resp::R3 => flags |= CMD_RESP_EXP,
        }
        flags
    }

    /// Write CMDARG/CMD and wait for command completion. Returns RINTSTS.
    fn start_and_wait_cmd(&self, arg: u32, flags: u32, resp: Resp) -> CmdResult<[u32; 4]> {
        if !poll_until(Duration::from_millis(500), || {
            self.regs.r32(CMD) & CMD_START == 0
        }) {
            return Err(CmdError::Hw("CMD start bit stuck"));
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
            return Err(CmdError::Hw("hardware locked error"));
        }
        if !done {
            return Err(CmdError::Hw("command done never signalled"));
        }
        self.regs
            .w32(RINTSTS, INT_CMD_DONE | INT_RTO | INT_RE | INT_RCRC);
        if ints & INT_RTO != 0 {
            return Err(CmdError::Timeout);
        }
        if ints & INT_RE != 0 {
            return Err(CmdError::Resp);
        }
        if matches!(resp, Resp::R1 | Resp::R1b | Resp::R2) && ints & INT_RCRC != 0 {
            return Err(CmdError::Crc);
        }
        let mut r = [0u32; 4];
        match resp {
            Resp::None => {}
            Resp::R2 => {
                for (i, v) in r.iter_mut().enumerate() {
                    *v = self.regs.r32(RESP0 + 4 * i);
                }
            }
            _ => r[0] = self.regs.r32(RESP0),
        }
        Ok(r)
    }

    /// Send a command without data.
    fn cmd(&self, idx: u32, arg: u32, resp: Resp) -> CmdResult<[u32; 4]> {
        // Like Linux dw_mmc: only data commands wait for the previous data
        // phase (PRV_DAT_WAIT); CMD0/CMD12 are sent as stop/abort commands
        // so they can interrupt an ongoing transfer; CMD13 must be usable
        // while the card signals busy.
        let mut flags = Self::cmd_flags(idx, resp);
        if idx == 0 || idx == 12 {
            flags |= CMD_STOP;
        }
        if idx == 0 {
            flags |= CMD_INIT;
        }
        self.regs.w32(RINTSTS, 0xffff_ffff);
        let r = self.start_and_wait_cmd(arg, flags, resp);
        if resp == Resp::R1b && r.is_ok() && !self.wait_not_busy(Duration::from_secs(5)) {
            return Err(CmdError::Hw("card busy timeout after R1b command"));
        }
        r
    }

    fn app_cmd(&self, idx: u32, arg: u32, resp: Resp) -> CmdResult<[u32; 4]> {
        let r = self.cmd(55, self.rca << 16, Resp::R1)?;
        if r[0] & card::R1_APP_CMD == 0 {
            warn!("{}: CMD55 response {:#x} lacks APP_CMD", self.name, r[0]);
        }
        self.cmd(idx, arg, resp)
    }

    /// Send a command with a data phase of `blocks * blksz` bytes.
    fn data_cmd(
        &self,
        idx: u32,
        arg: u32,
        blksz: usize,
        blocks: usize,
        dir: DataDir<'_>,
    ) -> CmdResult<u32> {
        let bytes = blksz * blocks;
        if !self.wait_not_busy(Duration::from_millis(500)) {
            warn!(
                "{}: card still busy before CMD{idx}, trying anyway",
                self.name
            );
        }
        self.regs.w32(RINTSTS, 0xffff_ffff);
        self.regs.w32(BLKSIZ, blksz as u32);
        self.regs.w32(BYTCNT, bytes as u32);
        if !self.reset_ctrl(CTRL_FIFO_RESET) {
            return Err(CmdError::Hw("FIFO reset timed out"));
        }

        let mut flags = Self::cmd_flags(idx, Resp::R1) | CMD_DAT_EXP | CMD_PRV_DAT_WAIT;
        if matches!(dir, DataDir::Write(_)) {
            flags |= CMD_DAT_WR;
        }
        let r = self.start_and_wait_cmd(arg, flags, Resp::R1)?;

        // Generous timeout: 2 s plus 4 ms per KiB (allows for slow cards
        // and long programming busy periods between written blocks).
        let deadline = Deadline::new(Duration::from_millis(2000 + 4 * (bytes / 1024) as u64));
        let words = bytes / 4;
        let fifo = self.data_off;
        match dir {
            DataDir::Read(buf) => {
                let mut idx_w = 0;
                loop {
                    let ints = self.regs.r32(RINTSTS);
                    if ints & INT_DATA_ERR != 0 {
                        return Err(CmdError::Data(ints));
                    }
                    let avail = status_fifo_count(self.regs.r32(STATUS));
                    let n = avail.min(words - idx_w);
                    for _ in 0..n {
                        card::put_word(buf, idx_w, self.regs.r32(fifo));
                        idx_w += 1;
                    }
                    if ints & INT_RXDR != 0 {
                        self.regs.w32(RINTSTS, INT_RXDR);
                    }
                    if ints & INT_DTO != 0 {
                        // Drain whatever is left after data-over.
                        let avail = status_fifo_count(self.regs.r32(STATUS));
                        let n = avail.min(words - idx_w);
                        for _ in 0..n {
                            card::put_word(buf, idx_w, self.regs.r32(fifo));
                            idx_w += 1;
                        }
                        if idx_w != words {
                            error!(
                                "{}: read data over after {} of {} words",
                                self.name, idx_w, words
                            );
                            return Err(CmdError::Hw("short read"));
                        }
                        break;
                    }
                    if deadline.expired() {
                        return Err(CmdError::Hw("read data timeout"));
                    }
                }
            }
            DataDir::Write(buf) => {
                let mut idx_w = 0;
                while idx_w < words {
                    let ints = self.regs.r32(RINTSTS);
                    if ints & INT_DATA_ERR != 0 {
                        return Err(CmdError::Data(ints));
                    }
                    let count = status_fifo_count(self.regs.r32(STATUS));
                    let free = self.fifo_depth.saturating_sub(count);
                    let n = free.min(words - idx_w);
                    for _ in 0..n {
                        self.regs.w32(fifo, card::get_word(buf, idx_w));
                        idx_w += 1;
                    }
                    if ints & INT_TXDR != 0 {
                        self.regs.w32(RINTSTS, INT_TXDR);
                    }
                    if deadline.expired() {
                        return Err(CmdError::Hw("write FIFO fill timeout"));
                    }
                }
                let mut ints = 0;
                let ok = poll_until(
                    Duration::from_millis(2000 + 4 * (bytes / 1024) as u64),
                    || {
                        ints = self.regs.r32(RINTSTS);
                        ints & (INT_DTO | INT_DATA_ERR) != 0
                    },
                );
                if ints & INT_DATA_ERR != 0 {
                    return Err(CmdError::Data(ints));
                }
                if !ok {
                    return Err(CmdError::Hw("write data-over timeout"));
                }
            }
        }
        self.regs.w32(RINTSTS, 0xffff_ffff);
        Ok(r[0])
    }

    /// Use the controller interrupt to wait for DMA transfers.
    pub fn set_irq(&mut self, irq: IrqWaiter) {
        self.irq = Some(irq);
    }

    /// Whether block transfers use the IDMAC.
    pub fn has_dma(&self) -> bool {
        self.idmac.is_some()
    }

    /// Stop and reset the IDMAC and return the FIFO to the CPU (Linux
    /// dw_mci_idmac_stop_dma).
    fn idmac_stop(&self) {
        let ctrl = self.regs.r32(CTRL) & !(CTRL_USE_IDMAC | CTRL_DMA_ENABLE);
        self.regs.w32(CTRL, ctrl | CTRL_DMA_RESET);
        let bmod = self.regs.r32(BMOD) & !(BMOD_DE | BMOD_FB);
        self.regs.w32(BMOD, bmod | BMOD_SWRESET);
        self.regs.w32(IDSTS, 0xffff_ffff);
    }

    /// Block data command through the IDMAC, on the first `blocks` blocks
    /// of the bounce buffer. Returns the R1 response.
    fn data_cmd_dma(&mut self, idx: u32, arg: u32, blocks: usize, write: bool) -> CmdResult<u32> {
        let bytes = blocks * BLOCK_SIZE;
        if !self.wait_not_busy(Duration::from_millis(500)) {
            warn!(
                "{}: card still busy before CMD{idx}, trying anyway",
                self.name
            );
        }
        self.regs.w32(RINTSTS, 0xffff_ffff);
        self.regs.w32(IDSTS, 0xffff_ffff);
        self.regs.w32(BLKSIZ, BLOCK_SIZE as u32);
        self.regs.w32(BYTCNT, bytes as u32);
        if !self.reset_ctrl(CTRL_FIFO_RESET | CTRL_DMA_RESET) {
            return Err(CmdError::Hw("FIFO/DMA reset timed out"));
        }
        let idmac = self.idmac.as_mut().ok_or(CmdError::Hw("no IDMAC"))?;
        let last = idmac.prepare(bytes);
        let desc = idmac.desc.physical() as u32;
        // Start the IDMAC (Linux dw_mci_idmac_start_dma).
        self.regs.w32(BMOD, self.regs.r32(BMOD) | BMOD_SWRESET);
        self.regs.w32(DBADDR, desc);
        // The completion status bits only latch when enabled here (as
        // Linux does); the controller's interrupt output stays off.
        self.regs.w32(
            IDINTEN,
            IDSTS_TI | IDSTS_RI | IDSTS_NI | IDSTS_AI | IDSTS_ERR,
        );
        let int_enable = if self.irq.is_some() {
            // Data over and data errors raise the interrupt (IDMAC completion
            // through IDINTEN above); command completion stays polled.
            self.regs.w32(INTMASK, INT_DTO | INT_DATA_ERR);
            CTRL_INT_ENABLE
        } else {
            0
        };
        self.regs.w32(
            CTRL,
            self.regs.r32(CTRL) | CTRL_USE_IDMAC | CTRL_DMA_ENABLE | int_enable,
        );
        self.regs.w32(BMOD, BMOD_DE | BMOD_FB);
        self.regs.w32(PLDMND, 1);

        let mut flags = Self::cmd_flags(idx, Resp::R1) | CMD_DAT_EXP | CMD_PRV_DAT_WAIT;
        if write {
            flags |= CMD_DAT_WR;
        }
        let r = match self.start_and_wait_cmd(arg, flags, Resp::R1) {
            Ok(r) => r,
            Err(e) => {
                self.idmac_stop();
                return Err(e);
            }
        };

        // Done when the card side reports data over and the IDMAC has
        // finished with the last descriptor (status bit, or the descriptor
        // handed back).
        let dma_done = if write { IDSTS_TI } else { IDSTS_RI };
        let timeout = Duration::from_millis(2000 + 4 * (bytes / 1024) as u64);
        let idmac = self.idmac.as_ref().expect("IDMAC");
        let done = |ints: u32, ists: u32| {
            ints & INT_DATA_ERR != 0
                || ists & IDSTS_ERR != 0
                || (ints & INT_DTO != 0 && (ists & dma_done != 0 || idmac.released(last)))
        };
        let mut ints = 0;
        let mut ists = 0;
        let ok = if let Some(irq) = self.irq.as_mut() {
            // Status bits are collected across interrupts: they are cleared
            // after each one so the level-triggered line drops.
            let deadline = std::time::Instant::now() + timeout;
            loop {
                ints |= self.regs.r32(RINTSTS);
                ists |= self.regs.r32(IDSTS);
                if done(ints, ists) {
                    break true;
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break false;
                }
                if irq.wait(left) {
                    let ri = self.regs.r32(RINTSTS);
                    let is = self.regs.r32(IDSTS);
                    ints |= ri;
                    ists |= is;
                    self.regs.w32(RINTSTS, ri & (INT_DTO | INT_DATA_ERR));
                    self.regs.w32(IDSTS, is);
                    irq.ack();
                }
            }
        } else {
            poll_until(timeout, || {
                ints = self.regs.r32(RINTSTS);
                ists = self.regs.r32(IDSTS);
                done(ints, ists)
            })
        };
        if self.irq.is_some() {
            self.regs.w32(CTRL, self.regs.r32(CTRL) & !CTRL_INT_ENABLE);
            self.regs.w32(INTMASK, 0);
        }
        if !ok {
            let idmac = self.idmac.as_ref().expect("IDMAC");
            let des0 = unsafe { std::ptr::read_volatile(&idmac.desc[0][0]) };
            error!(
                "{}: DMA state: CTRL {:#010x} BMOD {:#010x} DBADDR {:#010x} DSCADDR {:#010x} BUFADDR {:#010x} STATUS {:#010x}; ring at {:#x} des0 {des0:#010x}, buffer at {:#x}",
                self.name,
                self.regs.r32(CTRL),
                self.regs.r32(BMOD),
                self.regs.r32(DBADDR),
                self.regs.r32(0x094),
                self.regs.r32(0x098),
                self.regs.r32(STATUS),
                idmac.desc.physical(),
                idmac.buf.physical()
            );
        }
        self.idmac_stop();
        self.regs.w32(RINTSTS, 0xffff_ffff);
        if ints & INT_DATA_ERR != 0 {
            return Err(CmdError::Data(ints));
        }
        if ists & IDSTS_ERR != 0 {
            error!("{}: IDMAC error, IDSTS {ists:#010x}", self.name);
            return Err(CmdError::Hw("IDMAC error"));
        }
        if !ok {
            error!(
                "{}: DMA transfer timeout, RINTSTS {ints:#010x} IDSTS {ists:#010x}",
                self.name
            );
            return Err(CmdError::Hw("DMA transfer timeout"));
        }
        Ok(r[0])
    }

    /// Reset controller state machines and try to bring the card back to
    /// the transfer state after a failed transfer.
    fn recover(&mut self) {
        warn!("{}: recovering after error", self.name);
        if self.idmac.is_some() {
            self.idmac_stop();
        }
        if !self.reset_ctrl(CTRL_ALL_RESET) {
            error!("{}: controller reset during recovery timed out", self.name);
        }
        self.regs.w32(RINTSTS, 0xffff_ffff);
        // After a CTRL reset the CIU needs a clock register update.
        if let Err(e) = self.update_clock() {
            error!("{}: clock update after reset failed: {e:?}", self.name);
        }
        // Abort any ongoing data transfer on the card side.
        let _ = self.cmd(12, 0, Resp::R1b);
        let _ = self.wait_not_busy(Duration::from_secs(2));
        match self.cmd(13, self.rca << 16, Resp::R1) {
            Ok(r) => info!(
                "{}: card status after recovery {:#010x} ({})",
                self.name,
                r[0],
                card::state_name(card::r1_state(r[0]))
            ),
            Err(e) => error!("{}: CMD13 after recovery failed: {e:?}", self.name),
        }
    }

    fn wait_card_ready(&self, timeout: Duration) -> CmdResult<u32> {
        let deadline = Deadline::new(timeout);
        loop {
            let st = self.cmd(13, self.rca << 16, Resp::R1)?[0];
            if card::r1_state(st) == card::STATE_TRAN && st & card::R1_READY_FOR_DATA != 0 {
                return Ok(st);
            }
            if deadline.expired() {
                error!(
                    "{}: card not ready, status {st:#010x} ({})",
                    self.name,
                    card::state_name(card::r1_state(st))
                );
                return Err(CmdError::Hw("card ready timeout"));
            }
            if card::r1_state(st) != card::STATE_PRG {
                std::thread::yield_now();
            }
        }
    }

    fn init_card(&mut self, opts: &Options) -> std::result::Result<(), String> {
        let name = self.name.clone();
        // CMD0: GO_IDLE_STATE (with 80 init clocks)
        self.cmd(0, 0, Resp::None)
            .map_err(|e| format!("CMD0 failed: {e:?}"))?;
        sleep_ms(2);

        // CMD8: SEND_IF_COND, 2.7-3.6 V, check pattern 0xAA
        let v2 = match self.cmd(8, 0x1aa, Resp::R1) {
            Ok(r) => {
                if r[0] & 0xfff != 0x1aa {
                    return Err(format!("CMD8 bad echo {:#x}", r[0]));
                }
                true
            }
            Err(CmdError::Timeout) => {
                info!("{name}: no CMD8 response, SD v1.x card (or MMC)");
                false
            }
            Err(e) => return Err(format!("CMD8 failed: {e:?}")),
        };

        // ACMD41 until the card leaves busy state.
        let hcs = if v2 { 1 << 30 } else { 0 };
        let deadline = Deadline::new(Duration::from_millis(2000));
        let ocr = loop {
            let r = self
                .app_cmd(41, hcs | 0x00ff_8000, Resp::R3)
                .map_err(|e| format!("ACMD41 failed: {e:?} (not an SD memory card?)"))?;
            if r[0] & (1 << 31) != 0 {
                break r[0];
            }
            if deadline.expired() {
                return Err(format!("card stayed busy in ACMD41 (OCR {:#x})", r[0]));
            }
            sleep_ms(10);
        };
        self.card.sectors = v2 && ocr & (1 << 30) != 0;
        info!(
            "{name}: OCR {ocr:#010x}: {}",
            if self.card.sectors {
                "SDHC/SDXC (block addressed)"
            } else {
                "SDSC (byte addressed)"
            }
        );

        // CMD2: ALL_SEND_CID
        let cid = Reg128 {
            raw: self
                .cmd(2, 0, Resp::R2)
                .map_err(|e| format!("CMD2 failed: {e:?}"))?,
        };
        self.card.cid = cid.raw;
        info!("{name}: CID {}", card::sd_cid_string(&cid));

        // CMD3: SEND_RELATIVE_ADDR
        let r = self
            .cmd(3, 0, Resp::R1)
            .map_err(|e| format!("CMD3 failed: {e:?}"))?;
        self.rca = r[0] >> 16;
        debug!("{name}: RCA {:#x}", self.rca);

        // CMD9: SEND_CSD
        let csd = Reg128 {
            raw: self
                .cmd(9, self.rca << 16, Resp::R2)
                .map_err(|e| format!("CMD9 failed: {e:?}"))?,
        };
        self.card.blocks =
            card::sd_csd_blocks(&csd).ok_or_else(|| format!("unknown CSD structure {:?}", csd))?;
        self.card.check_capacity()?;
        let ccc = card::csd_ccc(&csd);
        info!(
            "{name}: CSD {:08x}{:08x}{:08x}{:08x}: version {}, {} blocks ({}), CCC {ccc:#x}",
            csd.raw[3],
            csd.raw[2],
            csd.raw[1],
            csd.raw[0],
            csd.bits(127, 126) + 1,
            self.card.blocks,
            card::size_string(self.card.blocks)
        );

        // CMD7: SELECT_CARD
        self.cmd(7, self.rca << 16, Resp::R1b)
            .map_err(|e| format!("CMD7 failed: {e:?}"))?;

        // Bus width
        if opts.bus_width >= 4 {
            match self.app_cmd(6, 2, Resp::R1) {
                Ok(_) => {
                    self.regs.w32(CTYPE, CTYPE_4BIT);
                    info!("{name}: bus width 4 bit");
                }
                Err(e) => warn!("{name}: ACMD6 (4-bit) failed: {e:?}, staying at 1 bit"),
            }
        } else {
            info!("{name}: bus width 1 bit");
        }

        if !self.card.sectors {
            self.cmd(16, BLOCK_SIZE as u32, Resp::R1)
                .map_err(|e| format!("CMD16 failed: {e:?}"))?;
        }

        let mut target = DS_CLOCK_HZ;
        if opts.high_speed {
            if ccc & (1 << 10) != 0 && self.switch_high_speed() {
                target = HS_CLOCK_HZ;
            } else {
                warn!("{name}: high-speed mode not available, staying at default speed");
            }
        }
        if let Some(max) = opts.max_hz {
            target = target.min(max);
        }
        // Sanity check: read block 0. Some cards (seen with a 1 TB SanDisk
        // SDXC) give data CRC errors at 50 MHz with the 0° sample phase:
        // try the other phases first, then the default-speed clock, which
        // is valid in either timing mode, before giving up.
        let mut blk = [0u8; BLOCK_SIZE];
        loop {
            self.set_clock(target)
                .map_err(|e| format!("setting transfer clock failed: {e:?}"))?;
            let result = self.read_blocks(0, &mut blk);
            let result = match (result, &opts.sample_phase) {
                (Err(e), Some(cru)) if target > DS_CLOCK_HZ => {
                    // read_blocks has already recovered the controller.
                    let (passes, selected) = crate::phase::tune(
                        |degrees| cru.set_sdmmc_phases(90, degrees),
                        || self.read_blocks(0, &mut blk).is_ok(),
                    );
                    info!(
                        "{name}: sample phases 0/90/180/270: {passes:?} -> {}",
                        selected.map_or("none".to_string(), |degrees| format!("{degrees}°"))
                    );
                    selected.map(|_| ()).ok_or(e)
                }
                (result, _) => result,
            };
            match result {
                Ok(()) => break,
                Err(e) if target > DS_CLOCK_HZ => {
                    warn!(
                        "{name}: test read at {} MHz failed ({e:?}); retrying at {} MHz",
                        target / 1_000_000,
                        DS_CLOCK_HZ / 1_000_000
                    );
                    target = DS_CLOCK_HZ;
                }
                Err(e) => return Err(format!("test read of block 0 failed: {e:?}")),
            }
        }
        info!(
            "{name}: block 0 read OK at {} Hz (signature {:02x}{:02x})",
            self.clock_hz,
            blk[510],
            blk[511]
        );
        Ok(())
    }

    /// CMD6 switch to high-speed (50 MHz) timing. Returns true on success.
    fn switch_high_speed(&mut self) -> bool {
        let mut status = [0u8; 64];
        // Check function: group 1 = high speed (1), others unchanged.
        if let Err(e) = self.data_cmd(6, 0x00ff_fff1, 64, 1, DataDir::Read(&mut status)) {
            warn!("{}: CMD6 check failed: {e:?}", self.name);
            self.recover();
            return false;
        }
        // Bits 415:400 = group 1 support; bit 401 = high speed.
        if status[13] & 0x02 == 0 {
            info!("{}: card does not support high-speed", self.name);
            return false;
        }
        if let Err(e) = self.data_cmd(6, 0x80ff_fff1, 64, 1, DataDir::Read(&mut status)) {
            warn!("{}: CMD6 switch failed: {e:?}", self.name);
            self.recover();
            return false;
        }
        // Bits 379:376 = function selected in group 1.
        if status[16] & 0x0f != 1 {
            warn!("{}: CMD6 switch result {:#x}", self.name, status[16]);
            return false;
        }
        info!("{}: switched to high-speed timing", self.name);
        true
    }

    fn read_blocks(&mut self, block: u64, buf: &mut [u8]) -> CmdResult<()> {
        let count = buf.len() / BLOCK_SIZE;
        let arg = self
            .card
            .command_arg(block, count)
            .ok_or(CmdError::Hw("block range cannot be addressed"))?;
        let res = if self.idmac.is_some() && buf.len() <= BOUNCE_LEN {
            let idx = if count == 1 { 17 } else { 18 };
            let mut r = self.data_cmd_dma(idx, arg, count, false);
            if r.is_ok() && count > 1 {
                r = self.cmd(12, 0, Resp::R1b).map(|_| 0).and(r);
            }
            if r.is_ok() {
                let src = &self.idmac.as_ref().expect("IDMAC").buf[..buf.len()];
                buf.copy_from_slice(src);
            }
            r
        } else if count == 1 {
            self.data_cmd(17, arg, BLOCK_SIZE, 1, DataDir::Read(buf))
        } else {
            let r = self.data_cmd(18, arg, BLOCK_SIZE, count, DataDir::Read(buf));
            if r.is_ok() {
                self.cmd(12, 0, Resp::R1b).map(|_| 0).and(r)
            } else {
                r
            }
        };
        match res {
            Ok(r1) if r1 & card::R1_XFER_ERRORS != 0 => {
                error!("{}: read status error {r1:#010x}", self.name);
                self.recover();
                Err(CmdError::Hw("card reported read error"))
            }
            Ok(_) => Ok(()),
            Err(e) => {
                error!(
                    "{}: read of {count} blocks at {block} failed: {e:?}",
                    self.name
                );
                self.recover();
                Err(e)
            }
        }
    }

    fn write_blocks(&mut self, block: u64, buf: &[u8]) -> CmdResult<()> {
        let count = buf.len() / BLOCK_SIZE;
        let arg = self
            .card
            .command_arg(block, count)
            .ok_or(CmdError::Hw("block range cannot be addressed"))?;
        let res = if self.idmac.is_some() && buf.len() <= BOUNCE_LEN {
            self.idmac.as_mut().expect("IDMAC").buf[..buf.len()].copy_from_slice(buf);
            let idx = if count == 1 { 24 } else { 25 };
            let r = self.data_cmd_dma(idx, arg, count, true);
            if r.is_ok() && count > 1 {
                self.cmd(12, 0, Resp::R1b).map(|_| 0).and(r)
            } else {
                r
            }
        } else if count == 1 {
            self.data_cmd(24, arg, BLOCK_SIZE, 1, DataDir::Write(buf))
        } else {
            let r = self.data_cmd(25, arg, BLOCK_SIZE, count, DataDir::Write(buf));
            if r.is_ok() {
                self.cmd(12, 0, Resp::R1b).map(|_| 0).and(r)
            } else {
                r
            }
        };
        let res = res.and_then(|r1| {
            if r1 & card::R1_XFER_ERRORS != 0 {
                error!("{}: write command status error {r1:#010x}", self.name);
                return Err(CmdError::Hw("card rejected write"));
            }
            // Wait until programming has finished and check the outcome.
            let st = self.wait_card_ready(Duration::from_secs(5))?;
            if st & card::R1_XFER_ERRORS != 0 {
                error!("{}: write programming status error {st:#010x}", self.name);
                return Err(CmdError::Hw("card reported write error"));
            }
            Ok(())
        });
        if let Err(e) = &res {
            error!(
                "{}: write of {count} blocks at {block} failed: {e:?}",
                self.name
            );
            self.recover();
        }
        res
    }

    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }
}

impl Disk for DwMmc {
    fn block_size(&self) -> u32 {
        BLOCK_SIZE as u32
    }

    fn size(&self) -> u64 {
        self.card.blocks * BLOCK_SIZE as u64
    }

    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize> {
        if !buffer.len().is_multiple_of(BLOCK_SIZE) {
            return Err(Error::new(EINVAL));
        }
        if block >= self.card.blocks {
            return if buffer.is_empty() {
                Ok(0)
            } else {
                Err(Error::new(EOVERFLOW))
            };
        }
        let avail = ((self.card.blocks - block) as usize).saturating_mul(BLOCK_SIZE);
        let len = buffer.len().min(avail);
        let _transfer = self.recovery.hold()?;
        let mut done = 0;
        while done < len {
            self.check_resume()?;
            let chunk = (len - done).min(MAX_BLOCKS_PER_CMD * BLOCK_SIZE);
            let lba = block + (done / BLOCK_SIZE) as u64;
            if self
                .read_blocks(lba, &mut buffer[done..done + chunk])
                .is_err()
            {
                // A suspend may have interrupted the first attempt.
                self.check_resume()?;
                self.read_blocks(lba, &mut buffer[done..done + chunk])
                    .map_err(|_| Error::new(EIO))?;
            }
            done += chunk;
        }
        Ok(done)
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> Result<usize> {
        if !buffer.len().is_multiple_of(BLOCK_SIZE) {
            return Err(Error::new(EINVAL));
        }
        if block >= self.card.blocks {
            return if buffer.is_empty() {
                Ok(0)
            } else {
                Err(Error::new(EOVERFLOW))
            };
        }
        let avail = ((self.card.blocks - block) as usize).saturating_mul(BLOCK_SIZE);
        let len = buffer.len().min(avail);
        let _transfer = self.recovery.hold()?;
        let mut done = 0;
        while done < len {
            self.check_resume()?;
            let chunk = (len - done).min(MAX_BLOCKS_PER_CMD * BLOCK_SIZE);
            let lba = block + (done / BLOCK_SIZE) as u64;
            if self.write_blocks(lba, &buffer[done..done + chunk]).is_err() {
                self.check_resume()?;
                self.write_blocks(lba, &buffer[done..done + chunk])
                    .map_err(|_| Error::new(EIO))?;
            }
            done += chunk;
        }
        Ok(done)
    }
}
