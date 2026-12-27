//! Arasan SDHCI 5.1 (SD Host Controller spec 3.0) eMMC driver for RK3399.
//!
//! Data transfers use ADMA2 through a bounce buffer, with completion
//! interrupts when the device tree interrupt can be opened (PIO reads
//! otherwise). The device is read-only unless writes are enabled
//! (`--rw`); even then, writes to blocks 34..65535 are refused: on the
//! Pinebook Pro that range holds the boot loader (idbloader at block 64,
//! U-Boot at 16384), while blocks 0..33 (protective MBR and primary GPT)
//! stay writable for partitioning. Erase, write-protect, lock and
//! CID/CSD programming commands are never sent; CMD6 SWITCH is limited to
//! the volatile BUS_WIDTH and HS_TIMING bytes.
//!
//! Speed: HS200 (SDR at the 198 MHz base clock, 1.8 V, with hardware
//! tuning) when the device supports it and `--max-khz` allows it; else High
//! Speed SDR at 52 MHz (legacy timing at <= 26 MHz otherwise), 8/4/1-bit.
//! No HS400.
//!
//! Reset strategy: we never use SOFTWARE_RESET_ALL, which would reset the
//! clock/power configuration done by firmware; only the CMD and DAT line
//! resets are used, and the clock divider is reprogrammed explicitly.
//!
//! The RK3399 eMMC PHY (in the GRF) is handled like Linux
//! sdhci-of-arasan.c / phy-rockchip-emmc.c: the PHY is power cycled around
//! clock changes above 400 kHz, and left alone for identification-speed
//! clocks.

use std::time::Duration;

use driver_block::Disk;
use log::{error, info, warn};
use syscall::{Error, Result, EACCES, EINVAL, EIO, EOVERFLOW, EROFS};

use common::dma::Dma;

use crate::card::{self, Reg128, BLOCK_SIZE};
use crate::hw::{delay_us, hiword_update, poll_until, sleep_ms, Deadline, IrqWaiter, Mmio};

// SDHCI registers
const BLOCK_SIZE_REG: usize = 0x04;
const BLOCK_COUNT: usize = 0x06;
const ARGUMENT: usize = 0x08;
const TRANSFER_MODE: usize = 0x0c;
const COMMAND: usize = 0x0e;
const RESPONSE: usize = 0x10;
const BUFFER: usize = 0x20;
const PRESENT_STATE: usize = 0x24;
const HOST_CONTROL: usize = 0x28;
const POWER_CONTROL: usize = 0x29;
const CLOCK_CONTROL: usize = 0x2c;
const TIMEOUT_CONTROL: usize = 0x2e;
const SOFTWARE_RESET: usize = 0x2f;
const INT_STATUS: usize = 0x30;
const INT_ENABLE: usize = 0x34;
const SIGNAL_ENABLE: usize = 0x38;
const HOST_CONTROL2: usize = 0x3e;
const CAPABILITIES: usize = 0x40;
const CAPABILITIES_1: usize = 0x44;
const ADMA_ERROR: usize = 0x54;
const ADMA_ADDRESS: usize = 0x58;
const ADMA_ADDRESS_HI: usize = 0x5c;
const HOST_VERSION: usize = 0xfe;

// TRANSFER_MODE
const TRNS_DMA: u16 = 0x01;
const TRNS_BLK_CNT_EN: u16 = 0x02;
const TRNS_AUTO_CMD12: u16 = 0x04;
const TRNS_READ: u16 = 0x10;
const TRNS_MULTI: u16 = 0x20;

// COMMAND flags
const CMD_RESP_LONG: u16 = 0x01;
const CMD_RESP_SHORT: u16 = 0x02;
const CMD_RESP_SHORT_BUSY: u16 = 0x03;
const CMD_CRC: u16 = 0x08;
const CMD_INDEX: u16 = 0x10;
const CMD_DATA: u16 = 0x20;

// PRESENT_STATE
const PRES_CMD_INHIBIT: u32 = 1 << 0;
const PRES_DATA_INHIBIT: u32 = 1 << 1;
const PRES_BUF_RD_EN: u32 = 1 << 11;

// HOST_CONTROL
const CTRL_4BITBUS: u8 = 0x02;
const CTRL_HISPD: u8 = 0x04;
const CTRL_DMA_MASK: u8 = 0x18;
const CTRL_ADMA2_32: u8 = 0x10;
const CTRL_8BITBUS: u8 = 0x20;

// HOST_CONTROL2
const CTRL2_UHS_MASK: u16 = 0x0007;
/// UHS mode SDR104, which is also the HS200 setting (Linux sdhci_set_uhs_signaling).
const CTRL2_UHS_SDR104: u16 = 0x0003;
const CTRL2_VDD_180: u16 = 0x0008;
const CTRL2_EXEC_TUNING: u16 = 0x0040;
const CTRL2_TUNED_CLK: u16 = 0x0080;
const CTRL2_PRESET_VAL_ENABLE: u16 = 0x8000;

// POWER_CONTROL
const POWER_ON: u8 = 0x01;
const POWER_180: u8 = 0x0a;
const POWER_300: u8 = 0x0c;
const POWER_330: u8 = 0x0e;

// CLOCK_CONTROL
const CLOCK_INT_EN: u16 = 0x0001;
const CLOCK_INT_STABLE: u16 = 0x0002;
const CLOCK_CARD_EN: u16 = 0x0004;

// SOFTWARE_RESET
const RESET_CMD: u8 = 0x02;
const RESET_DATA: u8 = 0x04;

// INT_STATUS (32-bit view: normal in [15:0], error in [31:16])
const INT_CMD_COMPLETE: u32 = 1 << 0;
const INT_XFER_COMPLETE: u32 = 1 << 1;
const INT_BUF_WR_READY: u32 = 1 << 4;
const INT_BUF_RD_READY: u32 = 1 << 5;
const INT_ERROR: u32 = 1 << 15;
const INT_CMD_TIMEOUT: u32 = 1 << 16;
const INT_ADMA_ERROR: u32 = 1 << 25;
const INT_ERR_MASK: u32 = 0x03ff_0000;
const INT_ENABLE_MASK: u32 =
    INT_CMD_COMPLETE | INT_XFER_COMPLETE | INT_BUF_WR_READY | INT_BUF_RD_READY | INT_ERR_MASK;

/// Opcodes this driver must never send to the eMMC (erase, write
/// protection, lock/unlock, program CID/CSD, ...).
const FORBIDDEN_OPCODES: &[u32] = &[20, 26, 27, 28, 29, 35, 36, 38, 39, 40, 42, 49, 53, 54];
/// Data writes; only sent when writes are enabled.
const WRITE_OPCODES: &[u32] = &[24, 25];

/// Blocks that are never written: after the primary GPT (blocks 0..33) up
/// to 32 MiB, where the RK3399 boot loader lives.
pub const PROTECTED_BLOCKS: std::ops::Range<u64> = 34..65536;

/// Blocks per read/write command (1 MiB): large commands amortize the
/// per-command overhead (about 40% of the time at 128 KiB).
const MAX_BLOCKS_PER_CMD: usize = 2048;
/// ADMA2 bounce buffer: the largest single block command.
const BOUNCE_LEN: usize = MAX_BLOCKS_PER_CMD * BLOCK_SIZE;
/// Bytes per ADMA2 descriptor (at most 64 KiB).
const ADMA_DESC_LEN: usize = 32 * 1024;
const ADMA_NDESC: usize = BOUNCE_LEN / ADMA_DESC_LEN;
const ADMA_VALID: u32 = 1 << 0;
const ADMA_END: u32 = 1 << 1;
const ADMA_TRAN: u32 = 2 << 4;

/// ADMA2 (32-bit) descriptor table and bounce buffer in uncached DMA memory
/// below 4 GiB.
struct Adma {
    desc: Dma<[[u32; 2]; ADMA_NDESC]>,
    buf: Dma<[u8; BOUNCE_LEN]>,
}

impl Adma {
    fn new() -> std::result::Result<Self, String> {
        let desc = Dma::<[[u32; 2]; ADMA_NDESC]>::zeroed()
            .map(|d| unsafe { d.assume_init() })
            .map_err(|e| format!("descriptor allocation failed: {e}"))?;
        let buf = Dma::<[u8; BOUNCE_LEN]>::zeroed()
            .map(|d| unsafe { d.assume_init() })
            .map_err(|e| format!("bounce buffer allocation failed: {e}"))?;
        if desc.physical() + size_of::<[[u32; 2]; ADMA_NDESC]>() > 1 << 32
            || buf.physical() + BOUNCE_LEN > 1 << 32
        {
            return Err("DMA memory above 4 GiB".into());
        }
        Ok(Self { desc, buf })
    }

    /// Describe the first `len` bytes of the bounce buffer.
    fn prepare(&mut self, len: usize) {
        let buf_phys = self.buf.physical() as u32;
        let n = len.div_ceil(ADMA_DESC_LEN);
        for i in 0..n {
            let size = (len - i * ADMA_DESC_LEN).min(ADMA_DESC_LEN) as u32;
            let mut attr = ADMA_VALID | ADMA_TRAN;
            if i == n - 1 {
                attr |= ADMA_END;
            }
            let d = &mut self.desc[i];
            unsafe {
                std::ptr::write_volatile(&mut d[1], buf_phys + (i * ADMA_DESC_LEN) as u32);
                std::ptr::write_volatile(&mut d[0], attr | (size & 0xffff) << 16);
            }
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Data phase of a command.
#[derive(Clone, Copy)]
struct DataSetup {
    blksz: usize,
    blocks: usize,
    write: bool,
    dma: bool,
}

/// EXT_CSD byte indices
const EXT_CSD_PARTITION_CONFIG: usize = 179;
const EXT_CSD_BUS_WIDTH: u32 = 183;
const EXT_CSD_REV: usize = 192;
const EXT_CSD_CARD_TYPE: usize = 196;
const EXT_CSD_SEC_COUNT: usize = 212;

const ID_CLOCK_HZ: u32 = 400_000;
const LEGACY_CLOCK_HZ: u32 = 26_000_000;
const HS_CLOCK_HZ: u32 = 52_000_000;
const HS200_CLOCK_HZ: u32 = 200_000_000;
/// EXT_CSD CARD_TYPE: HS200 SDR at 1.8 V.
const CARD_TYPE_HS200_18V: u8 = 0x10;
/// SEND_TUNING_BLOCK_HS200; Linux tries up to 40 tuning blocks.
const CMD_SEND_TUNING_BLOCK_HS200: u32 = 21;
const MAX_TUNING_LOOP: usize = 40;
const EXT_CSD_HS_TIMING: u32 = 185;
/// Clocks at or below this are "too slow" for the PHY DLL (Linux
/// PHY_CLK_TOO_SLOW_HZ).
const PHY_CLK_TOO_SLOW_HZ: u32 = 400_000;
const RCA: u32 = 1;

pub const BASE_HZ_FALLBACK: u64 = 200_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Resp {
    None,
    R1,
    R1b,
    R2,
    R3,
}

// Variant payloads are only used through Debug formatting in logs.
#[allow(dead_code)]
#[derive(Debug)]
enum CmdError {
    Timeout,
    Error(u32),
    Hw(&'static str),
}

type CmdResult<T> = std::result::Result<T, CmdError>;

// ---------------------------------------------------------------------------
// RK3399 eMMC PHY (GRF_EMMCPHY_CON0..6, STATUS)
// ---------------------------------------------------------------------------

const PHY_CON0: usize = 0x00;
const PHY_CON2: usize = 0x08;
const PHY_CON6: usize = 0x18;
const PHY_STATUS: usize = 0x20;

const PHY_PDB_SHIFT: u32 = 0;
const PHY_ENDLL_SHIFT: u32 = 1;
const PHY_DR_SHIFT: u32 = 4;
const PHY_OTAPDLYSEL_SHIFT: u32 = 7;
const PHY_OTAPDLYENA_SHIFT: u32 = 11;
const PHY_FREQSEL_SHIFT: u32 = 12;
const PHY_REN_STRB_SHIFT: u32 = 9;
const PHY_CALDONE_BIT: u32 = 1 << 6;
const PHY_DLLRDY_BIT: u32 = 1 << 5;

pub struct EmmcPhy {
    regs: Mmio,
    is_on: bool,
}

impl EmmcPhy {
    pub fn new(phys: usize) -> std::result::Result<Self, String> {
        let regs = Mmio::map(phys, 0x24, true)?;
        let con0 = regs.r32(PHY_CON0);
        let con6 = regs.r32(PHY_CON6);
        let status = regs.r32(PHY_STATUS);
        let pdb = con6 & 1 != 0;
        let endll = con6 & 2 != 0;
        let caldone = status & PHY_CALDONE_BIT != 0;
        let dllrdy = status & PHY_DLLRDY_BIT != 0;
        info!(
            "emmc phy at {phys:#x}: CON0 {con0:#06x} CON6 {con6:#06x} STATUS {status:#x}: powered {pdb}, DLL enabled {endll}, caldone {caldone}, DLL ready {dllrdy}, freqsel {}",
            (con0 >> PHY_FREQSEL_SHIFT) & 3
        );
        // Like Linux (is_phy_on starts out false), treat the PHY as off so
        // it is power cycled into a known configuration during init,
        // regardless of what the firmware left behind.
        Ok(Self { regs, is_on: false })
    }

    fn power_off(&mut self) {
        self.regs.w32(PHY_CON6, hiword_update(0, 1, PHY_PDB_SHIFT));
        self.regs
            .w32(PHY_CON6, hiword_update(0, 1, PHY_ENDLL_SHIFT));
        self.is_on = false;
    }

    /// Power on the PHY for a card clock of `rate` Hz (Linux
    /// rockchip_emmc_phy_power_on with default DT settings: 50 ohm drive,
    /// output tap delay enabled with select 4, strobe pull-down disabled).
    fn power_on(&mut self, rate: u32) -> bool {
        self.regs.w32(PHY_CON6, hiword_update(0, 7, PHY_DR_SHIFT));
        self.regs
            .w32(PHY_CON0, hiword_update(1, 1, PHY_OTAPDLYENA_SHIFT));
        self.regs
            .w32(PHY_CON0, hiword_update(4, 0xf, PHY_OTAPDLYSEL_SHIFT));
        self.regs
            .w32(PHY_CON2, hiword_update(0, 1, PHY_REN_STRB_SHIFT));

        // Keep PDB and ENDLL low to initialize the CALIO state machine.
        self.power_off();
        delay_us(3);
        self.regs.w32(PHY_CON6, hiword_update(1, 1, PHY_PDB_SHIFT));
        if !poll_until(Duration::from_millis(5), || {
            self.regs.r32(PHY_STATUS) & PHY_CALDONE_BIT != 0
        }) {
            error!("emmc phy: calibration did not complete");
            return false;
        }
        let freqsel = match rate {
            0..=74_999_999 => 1,            // 50 MHz
            75_000_000..=124_999_999 => 2,  // 100 MHz
            125_000_000..=174_999_999 => 3, // 150 MHz
            _ => 0,                         // 200 MHz
        };
        self.regs
            .w32(PHY_CON0, hiword_update(freqsel, 3, PHY_FREQSEL_SHIFT));
        self.regs
            .w32(PHY_CON6, hiword_update(1, 1, PHY_ENDLL_SHIFT));
        self.is_on = true;
        if rate == 0 {
            return true;
        }
        if !poll_until(Duration::from_millis(50), || {
            self.regs.r32(PHY_STATUS) & PHY_DLLRDY_BIT != 0
        }) {
            // Linux treats this as an error too; at legacy speeds data
            // transfer timing does not depend on the DLL, so continue.
            warn!(
                "emmc phy: DLL did not lock at {rate} Hz (STATUS {:#x})",
                self.regs.r32(PHY_STATUS)
            );
            return false;
        }
        info!("emmc phy: powered on, freqsel {freqsel}, DLL locked at {rate} Hz");
        true
    }
}

// ---------------------------------------------------------------------------
// Host controller
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Options {
    pub bus_width: u32,
    pub max_hz: Option<u32>,
    /// Allow data writes (outside `PROTECTED_BLOCKS`).
    pub writable: bool,
    /// Use PIO instead of ADMA2.
    pub pio: bool,
}

pub struct Sdhci {
    regs: Mmio,
    phy: Option<EmmcPhy>,
    base_hz: u64,
    spec_v3: bool,
    clock_hz: u32,
    blocks: u64,
    sector_mode: bool,
    name: String,
    writable: bool,
    adma: Option<Adma>,
    irq: Option<IrqWaiter>,
    /// Running at HS200: re-tune after transfer errors. The bus width, for the tuning block
    /// size.
    hs200: bool,
    bus_width: u32,
    /// Kept for re-initializing after a system suspend.
    opts: Options,
    caps: u32,
    resume: Option<common::resume::ResumeWatch>,
}

impl Sdhci {
    pub fn new(
        phys: usize,
        size: usize,
        base_hz: Option<u64>,
        phy: Option<EmmcPhy>,
        opts: &Options,
        name: String,
    ) -> std::result::Result<Self, String> {
        let regs = Mmio::map(phys, size.clamp(0x100, 0x1000), true)?;
        let version = regs.r16(HOST_VERSION);
        let spec = version & 0xff;
        let caps = regs.r32(CAPABILITIES);
        let caps1 = regs.r32(CAPABILITIES_1);
        let spec_v3 = spec >= 2;
        let caps_base_mhz = if spec_v3 {
            (caps >> 8) & 0xff
        } else {
            (caps >> 8) & 0x3f
        };
        info!(
            "{name}: SDHCI at {phys:#x}: version {version:#06x} (spec {}), CAPS {caps:#010x} {caps1:#010x} (base clock field {caps_base_mhz} MHz, 8-bit {}, 3.3V {}, 1.8V {})",
            match spec {
                0 => "1.00",
                1 => "2.00",
                2 => "3.00",
                3 => "4.00",
                4 => "4.10",
                5 => "4.20",
                _ => "?",
            },
            caps & (1 << 18) != 0,
            caps & (1 << 24) != 0,
            caps & (1 << 26) != 0,
        );
        info!(
            "{name}: firmware state: PRESENT {:#010x} HOST_CTRL {:#04x} POWER {:#04x} CLOCK {:#06x} HOST_CTRL2 {:#06x} INT_STATUS {:#010x}",
            regs.r32(PRESENT_STATE),
            regs.r8(HOST_CONTROL),
            regs.r8(POWER_CONTROL),
            regs.r16(CLOCK_CONTROL),
            regs.r16(HOST_CONTROL2),
            regs.r32(INT_STATUS),
        );

        let base_hz = match base_hz {
            Some(hz) => {
                if caps_base_mhz != 0 && u64::from(caps_base_mhz) * 1_000_000 != hz {
                    warn!(
                        "{name}: CRU clk_emmc {hz} Hz differs from CAPS base clock {caps_base_mhz} MHz; using CRU value"
                    );
                }
                hz
            }
            None if caps_base_mhz != 0 => {
                // Assume the larger of CAPS and the fallback, so that the
                // resulting card clock can only be slower than intended.
                (u64::from(caps_base_mhz) * 1_000_000).max(BASE_HZ_FALLBACK)
            }
            None => BASE_HZ_FALLBACK,
        };
        info!("{name}: using base clock {base_hz} Hz");

        let mut host = Self {
            regs,
            phy,
            base_hz,
            spec_v3,
            clock_hz: 0,
            blocks: 0,
            sector_mode: false,
            name,
            writable: opts.writable,
            adma: None,
            irq: None,
            hs200: false,
            bus_width: 1,
            opts: *opts,
            caps,
            resume: None,
        };
        if !opts.pio && caps & (1 << 19) != 0 {
            match Adma::new() {
                Ok(adma) => host.adma = Some(adma),
                Err(err) => warn!("{}: ADMA2 unavailable: {err}; using PIO", host.name),
            }
        }
        host.init_controller(caps)?;
        host.init_card(opts, caps)?;
        Ok(host)
    }

    fn reset_lines(&self, mask: u8) -> bool {
        self.regs.w8(SOFTWARE_RESET, mask);
        poll_until(Duration::from_millis(100), || {
            self.regs.r8(SOFTWARE_RESET) & mask == 0
        })
    }

    fn init_controller(&mut self, caps: u32) -> std::result::Result<(), String> {
        let name = self.name.clone();
        if !self.reset_lines(RESET_CMD | RESET_DATA) {
            return Err("CMD/DAT line reset timed out".to_string());
        }
        self.regs.w32(SIGNAL_ENABLE, 0);
        self.regs.w32(INT_ENABLE, INT_ENABLE_MASK);
        self.regs.w32(INT_STATUS, 0xffff_ffff);

        // Legacy timing, no presets, no tuning; keep the signalling
        // voltage bit as configured by firmware (eMMC I/O is 1.8 V here).
        let ctrl2 = self.regs.r16(HOST_CONTROL2);
        let new2 = ctrl2
            & !(CTRL2_UHS_MASK | CTRL2_EXEC_TUNING | CTRL2_TUNED_CLK | CTRL2_PRESET_VAL_ENABLE);
        if new2 != ctrl2 {
            self.regs.w16(HOST_CONTROL2, new2);
        }
        info!(
            "{name}: HOST_CTRL2 {ctrl2:#06x} -> {new2:#06x} (1.8 V signalling bit {})",
            new2 & CTRL2_VDD_180 != 0
        );
        let ctrl = self.regs.r8(HOST_CONTROL);
        let dma = if self.adma.is_some() { CTRL_ADMA2_32 } else { 0 };
        self.regs.w8(
            HOST_CONTROL,
            (ctrl & !(CTRL_4BITBUS | CTRL_8BITBUS | CTRL_HISPD | CTRL_DMA_MASK)) | dma,
        );

        let pwr = self.regs.r8(POWER_CONTROL);
        if pwr & POWER_ON == 0 {
            let volt = if caps & (1 << 24) != 0 {
                POWER_330
            } else if caps & (1 << 25) != 0 {
                POWER_300
            } else {
                POWER_180
            };
            warn!(
                "{name}: bus power was off, enabling ({:#x})",
                volt | POWER_ON
            );
            self.regs.w8(POWER_CONTROL, volt);
            self.regs.w8(POWER_CONTROL, volt | POWER_ON);
            sleep_ms(10);
        }
        self.regs.w8(TIMEOUT_CONTROL, 0x0e);

        self.set_clock(ID_CLOCK_HZ);
        if self.clock_hz == 0 {
            return Err("internal clock did not become stable".to_string());
        }
        sleep_ms(2);
        Ok(())
    }

    /// Program the SDHCI clock divider. Returns the actual frequency, 0 on
    /// failure.
    fn set_clock_raw(&mut self, target: u32) -> u32 {
        self.regs.w16(CLOCK_CONTROL, 0);
        let target64 = u64::from(target);
        let (field, actual) = if self.spec_v3 {
            // 10-bit divider N: f = base / (2N), N = 0 is the undivided
            // base clock (HS200). (Linux's CLOCK_DIV_ZERO_BROKEN quirk only
            // applies to base clocks up to 25 MHz.)
            if target64 >= self.base_hz {
                (0, self.base_hz as u32)
            } else {
                let n = self.base_hz.div_ceil(2 * target64).clamp(1, 1023);
                let field = (((n & 0xff) << 8) | (((n >> 8) & 3) << 6)) as u16;
                (field, (self.base_hz / (2 * n)) as u32)
            }
        } else {
            // 8-bit power-of-two divisor: f = base / div, field = div / 2.
            let mut div: u64 = 2;
            while div < 256 && self.base_hz / div > target64 {
                div *= 2;
            }
            (
                (((div / 2) & 0xff) << 8) as u16,
                (self.base_hz / div) as u32,
            )
        };
        let clk = field | CLOCK_INT_EN;
        self.regs.w16(CLOCK_CONTROL, clk);
        if !poll_until(Duration::from_millis(150), || {
            self.regs.r16(CLOCK_CONTROL) & CLOCK_INT_STABLE != 0
        }) {
            error!("{}: internal clock never stabilised", self.name);
            return 0;
        }
        self.regs.w16(CLOCK_CONTROL, clk | CLOCK_CARD_EN);
        delay_us(100);
        actual
    }

    fn set_clock(&mut self, target: u32) {
        let phy_present = self.phy.is_some();
        let phy_on = self.phy.as_ref().is_some_and(|p| p.is_on);
        let ctrl_phy = phy_present && target > PHY_CLK_TOO_SLOW_HZ;
        if phy_present && !phy_on && target <= PHY_CLK_TOO_SLOW_HZ {
            // The PHY does not like to be powered on at ID-mode speeds:
            // power it on at a faster clock, then slam through to the slow
            // clock without power cycling (Linux does the same).
            let fast = self.set_clock_raw(50_000_000);
            if let Some(phy) = self.phy.as_mut() {
                phy.power_on(fast);
            }
        }
        if ctrl_phy {
            if let Some(phy) = self.phy.as_mut() {
                if phy.is_on {
                    phy.power_off();
                }
            }
        }
        let actual = self.set_clock_raw(target);
        if ctrl_phy {
            if let Some(phy) = self.phy.as_mut() {
                phy.power_on(actual);
            }
        }
        self.clock_hz = actual;
        info!(
            "{}: card clock {actual} Hz (requested {target} Hz)",
            self.name
        );
    }

    fn resp_flags(resp: Resp) -> u16 {
        match resp {
            Resp::None => 0,
            Resp::R1 => CMD_RESP_SHORT | CMD_CRC | CMD_INDEX,
            Resp::R1b => CMD_RESP_SHORT_BUSY | CMD_CRC | CMD_INDEX,
            Resp::R2 => CMD_RESP_LONG | CMD_CRC,
            Resp::R3 => CMD_RESP_SHORT,
        }
    }

    fn fail(&self, status: u32, data: bool) -> CmdError {
        self.regs.w32(INT_STATUS, 0xffff_ffff);
        let mask = if data {
            RESET_CMD | RESET_DATA
        } else {
            RESET_CMD
        };
        if !self.reset_lines(mask) {
            error!("{}: line reset timed out", self.name);
        }
        if status & INT_ERR_MASK == INT_CMD_TIMEOUT {
            CmdError::Timeout
        } else {
            CmdError::Error(status)
        }
    }

    /// Issue a command; for data commands also set up block size/count and
    /// the transfer mode (read only). Does not transfer data.
    fn send_cmd(
        &self,
        idx: u32,
        arg: u32,
        resp: Resp,
        data: Option<DataSetup>,
    ) -> CmdResult<[u32; 4]> {
        // Hard guards: no erase/protect/lock commands, data writes only when
        // enabled, CMD6 only for the volatile bus width and timing bytes.
        assert!(
            !FORBIDDEN_OPCODES.contains(&idx),
            "emmc: refusing to send erase/protect class command CMD{idx}"
        );
        assert!(
            self.writable || !WRITE_OPCODES.contains(&idx),
            "emmc: refusing write command CMD{idx} on a read-only device"
        );
        assert_eq!(
            data.is_some_and(|d| d.write),
            WRITE_OPCODES.contains(&idx),
            "emmc: CMD{idx} with mismatched data direction"
        );
        if idx == 6 {
            let index = (arg >> 16) & 0xff;
            assert!(
                (index == EXT_CSD_BUS_WIDTH || index == EXT_CSD_HS_TIMING) && (arg >> 24) & 3 == 3,
                "emmc: refusing CMD6 with argument {arg:#x}"
            );
        }

        let busy = data.is_some() || resp == Resp::R1b;
        let inhibit = if busy {
            PRES_CMD_INHIBIT | PRES_DATA_INHIBIT
        } else {
            PRES_CMD_INHIBIT
        };
        if !poll_until(Duration::from_millis(1000), || {
            self.regs.r32(PRESENT_STATE) & inhibit == 0
        }) {
            error!(
                "{}: controller inhibited before CMD{idx} (PRESENT {:#010x})",
                self.name,
                self.regs.r32(PRESENT_STATE)
            );
            self.reset_lines(RESET_CMD | RESET_DATA);
            return Err(CmdError::Hw("command inhibit timeout"));
        }
        self.regs.w32(INT_STATUS, 0xffff_ffff);

        let mut cmd = ((idx as u16 & 0x3f) << 8) | Self::resp_flags(resp);
        if let Some(d) = data {
            // SDMA buffer boundary 512 KiB (unused with ADMA2) | block size.
            self.regs.w16(BLOCK_SIZE_REG, (7 << 12) | d.blksz as u16);
            self.regs.w16(BLOCK_COUNT, d.blocks as u16);
            let mut mode = TRNS_BLK_CNT_EN;
            if !d.write {
                mode |= TRNS_READ;
            }
            if d.dma {
                mode |= TRNS_DMA;
            }
            if d.blocks > 1 {
                mode |= TRNS_MULTI | TRNS_AUTO_CMD12;
            }
            self.regs.w16(TRANSFER_MODE, mode);
            cmd |= CMD_DATA;
        } else {
            self.regs.w16(TRANSFER_MODE, 0);
        }
        self.regs.w32(ARGUMENT, arg);
        self.regs.w16(COMMAND, cmd);

        let mut st = 0;
        let ok = poll_until(Duration::from_millis(1000), || {
            st = self.regs.r32(INT_STATUS);
            st & (INT_CMD_COMPLETE | INT_ERROR) != 0
        });
        if st & INT_ERROR != 0 {
            return Err(self.fail(st, data.is_some()));
        }
        if !ok {
            self.fail(st, true);
            return Err(CmdError::Hw("command complete timeout"));
        }
        self.regs.w32(INT_STATUS, INT_CMD_COMPLETE);

        let mut r = [0u32; 4];
        match resp {
            Resp::None => {}
            Resp::R2 => {
                for (i, v) in r.iter_mut().enumerate() {
                    *v = self.regs.r32(RESPONSE + 4 * i);
                }
            }
            _ => r[0] = self.regs.r32(RESPONSE),
        }

        if resp == Resp::R1b && data.is_none() {
            let ok = poll_until(Duration::from_secs(3), || {
                st = self.regs.r32(INT_STATUS);
                st & (INT_XFER_COMPLETE | INT_ERROR) != 0
            });
            if st & INT_ERROR != 0 {
                return Err(self.fail(st, true));
            }
            if !ok {
                self.fail(st, true);
                return Err(CmdError::Hw("busy timeout"));
            }
            self.regs.w32(INT_STATUS, INT_XFER_COMPLETE);
        }
        Ok(r)
    }

    /// Read `blocks` blocks of `blksz` bytes with command `idx`.
    fn read_data(
        &self,
        idx: u32,
        arg: u32,
        blksz: usize,
        blocks: usize,
        buf: &mut [u8],
    ) -> CmdResult<u32> {
        assert!(buf.len() >= blksz * blocks && blksz.is_multiple_of(4));
        let setup = DataSetup {
            blksz,
            blocks,
            write: false,
            dma: false,
        };
        let r = self.send_cmd(idx, arg, Resp::R1, Some(setup))?;
        let words_per_block = blksz / 4;
        let deadline = Deadline::new(Duration::from_millis(
            2000 + 4 * ((blksz * blocks) / 1024) as u64,
        ));
        let mut word = 0;
        for _ in 0..blocks {
            loop {
                let st = self.regs.r32(INT_STATUS);
                if st & INT_ERROR != 0 {
                    return Err(self.fail(st, true));
                }
                if self.regs.r32(PRESENT_STATE) & PRES_BUF_RD_EN != 0 {
                    break;
                }
                if deadline.expired() {
                    self.fail(st, true);
                    return Err(CmdError::Hw("buffer read ready timeout"));
                }
                std::hint::spin_loop();
            }
            self.regs.w32(INT_STATUS, INT_BUF_RD_READY);
            for _ in 0..words_per_block {
                card::put_word(buf, word, self.regs.r32(BUFFER));
                word += 1;
            }
        }
        let mut st = 0;
        let ok = poll_until(Duration::from_millis(1000), || {
            st = self.regs.r32(INT_STATUS);
            st & (INT_XFER_COMPLETE | INT_ERROR) != 0
        });
        if st & INT_ERROR != 0 {
            return Err(self.fail(st, true));
        }
        if !ok {
            self.fail(st, true);
            return Err(CmdError::Hw("transfer complete timeout"));
        }
        self.regs.w32(INT_STATUS, 0xffff_ffff);
        Ok(r[0])
    }

    /// Waits for Transfer Complete (or an error) of a DMA data command,
    /// on the interrupt when there is one.
    fn wait_xfer(&mut self, timeout: Duration) -> CmdResult<()> {
        let deadline = Deadline::new(timeout);
        loop {
            let st = self.regs.r32(INT_STATUS);
            if st & INT_ERROR != 0 {
                if st & INT_ADMA_ERROR != 0 {
                    error!(
                        "{}: ADMA error, ADMA_ERROR {:#x} address {:#x}",
                        self.name,
                        self.regs.r32(ADMA_ERROR),
                        self.regs.r32(ADMA_ADDRESS)
                    );
                }
                return Err(self.fail(st, true));
            }
            if st & INT_XFER_COMPLETE != 0 {
                self.regs.w32(INT_STATUS, 0xffff_ffff);
                return Ok(());
            }
            if deadline.expired() {
                self.fail(st, true);
                return Err(CmdError::Hw("transfer complete timeout"));
            }
            // The interrupt is signalled only for completion and errors,
            // which the next status check sees; the caller unmasks the line
            // after the status is cleared.
            match self.irq.as_mut() {
                Some(irq) => {
                    irq.wait(Duration::from_millis(100));
                }
                None => std::thread::yield_now(),
            }
        }
    }

    /// A block read or write of `blocks` blocks through the ADMA2 bounce
    /// buffer (written data must already be there). Returns R1.
    fn data_dma(&mut self, idx: u32, arg: u32, blocks: usize, write: bool) -> CmdResult<u32> {
        let len = blocks * BLOCK_SIZE;
        let adma = self.adma.as_mut().expect("data_dma without ADMA2");
        adma.prepare(len);
        let desc = adma.desc.physical() as u32;
        self.regs.w32(ADMA_ADDRESS, desc);
        self.regs.w32(ADMA_ADDRESS_HI, 0);
        let signal = if self.irq.is_some() {
            INT_XFER_COMPLETE | INT_ERR_MASK
        } else {
            0
        };
        let setup = DataSetup {
            blksz: BLOCK_SIZE,
            blocks,
            write,
            dma: true,
        };
        let r = self.send_cmd(idx, arg, Resp::R1, Some(setup))?;
        self.regs.w32(SIGNAL_ENABLE, signal);
        // Writes include the device's programming time.
        let timeout = Duration::from_millis(if write { 5000 } else { 2000 } + 4 * (len / 1024) as u64);
        let result = self.wait_xfer(timeout);
        self.regs.w32(SIGNAL_ENABLE, 0);
        if let Some(irq) = self.irq.as_mut() {
            irq.ack();
        }
        result.map(|()| r[0])
    }

    /// Re-initialize the controller and the device when a system suspend
    /// (which powers the eMMC domain down) happened since the last request.
    pub fn set_resume_watch(&mut self, watch: common::resume::ResumeWatch) {
        self.resume = Some(watch);
    }

    fn check_resume(&mut self) -> Result<()> {
        if self.resume.as_mut().is_none_or(|w| w.resumed() == 0) {
            return Ok(());
        }
        warn!("{}: system resumed; re-initializing", self.name);
        let (opts, caps) = (self.opts, self.caps);
        let blocks = self.blocks;
        if let Some(phy) = self.phy.as_mut() {
            // The PHY lost power with the domain: force a full power-up.
            phy.is_on = false;
        }
        self.clock_hz = 0;
        let result = self.init_controller(caps).and_then(|()| self.init_card(&opts, caps));
        match result {
            Ok(()) if self.blocks == blocks => {
                info!("{}: re-initialized after resume, clock {} Hz", self.name, self.clock_hz);
                Ok(())
            }
            Ok(()) => {
                error!("{}: a different device after resume ({} blocks, was {blocks})", self.name, self.blocks);
                self.blocks = blocks;
                Err(Error::new(EIO))
            }
            Err(err) => {
                error!("{}: re-initialization after resume failed: {err}", self.name);
                Err(Error::new(EIO))
            }
        }
    }

    /// Use the controller interrupt for DMA completion.
    pub fn set_irq(&mut self, irq: IrqWaiter) {
        self.irq = Some(irq);
    }

    pub fn has_dma(&self) -> bool {
        self.adma.is_some()
    }

    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    fn recover(&self) {
        warn!("{}: recovering after error", self.name);
        self.regs.w32(INT_STATUS, 0xffff_ffff);
        self.reset_lines(RESET_CMD | RESET_DATA);
        // STOP_TRANSMISSION in case the device is still sending data.
        let _ = self.send_cmd(12, 0, Resp::R1b, None);
        match self.send_cmd(13, RCA << 16, Resp::R1, None) {
            Ok(r) => info!(
                "{}: device status after recovery {:#010x} ({})",
                self.name,
                r[0],
                card::state_name(card::r1_state(r[0]))
            ),
            Err(e) => error!("{}: CMD13 after recovery failed: {e:?}", self.name),
        }
        if self.hs200 {
            // Errors at HS200 usually mean the sampling point drifted.
            let ok = self.execute_tuning();
            info!("{}: re-tuning {}", self.name, if ok { "succeeded" } else { "FAILED" });
        }
    }

    /// SDHCI 3.0 hardware tuning (Execute Tuning plus CMD21 tuning blocks, like Linux
    /// sdhci_execute_tuning). Returns whether the controller selected a sampling clock.
    fn execute_tuning(&self) -> bool {
        let blksz: u16 = if self.bus_width == 8 { 128 } else { 64 };
        let ctrl2 = self.regs.r16(HOST_CONTROL2);
        self.regs
            .w16(HOST_CONTROL2, (ctrl2 | CTRL2_EXEC_TUNING) & !CTRL2_TUNED_CLK);
        let mut loops = 0;
        let (mut inhibited, mut errors, mut timeouts) = (0, 0, 0);
        let mut first_err = None;
        for _ in 0..MAX_TUNING_LOOP {
            loops += 1;
            if !poll_until(Duration::from_millis(10), || {
                self.regs.r32(PRESENT_STATE) & (PRES_CMD_INHIBIT | PRES_DATA_INHIBIT) == 0
            }) {
                inhibited += 1;
                if first_err.is_none() {
                    first_err = Some(("inhibit", self.regs.r32(PRESENT_STATE), self.regs.r16(HOST_CONTROL2) as u32));
                }
            }
            self.regs.w32(INT_STATUS, 0xffff_ffff);
            self.regs.w16(BLOCK_SIZE_REG, blksz);
            self.regs.w16(BLOCK_COUNT, 1);
            self.regs.w16(TRANSFER_MODE, TRNS_READ);
            self.regs.w32(ARGUMENT, 0);
            self.regs.w16(
                COMMAND,
                ((CMD_SEND_TUNING_BLOCK_HS200 as u16) << 8) | Self::resp_flags(Resp::R1) | CMD_DATA,
            );
            // The controller consumes the block itself and raises Buffer Read Ready.
            let mut st = 0;
            let done = poll_until(Duration::from_millis(50), || {
                st = self.regs.r32(INT_STATUS);
                st & (INT_BUF_RD_READY | INT_ERROR) != 0
            });
            self.regs.w32(INT_STATUS, 0xffff_ffff);
            if !done || st & INT_ERROR != 0 {
                if done { errors += 1 } else { timeouts += 1 }
                if first_err.is_none() {
                    first_err = Some(("status", st, self.regs.r32(PRESENT_STATE)));
                }
            }
            if self.regs.r16(HOST_CONTROL2) & CTRL2_EXEC_TUNING == 0 {
                break;
            }
        }
        let ctrl2 = self.regs.r16(HOST_CONTROL2);
        if ctrl2 & CTRL2_EXEC_TUNING != 0 {
            warn!(
                "{}: tuning did not finish after {loops} blocks ({errors} errors, {timeouts} timeouts, {inhibited} inhibit waits, first {first_err:x?}, CTRL2 {ctrl2:#06x})",
                self.name
            );
            self.regs
                .w16(HOST_CONTROL2, ctrl2 & !(CTRL2_EXEC_TUNING | CTRL2_TUNED_CLK));
            self.reset_lines(RESET_CMD | RESET_DATA);
            return false;
        }
        let tuned = ctrl2 & CTRL2_TUNED_CLK != 0;
        info!("{}: tuning {} after {loops} blocks", self.name, if tuned { "done" } else { "failed" });
        tuned
    }

    fn read_ext_csd(&self) -> CmdResult<[u8; 512]> {
        let mut ext = [0u8; 512];
        let r1 = self.read_data(8, 0, 512, 1, &mut ext)?;
        if r1 & card::R1_XFER_ERRORS != 0 {
            return Err(CmdError::Error(r1));
        }
        Ok(ext)
    }

    fn set_host_width(&self, width: u32) {
        let mut ctrl = self.regs.r8(HOST_CONTROL) & !(CTRL_4BITBUS | CTRL_8BITBUS);
        match width {
            8 => ctrl |= CTRL_8BITBUS,
            4 => ctrl |= CTRL_4BITBUS,
            _ => {}
        }
        self.regs.w8(HOST_CONTROL, ctrl);
    }

    fn switch_bus_width(&self, width: u32) -> bool {
        let value = match width {
            8 => 2,
            4 => 1,
            _ => 0,
        };
        let arg = (3 << 24) | (EXT_CSD_BUS_WIDTH << 16) | (value << 8);
        if let Err(e) = self.send_cmd(6, arg, Resp::R1b, None) {
            warn!("{}: CMD6 BUS_WIDTH={value} failed: {e:?}", self.name);
            return false;
        }
        match self.send_cmd(13, RCA << 16, Resp::R1, None) {
            Ok(r) if r[0] & card::R1_SWITCH_ERROR != 0 => {
                warn!("{}: SWITCH_ERROR after BUS_WIDTH={value}", self.name);
                return false;
            }
            Ok(_) => {}
            Err(e) => {
                warn!("{}: CMD13 after switch failed: {e:?}", self.name);
                return false;
            }
        }
        self.set_host_width(width);
        true
    }

    fn init_card(&mut self, opts: &Options, caps: u32) -> std::result::Result<(), String> {
        let name = self.name.clone();
        self.send_cmd(0, 0, Resp::None, None)
            .map_err(|e| format!("CMD0 failed: {e:?}"))?;
        sleep_ms(2);

        // CMD1 SEND_OP_COND: sector mode, 2.7-3.6 V and 1.70-1.95 V.
        let deadline = Deadline::new(Duration::from_millis(2000));
        let ocr = loop {
            let r = self
                .send_cmd(1, 0x40ff_8080, Resp::R3, None)
                .map_err(|e| format!("CMD1 failed: {e:?}"))?;
            if r[0] & (1 << 31) != 0 {
                break r[0];
            }
            if deadline.expired() {
                return Err(format!("device stayed busy in CMD1 (OCR {:#x})", r[0]));
            }
            sleep_ms(5);
        };
        self.sector_mode = (ocr >> 29) & 3 == 2;
        info!(
            "{name}: OCR {ocr:#010x} ({} addressing)",
            if self.sector_mode { "sector" } else { "byte" }
        );

        let cid = Reg128::from_sdhci(
            self.send_cmd(2, 0, Resp::R2, None)
                .map_err(|e| format!("CMD2 failed: {e:?}"))?,
        );
        info!("{name}: CID {}", card::mmc_cid_string(&cid));

        self.send_cmd(3, RCA << 16, Resp::R1, None)
            .map_err(|e| format!("CMD3 failed: {e:?}"))?;

        let csd = Reg128::from_sdhci(
            self.send_cmd(9, RCA << 16, Resp::R2, None)
                .map_err(|e| format!("CMD9 failed: {e:?}"))?,
        );
        let spec_vers = csd.bits(125, 122);
        let csd_bytes = card::csd_v1_bytes(&csd);
        info!(
            "{name}: CSD {:08x}{:08x}{:08x}{:08x}: SPEC_VERS {spec_vers}, C_SIZE {:#x}, CSD capacity {} bytes",
            csd.raw[3],
            csd.raw[2],
            csd.raw[1],
            csd.raw[0],
            csd.bits(73, 62),
            csd_bytes
        );

        self.send_cmd(7, RCA << 16, Resp::R1b, None)
            .map_err(|e| format!("CMD7 failed: {e:?}"))?;

        let mut target = LEGACY_CLOCK_HZ;
        if let Some(max) = opts.max_hz {
            target = target.min(max);
        }
        self.set_clock(target);
        if self.clock_hz == 0 {
            return Err("failed to set transfer clock".to_string());
        }

        let mut ext = None;
        if spec_vers >= 4 {
            match self.read_ext_csd() {
                Ok(e) => ext = Some(e),
                Err(e) => {
                    self.recover();
                    return Err(format!("reading EXT_CSD failed: {e:?}"));
                }
            }
        }

        if let Some(ext) = &ext {
            let sec_count = u32::from_le_bytes([
                ext[EXT_CSD_SEC_COUNT],
                ext[EXT_CSD_SEC_COUNT + 1],
                ext[EXT_CSD_SEC_COUNT + 2],
                ext[EXT_CSD_SEC_COUNT + 3],
            ]);
            info!(
                "{name}: EXT_CSD rev {}, card type {:#04x}, SEC_COUNT {sec_count}, PARTITION_CONFIG {:#04x}, BUS_WIDTH {}, HS_TIMING {}",
                ext[EXT_CSD_REV],
                ext[EXT_CSD_CARD_TYPE],
                ext[EXT_CSD_PARTITION_CONFIG],
                ext[EXT_CSD_BUS_WIDTH as usize],
                ext[185]
            );
            if ext[EXT_CSD_PARTITION_CONFIG] & 7 != 0 {
                // We would have to switch partitions with CMD6, which
                // writes a register that also holds non-volatile boot
                // configuration. Refuse instead.
                return Err(format!(
                    "device is not accessing the user area (PARTITION_CONFIG {:#x}); refusing",
                    ext[EXT_CSD_PARTITION_CONFIG]
                ));
            }
            self.blocks = if self.sector_mode && sec_count != 0 {
                u64::from(sec_count)
            } else {
                csd_bytes / BLOCK_SIZE as u64
            };
        } else {
            self.blocks = csd_bytes / BLOCK_SIZE as u64;
        }

        if !self.sector_mode {
            self.send_cmd(16, BLOCK_SIZE as u32, Resp::R1, None)
                .map_err(|e| format!("CMD16 failed: {e:?}"))?;
        }

        // Bus width, verified by re-reading EXT_CSD at the new width.
        let mut width = 1;
        for &w in [8u32, 4].iter() {
            if w > opts.bus_width {
                continue;
            }
            if w == 8 && caps & (1 << 18) == 0 {
                warn!(
                    "{name}: CAPS does not advertise 8-bit support, trying anyway (verified below)"
                );
            }
            let Some(reference) = ext.as_ref() else {
                break;
            };
            if !self.switch_bus_width(w) {
                continue;
            }
            match self.read_ext_csd() {
                Ok(e) if ext_csd_matches(&e, reference) => {
                    width = w;
                    break;
                }
                Ok(_) => warn!("{name}: EXT_CSD mismatch at {w}-bit width"),
                Err(e) => {
                    warn!("{name}: EXT_CSD read at {w}-bit width failed: {e:?}");
                    self.recover();
                }
            }
            // Fall back to 1 bit before trying the next width.
            if !self.switch_bus_width(1) {
                self.set_host_width(1);
            }
        }
        info!("{name}: bus width {width} bit");
        self.bus_width = width;

        // HS200 when the device, the bus width and --max-khz allow it.
        let mut timing = "legacy";
        let hs200_ok = ext
            .as_ref()
            .is_some_and(|e| e[EXT_CSD_CARD_TYPE] & CARD_TYPE_HS200_18V != 0)
            && width >= 4
            && self.spec_v3
            && self.phy.is_some()
            && opts.max_hz.is_some_and(|max| max >= HS200_CLOCK_HZ);
        if hs200_ok {
            let reference = *ext.as_ref().unwrap();
            if self.switch_hs200(&reference) {
                timing = "HS200";
            } else {
                warn!("{name}: HS200 failed, trying high speed");
            }
        }

        // High Speed (52 MHz SDR) when the device supports it.
        let hs_ok = timing == "legacy"
            && ext.as_ref().is_some_and(|e| e[EXT_CSD_CARD_TYPE] & 0x02 != 0)
            && opts.max_hz.is_none_or(|max| max >= HS_CLOCK_HZ);
        if hs_ok {
            if self.switch_hs_timing() {
                timing = "high speed";
            } else {
                warn!("{name}: staying at legacy timing");
            }
        }

        info!(
            "{name}: {} blocks ({}), {timing} timing {} Hz, {width}-bit, {}, {}",
            self.blocks,
            card::size_string(self.blocks),
            self.clock_hz,
            if self.adma.is_some() { "ADMA2" } else { "PIO" },
            if self.writable {
                "read/write (boot loader area protected)"
            } else {
                "READ-ONLY"
            }
        );

        let mut blk = [0u8; BLOCK_SIZE];
        self.read_blocks(0, &mut blk)
            .map_err(|e| format!("test read of block 0 failed: {e:?}"))?;
        info!(
            "{name}: block 0 read OK (signature {:02x}{:02x})",
            blk[510], blk[511]
        );
        Ok(())
    }

    /// HS200: CMD6 HS_TIMING = 2, then the host side (high speed, UHS mode
    /// SDR104, 1.8 V signalling, the undivided base clock with the PHY DLL)
    /// and tuning. Verified with CMD13 and an EXT_CSD read. On failure the
    /// device is put back to legacy timing at 26 MHz.
    fn switch_hs200(&mut self, reference: &[u8; 512]) -> bool {
        let arg = (3 << 24) | (EXT_CSD_HS_TIMING << 16) | (2 << 8);
        if let Err(e) = self.send_cmd(6, arg, Resp::R1b, None) {
            warn!("{}: CMD6 HS_TIMING=2 failed: {e:?}", self.name);
            return false;
        }
        let ctrl = self.regs.r8(HOST_CONTROL);
        self.regs.w8(HOST_CONTROL, ctrl | CTRL_HISPD);
        let ctrl2 = self.regs.r16(HOST_CONTROL2);
        self.regs.w16(
            HOST_CONTROL2,
            (ctrl2 & !(CTRL2_UHS_MASK | CTRL2_EXEC_TUNING | CTRL2_TUNED_CLK))
                | CTRL2_UHS_SDR104
                | CTRL2_VDD_180,
        );
        self.set_clock(HS200_CLOCK_HZ);
        self.hs200 = true;
        let ok = self.clock_hz > HS_CLOCK_HZ
            && self.execute_tuning()
            && match self.send_cmd(13, RCA << 16, Resp::R1, None) {
                Ok(r) if r[0] & card::R1_SWITCH_ERROR != 0 => false,
                Ok(_) => self.read_ext_csd().is_ok_and(|e| {
                    e[EXT_CSD_HS_TIMING as usize] & 0xf == 2 && ext_csd_matches(&e, reference)
                }),
                Err(_) => false,
            };
        if !ok {
            warn!("{}: HS200 verification failed", self.name);
            self.hs200 = false;
            self.regs.w16(
                HOST_CONTROL2,
                self.regs.r16(HOST_CONTROL2)
                    & !(CTRL2_UHS_MASK | CTRL2_EXEC_TUNING | CTRL2_TUNED_CLK),
            );
            self.regs.w8(HOST_CONTROL, ctrl & !CTRL_HISPD);
            self.set_clock(LEGACY_CLOCK_HZ);
            self.recover();
            let arg = (3 << 24) | (EXT_CSD_HS_TIMING << 16);
            let _ = self.send_cmd(6, arg, Resp::R1b, None);
        }
        ok
    }

    /// CMD6 HS_TIMING = 1, then the host side: high-speed enable and the
    /// 52 MHz clock. Verified with CMD13 and an EXT_CSD read.
    fn switch_hs_timing(&mut self) -> bool {
        let arg = (3 << 24) | (EXT_CSD_HS_TIMING << 16) | (1 << 8);
        if let Err(e) = self.send_cmd(6, arg, Resp::R1b, None) {
            warn!("{}: CMD6 HS_TIMING=1 failed: {e:?}", self.name);
            return false;
        }
        let ctrl = self.regs.r8(HOST_CONTROL);
        self.regs.w8(HOST_CONTROL, ctrl | CTRL_HISPD);
        self.set_clock(HS_CLOCK_HZ);
        let ok = match self.send_cmd(13, RCA << 16, Resp::R1, None) {
            Ok(r) if r[0] & card::R1_SWITCH_ERROR != 0 => false,
            Ok(_) => self.read_ext_csd().is_ok_and(|e| e[EXT_CSD_HS_TIMING as usize] == 1),
            Err(_) => false,
        };
        if !ok {
            warn!("{}: high speed verification failed", self.name);
            self.recover();
            let arg = (3 << 24) | (EXT_CSD_HS_TIMING << 16);
            let _ = self.send_cmd(6, arg, Resp::R1b, None);
            self.regs.w8(HOST_CONTROL, ctrl & !CTRL_HISPD);
            self.set_clock(LEGACY_CLOCK_HZ);
        }
        ok
    }

    fn block_arg(&self, block: u64) -> u32 {
        if self.sector_mode {
            block as u32
        } else {
            (block * BLOCK_SIZE as u64) as u32
        }
    }

    fn write_blocks(&mut self, block: u64, buf: &[u8]) -> CmdResult<()> {
        let count = buf.len() / BLOCK_SIZE;
        assert!(self.writable && count <= MAX_BLOCKS_PER_CMD);
        assert!(
            block + count as u64 <= PROTECTED_BLOCKS.start || block >= PROTECTED_BLOCKS.end,
            "emmc: write into the protected boot loader area"
        );
        let arg = self.block_arg(block);
        let idx = if count == 1 { 24 } else { 25 };
        self.adma.as_mut().expect("writes need ADMA2").buf[..buf.len()].copy_from_slice(buf);
        match self.data_dma(idx, arg, count, true) {
            Ok(r1) if r1 & card::R1_XFER_ERRORS != 0 => {
                error!("{}: write status error {r1:#010x}", self.name);
                self.recover();
                Err(CmdError::Error(r1))
            }
            Ok(_) => Ok(()),
            Err(e) => {
                error!("{}: write of {count} blocks at {block} failed: {e:?}", self.name);
                self.recover();
                Err(e)
            }
        }
    }

    fn read_blocks(&mut self, block: u64, buf: &mut [u8]) -> CmdResult<()> {
        let count = buf.len() / BLOCK_SIZE;
        let arg = self.block_arg(block);
        let idx = if count == 1 { 17 } else { 18 };
        let result = if self.adma.is_some() {
            self.data_dma(idx, arg, count, false).inspect(|_| {
                let adma = self.adma.as_ref().unwrap();
                buf.copy_from_slice(&adma.buf[..buf.len()]);
            })
        } else {
            self.read_data(idx, arg, BLOCK_SIZE, count, buf)
        };
        match result {
            Ok(r1) if r1 & card::R1_XFER_ERRORS != 0 => {
                error!("{}: read status error {r1:#010x}", self.name);
                self.recover();
                Err(CmdError::Error(r1))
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
}

/// Compare the static EXT_CSD fields that Linux mmc_compare_ext_csds()
/// uses to validate a bus width switch.
fn ext_csd_matches(a: &[u8; 512], b: &[u8; 512]) -> bool {
    const FIELDS: &[usize] = &[
        160, // PARTITION_SUPPORT
        181, // ERASED_MEM_CONT
        192, // EXT_CSD_REV
        194, // CSD_STRUCTURE
        196, // CARD_TYPE
        212, 213, 214, 215, // SEC_COUNT
        217, // S_A_TIMEOUT
        221, // HC_WP_GRP_SIZE
        223, // ERASE_TIMEOUT_MULT
        224, // HC_ERASE_GRP_SIZE
        229, // SEC_TRIM_MULT
        230, // SEC_ERASE_MULT
        231, // SEC_FEATURE_SUPPORT
        232, // TRIM_MULT
    ];
    FIELDS.iter().all(|&i| a[i] == b[i])
}

impl Disk for Sdhci {
    fn block_size(&self) -> u32 {
        BLOCK_SIZE as u32
    }

    fn size(&self) -> u64 {
        self.blocks * BLOCK_SIZE as u64
    }

    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize> {
        self.check_resume()?;
        if !buffer.len().is_multiple_of(BLOCK_SIZE) {
            return Err(Error::new(EINVAL));
        }
        if block >= self.blocks {
            return if buffer.is_empty() {
                Ok(0)
            } else {
                Err(Error::new(EOVERFLOW))
            };
        }
        let avail = ((self.blocks - block) as usize).saturating_mul(BLOCK_SIZE);
        let len = buffer.len().min(avail);
        let mut done = 0;
        while done < len {
            let chunk = (len - done).min(MAX_BLOCKS_PER_CMD * BLOCK_SIZE);
            let lba = block + (done / BLOCK_SIZE) as u64;
            if self
                .read_blocks(lba, &mut buffer[done..done + chunk])
                .is_err()
            {
                self.read_blocks(lba, &mut buffer[done..done + chunk])
                    .map_err(|_| Error::new(EIO))?;
            }
            done += chunk;
        }
        Ok(done)
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> Result<usize> {
        if !self.writable || self.adma.is_none() {
            return Err(Error::new(EROFS));
        }
        self.check_resume()?;
        if !buffer.len().is_multiple_of(BLOCK_SIZE) {
            return Err(Error::new(EINVAL));
        }
        let count = (buffer.len() / BLOCK_SIZE) as u64;
        if block >= self.blocks || count > self.blocks - block {
            return Err(Error::new(EOVERFLOW));
        }
        if block < PROTECTED_BLOCKS.end && block + count > PROTECTED_BLOCKS.start {
            error!(
                "{}: refusing write of {count} blocks at {block}: blocks {}..{} hold the boot loader",
                self.name, PROTECTED_BLOCKS.start, PROTECTED_BLOCKS.end
            );
            return Err(Error::new(EACCES));
        }
        let mut done = 0;
        while done < buffer.len() {
            let chunk = (buffer.len() - done).min(MAX_BLOCKS_PER_CMD * BLOCK_SIZE);
            let lba = block + (done / BLOCK_SIZE) as u64;
            if self.write_blocks(lba, &buffer[done..done + chunk]).is_err() {
                self.write_blocks(lba, &buffer[done..done + chunk])
                    .map_err(|_| Error::new(EIO))?;
            }
            done += chunk;
        }
        Ok(done)
    }
}
