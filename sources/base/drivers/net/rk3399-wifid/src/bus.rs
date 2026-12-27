//! SDPCM bus to the running firmware: clocks and F2 bring-up after the
//! download, interrupt status polling, frame RX/TX on function 2 with flow
//! control credits, and the BCDC control (ioctl/iovar) protocol.
//!
//! References: Linux brcmfmac sdio.c (brcmf_sdio_firmware_callback,
//! brcmf_sdio_dpc, brcmf_sdio_hostmail, brcmf_sdio_readframes,
//! brcmf_sdio_hdparse, brcmf_sdio_tx_ctrlframe, brcmf_sdio_txfail/rxfail,
//! brcmf_sdio_sr_init), bcdc.c and fwil.c.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use log::{debug, info, warn};

use crate::backplane::{Backplane, FUNC1, FUNC2, SBSDIO_FUNC1_CHIPCLKCSR};
use crate::chip::{self, Chip};
use crate::hw::{poll_until, sleep_ms};
use crate::sdio::{self, SdioError};

// SDIO device core registers
pub const SD_INTSTATUS: u32 = 0x20;
const SD_HOSTINTMASK: u32 = 0x24;
const SD_TOSBMAILBOX: u32 = 0x40;
const SD_TOSBMAILBOXDATA: u32 = 0x48;
const SD_TOHOSTMAILBOXDATA: u32 = 0x4c;

const I_HMB_FC_STATE: u32 = 1 << 4;
const I_HMB_FC_CHANGE: u32 = 1 << 5;
const I_HMB_FRAME_IND: u32 = 1 << 6;
const I_HMB_HOST_INT: u32 = 1 << 7;
const I_CHIPACTIVE: u32 = 1 << 29;
const HOSTINTMASK: u32 = 0xf0 | I_CHIPACTIVE;

const SMB_NAK: u32 = 1 << 0;
const SMB_INT_ACK: u32 = 1 << 1;
const HMB_DATA_NAKHANDLED: u32 = 0x01;
const HMB_DATA_DEVREADY: u32 = 0x02;
const HMB_DATA_FC: u32 = 0x04;
const HMB_DATA_FWREADY: u32 = 0x08;
const HMB_DATA_FWHALT: u32 = 0x10;
const SDPCM_PROT_VERSION: u32 = 4;

// Function 1 registers
const SBSDIO_WATERMARK: u32 = 0x10008;
const SBSDIO_DEVICE_CTL: u32 = 0x10009;
const SBSDIO_FUNC1_FRAMECTRL: u32 = 0x1000d;
const SBSDIO_FUNC1_SDIOPULLUP: u32 = 0x1000f;
const SBSDIO_FUNC1_RFRAMEBCLO: u32 = 0x1001b;
const SBSDIO_FUNC1_RFRAMEBCHI: u32 = 0x1001c;
const SBSDIO_FUNC1_MESBUSYCTRL: u32 = 0x1001d;
const SBSDIO_FUNC1_WAKEUPCTRL: u32 = 0x1001e;
const SBSDIO_FUNC1_SLEEPCSR: u32 = 0x1001f;
const SBSDIO_DEVCTL_F2WM_ENAB: u8 = 0x10;
const SFC_RF_TERM: u8 = 0x1;
const SFC_WF_TERM: u8 = 0x2;
const SBSDIO_FUNC1_SLEEPCSR_KSO: u8 = 0x01;

// CHIPCLKCSR
const FORCE_ALP: u8 = 0x01;
const FORCE_HT: u8 = 0x02;
const ALP_AVAIL_REQ: u8 = 0x08;
const HT_AVAIL_REQ: u8 = 0x10;
const FORCE_HW_CLKREQ_OFF: u8 = 0x20;
const ALP_AVAIL: u8 = 0x40;
const HT_AVAIL: u8 = 0x80;

// F0 vendor registers
const SDIO_CCCR_BRCM_CARDCAP: u32 = 0xf0;
const SDIO_CCCR_BRCM_CARDCTRL: u32 = 0xf1;
const CARDCAP_CMD14_SUPPORT: u8 = 0x02;
const CARDCAP_CMD14_EXT: u8 = 0x04;
const CARDCTRL_WLANRESET: u8 = 0x02;

const PMU_CTL_RES_RELOAD: u32 = 2 << 13;

const F2_BLOCK_SIZE: usize = 512;
/// F2 frames are read and written at this F1-window address.
const F2_ADDR: u32 = 0x8000;
const FIRST_READ: usize = 64;
const SDPCM_HDRLEN: usize = 12;
const MAX_RX_DATASZ: usize = 2048;
const MAX_CTL_FRAME: usize = 8192 + 16 + 2048 + 512;

pub const CHAN_CONTROL: u8 = 0;
pub const CHAN_EVENT: u8 = 1;
pub const CHAN_DATA: u8 = 2;
const CHAN_GLOM: u8 = 3;

// BCDC
const BCDC_HDRLEN: usize = 16;
const BCDC_FLAG_ERROR: u32 = 0x01;
const BCDC_FLAG_SET: u32 = 0x02;
const BCDC_TX_MAX: usize = 1518;
pub const BDC_HDRLEN: usize = 4;
const BDC_PROTO_VER: u8 = 2;
const DCMD_TIMEOUT: Duration = Duration::from_millis(2500);

pub const C_GET_VAR: u32 = 262;
pub const C_SET_VAR: u32 = 263;

#[derive(Debug)]
#[allow(dead_code, reason = "payloads are reported through Debug")]
pub enum BusError {
    Sdio(SdioError),
    /// Firmware returned an error status (negative BCME code).
    Firmware(i32),
    Timeout,
    NoCredit,
    Protocol(String),
}

impl From<SdioError> for BusError {
    fn from(e: SdioError) -> Self {
        BusError::Sdio(e)
    }
}

pub type BusResult<T> = Result<T, BusError>;

pub struct Bus {
    pub bp: Backplane,
    pub chip: Chip,
    sdio_base: u32,
    tx_seq: u8,
    tx_max: u8,
    rx_seq: u8,
    fc_state: bool,
    rx_skip: bool,
    /// The last poll stopped at its frame limit with frames possibly left:
    /// the device will not interrupt again for those.
    pub rx_more: bool,
    reqid: u16,
    ctl: VecDeque<Vec<u8>>,
    /// Ethernet frames carried on the event channel or with the BRCM
    /// event ethertype (BDC header stripped).
    pub events: VecDeque<Vec<u8>>,
    /// Received Ethernet frames (BDC header stripped).
    pub rx: VecDeque<Vec<u8>>,
    pub dead: bool,
    pub stats: Stats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub tx_data: u64,
    pub rx_data: u64,
    pub rx_event: u64,
    pub rx_ctl: u64,
    pub rx_other: u64,
    pub rx_errors: u64,
    /// Card interrupts serviced.
    pub irqs: u64,
    /// Timer ticks that found frames the interrupt had not delivered.
    pub missed: u64,
    /// Microseconds spent servicing the device (receive path).
    pub rx_us: u64,
    /// Microseconds spent in transmit (including credit waits).
    pub tx_us: u64,
}

/// `map_err` helper: prefix an error with what was being done.
pub fn ctx<E: std::fmt::Debug>(what: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e:?}")
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl Bus {
    fn csr_write(&mut self, v: u8) -> BusResult<()> {
        Ok(self.bp.sdio.write8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR, v)?)
    }

    fn csr_read(&mut self) -> BusResult<u8> {
        Ok(self.bp.sdio.read8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR)?)
    }

    fn wait_clock(&mut self, mask: u8, what: &str) -> BusResult<u8> {
        let mut v = 0;
        let ok = poll_until(Duration::from_secs(1), || {
            v = self
                .bp
                .sdio
                .read8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR)
                .unwrap_or(0);
            v & mask == mask
        });
        if !ok {
            return Err(BusError::Protocol(format!(
                "{what} clock not available (CHIPCLKCSR {v:#04x})"
            )));
        }
        Ok(v)
    }

    /// Attach to the chip (F1 enabled, block size set) and run everything
    /// Linux does between probe and "bus up": chip attach, firmware
    /// download, HT clock, F2, interrupt mask, watermarks and save/restore.
    pub fn start(
        mut bp: Backplane,
        device_id: u16,
        image: &[u8],
        nvram: &[u8],
    ) -> Result<Self, String> {
        // buscoreprep: ALP with hardware clock requests off.
        bp.sdio
            .write8(
                FUNC1,
                SBSDIO_FUNC1_CHIPCLKCSR,
                FORCE_HW_CLKREQ_OFF | ALP_AVAIL_REQ,
            )
            .map_err(ctx("CHIPCLKCSR"))?;
        if !poll_until(Duration::from_secs(1), || {
            bp.sdio
                .read8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR)
                .is_ok_and(|v| v & ALP_AVAIL != 0)
        }) {
            return Err("ALP clock not available".into());
        }
        bp.sdio
            .write8(
                FUNC1,
                SBSDIO_FUNC1_CHIPCLKCSR,
                FORCE_HW_CLKREQ_OFF | FORCE_ALP,
            )
            .map_err(ctx("CHIPCLKCSR"))?;
        bp.sdio
            .write8(FUNC1, SBSDIO_FUNC1_SDIOPULLUP, 0)
            .map_err(ctx("SDIOPULLUP"))?;

        let chip = chip::attach(&mut bp, 0x19_8000)?;
        let sdio_core = chip.sdio_core();
        let mut bus = Bus {
            bp,
            chip,
            sdio_base: sdio_core.base,
            tx_seq: 255,
            tx_max: 0,
            rx_seq: 0,
            fc_state: false,
            rx_skip: false,
            rx_more: false,
            reqid: 0,
            ctl: VecDeque::new(),
            events: VecDeque::new(),
            rx: VecDeque::new(),
            dead: false,
            stats: Stats::default(),
        };
        let bp = &mut bus.bp;

        // kso_init
        if sdio_core.rev >= 12 {
            let v = bp
                .sdio
                .read8(FUNC1, SBSDIO_FUNC1_SLEEPCSR)
                .map_err(ctx("SLEEPCSR"))?;
            if v & SBSDIO_FUNC1_SLEEPCSR_KSO == 0 {
                bp.sdio
                    .write8(FUNC1, SBSDIO_FUNC1_SLEEPCSR, v | SBSDIO_FUNC1_SLEEPCSR_KSO)
                    .map_err(ctx("SLEEPCSR"))?;
            }
        }
        let v = bp
            .sdio
            .read8(0, SDIO_CCCR_BRCM_CARDCTRL)
            .map_err(ctx("CARDCTRL"))?;
        bp.sdio
            .write8(0, SDIO_CCCR_BRCM_CARDCTRL, v | CARDCTRL_WLANRESET)
            .map_err(ctx("CARDCTRL"))?;
        let pmu = bus.chip.pmu_base + chip::PMU_CONTROL;
        let v = bp.read32(pmu).map_err(ctx("pmucontrol"))?;
        bp.write32(pmu, v | PMU_CTL_RES_RELOAD)
            .map_err(ctx("pmucontrol"))?;

        bp.sdio
            .set_block_size(FUNC2, F2_BLOCK_SIZE)
            .map_err(ctx("F2 block size"))?;
        let ioe = bp.sdio.read8(0, sdio::CCCR_IOEX).map_err(ctx("IOEx"))?;
        bp.sdio
            .write8(0, sdio::CCCR_IOEX, ioe & !(1 << FUNC2))
            .map_err(ctx("IOEx"))?;
        bus.csr_write(0).map_err(ctx("CHIPCLKCSR"))?;

        // Download with the ALP clock.
        bus.csr_write(ALP_AVAIL_REQ).map_err(ctx("CHIPCLKCSR"))?;
        bus.wait_clock(ALP_AVAIL, "ALP")
            .map_err(ctx("download clock"))?;
        crate::fw::download(&mut bus.bp, &bus.chip, image, nvram)?;
        bus.csr_write(0).map_err(ctx("CHIPCLKCSR"))?;

        // HT clock, then force it on.
        bus.csr_write(HT_AVAIL_REQ).map_err(ctx("CHIPCLKCSR"))?;
        bus.wait_clock(ALP_AVAIL | HT_AVAIL, "HT")
            .map_err(ctx("after firmware start"))?;
        let saveclk = bus.csr_read().map_err(ctx("CHIPCLKCSR"))?;
        bus.csr_write(saveclk | FORCE_HT)
            .map_err(ctx("CHIPCLKCSR"))?;

        let base = bus.sdio_base;
        bus.bp
            .write32(base + SD_TOSBMAILBOXDATA, SDPCM_PROT_VERSION << 16)
            .map_err(ctx("mailbox"))?;

        // Enable F2: this waits for the firmware to boot.
        let start = Instant::now();
        bus.bp
            .sdio
            .write8(0, sdio::CCCR_IOEX, (1 << FUNC1) | (1 << FUNC2))
            .map_err(ctx("IOEx"))?;
        let mut ready = 0;
        if !poll_until(Duration::from_secs(3), || {
            ready = bus.bp.sdio.read8(0, sdio::CCCR_IORX).unwrap_or(0);
            ready & (1 << FUNC2) != 0
        }) {
            return Err(format!(
                "F2 never became ready (IORx {ready:#x}): firmware did not boot"
            ));
        }
        info!("firmware up: F2 ready after {:?}", start.elapsed());

        bus.bp
            .write32(base + SD_HOSTINTMASK, HOSTINTMASK)
            .map_err(ctx("hostintmask"))?;
        let sdio = &bus.bp.sdio;
        if device_id == 0xa9bf {
            sdio.write8(FUNC1, SBSDIO_WATERMARK, 0x60)
                .map_err(ctx("watermark"))?;
            let v = sdio
                .read8(FUNC1, SBSDIO_DEVICE_CTL)
                .map_err(ctx("DEVICE_CTL"))?;
            sdio.write8(FUNC1, SBSDIO_DEVICE_CTL, v | SBSDIO_DEVCTL_F2WM_ENAB)
                .map_err(ctx("DEVICE_CTL"))?;
            sdio.write8(FUNC1, SBSDIO_FUNC1_MESBUSYCTRL, 0x50 | 0x80)
                .map_err(ctx("MESBUSYCTRL"))?;
        } else {
            sdio.write8(FUNC1, SBSDIO_WATERMARK, 0x08)
                .map_err(ctx("watermark"))?;
        }

        if chip::sr_capable(&mut bus.bp, &bus.chip).map_err(ctx("SR check"))? {
            let sdio = &bus.bp.sdio;
            let v = sdio
                .read8(FUNC1, SBSDIO_FUNC1_WAKEUPCTRL)
                .map_err(ctx("WAKEUPCTRL"))?;
            sdio.write8(FUNC1, SBSDIO_FUNC1_WAKEUPCTRL, v | 0x02)
                .map_err(ctx("WAKEUPCTRL"))?;
            sdio.write8(
                0,
                SDIO_CCCR_BRCM_CARDCAP,
                CARDCAP_CMD14_SUPPORT | CARDCAP_CMD14_EXT,
            )
            .map_err(ctx("CARDCAP"))?;
            bus.csr_write(FORCE_HT).map_err(ctx("CHIPCLKCSR"))?;
            info!("save/restore enabled; keeping KSO set");
        } else {
            bus.csr_write(saveclk).map_err(ctx("CHIPCLKCSR"))?;
        }
        Ok(bus)
    }

    /// Service pending device interrupts: mailbox, flow control and frames.
    /// Returns true if anything was received.
    /// Frames read per poll before giving the caller a turn (to deliver
    /// them and send pending frames).
    pub const RX_BURST: usize = 64;

    pub fn poll(&mut self) -> BusResult<bool> {
        let base = self.sdio_base;
        let status = self.bp.read32(base + SD_INTSTATUS)? & HOSTINTMASK;
        if status != 0 {
            self.bp.write32(base + SD_INTSTATUS, status)?;
        }
        let mut frames = status & I_HMB_FRAME_IND != 0 || self.rx_more;
        if status & I_HMB_FC_CHANGE != 0 {
            self.bp.write32(base + SD_INTSTATUS, I_HMB_FC_CHANGE)?;
            let now = self.bp.read32(base + SD_INTSTATUS)?;
            self.fc_state = now & (I_HMB_FC_STATE | I_HMB_FC_CHANGE) != 0;
            debug!("flow control {}", if self.fc_state { "on" } else { "off" });
        }
        if status & I_HMB_HOST_INT != 0 {
            let data = self.bp.read32(base + SD_TOHOSTMAILBOXDATA)?;
            self.bp.write32(base + SD_TOSBMAILBOX, SMB_INT_ACK)?;
            if data & HMB_DATA_NAKHANDLED != 0 {
                self.rx_skip = false;
                frames = true;
            }
            if data & (HMB_DATA_DEVREADY | HMB_DATA_FWREADY) != 0 {
                let ver = (data >> 16) & 0xff;
                info!("firmware ready (mailbox {data:#010x}, protocol {ver})");
                if ver != SDPCM_PROT_VERSION {
                    warn!("unexpected SDPCM protocol version {ver}");
                }
            }
            if data & HMB_DATA_FC != 0 {
                debug!("flow control mask {:#x}", data >> 24);
            }
            if data & HMB_DATA_FWHALT != 0 {
                self.dead = true;
                return Err(BusError::Protocol("firmware halted".into()));
            }
        }
        let mut got = false;
        self.rx_more = false;
        if frames && !self.rx_skip {
            let mut n = 0;
            while self.read_frame()? {
                got = true;
                n += 1;
                if n == Self::RX_BURST {
                    self.rx_more = true;
                    break;
                }
            }
        }
        Ok(got)
    }

    fn rx_fail(&mut self, abort: bool, rtx: bool) -> BusResult<()> {
        self.stats.rx_errors += 1;
        warn!("rx error: terminating frame (abort {abort}, nak {rtx})");
        if abort {
            let _ = self.bp.sdio.write8(0, sdio::CCCR_ABORT, FUNC2 as u8);
        }
        self.bp
            .sdio
            .write8(FUNC1, SBSDIO_FUNC1_FRAMECTRL, SFC_RF_TERM)?;
        for _ in 0..0xffff {
            let hi = self.bp.sdio.read8(FUNC1, SBSDIO_FUNC1_RFRAMEBCHI)?;
            let lo = self.bp.sdio.read8(FUNC1, SBSDIO_FUNC1_RFRAMEBCLO)?;
            if hi == 0 && lo == 0 {
                break;
            }
        }
        if rtx {
            let base = self.sdio_base;
            self.bp.write32(base + SD_TOSBMAILBOX, SMB_NAK)?;
            self.rx_skip = true;
        }
        Ok(())
    }

    fn f2_read(&mut self, buf: &mut [u8]) -> BusResult<()> {
        self.bp.set_window_for_f2()?;
        Ok(self.bp.sdio.read_ext(FUNC2, F2_ADDR, false, buf)?)
    }

    fn f2_write(&mut self, buf: &[u8]) -> BusResult<()> {
        self.bp.set_window_for_f2()?;
        Ok(self.bp.sdio.write_ext(FUNC2, F2_ADDR, true, buf)?)
    }

    /// Read one frame. Returns false when the firmware has nothing queued.
    fn read_frame(&mut self) -> BusResult<bool> {
        let mut first = [0u8; FIRST_READ];
        self.f2_read(&mut first)?;
        let len = le16(&first[0..]) as usize;
        let chk = le16(&first[2..]) as usize;
        if len == 0 && chk == 0 {
            return Ok(false);
        }
        if (len ^ chk) != 0xffff {
            warn!("rx: bad frame tag {len:#06x}/{chk:#06x}");
            self.rx_fail(false, false)?;
            return Ok(false);
        }
        let sw0 = le32(&first[4..]);
        let seq = sw0 as u8;
        let chan = ((sw0 >> 8) & 0xf) as u8;
        let doff = (sw0 >> 24) as usize;
        let window = first[9];
        if len < SDPCM_HDRLEN || doff < SDPCM_HDRLEN || doff > len {
            warn!("rx: bad header len {len} doffset {doff}");
            self.rx_fail(true, true)?;
            return Ok(false);
        }
        if chan != CHAN_CONTROL && len > MAX_RX_DATASZ || len > MAX_CTL_FRAME {
            warn!("rx: frame too long ({len} bytes, channel {chan})");
            self.rx_fail(true, true)?;
            return Ok(false);
        }
        if seq != self.rx_seq {
            debug!("rx: sequence {seq}, expected {}", self.rx_seq);
        }
        self.rx_seq = seq.wrapping_add(1);
        // Flow control window.
        if window.wrapping_sub(self.tx_seq) > 0x40 {
            self.tx_max = self.tx_seq.wrapping_add(2);
        } else {
            self.tx_max = window;
        }

        let mut frame = first[..len.min(FIRST_READ)].to_vec();
        if len > FIRST_READ {
            let left = len - FIRST_READ;
            let padded = if left > F2_BLOCK_SIZE {
                let pad = F2_BLOCK_SIZE - left % F2_BLOCK_SIZE;
                if pad < F2_BLOCK_SIZE && left + pad + FIRST_READ < MAX_RX_DATASZ {
                    left + pad
                } else {
                    left.next_multiple_of(8)
                }
            } else {
                left.next_multiple_of(8)
            };
            let mut rest = vec![0u8; padded];
            self.f2_read(&mut rest)?;
            frame.extend_from_slice(&rest[..left]);
        }
        let payload = frame[doff..len].to_vec();
        match chan {
            CHAN_CONTROL => self.stats.rx_ctl += 1,
            CHAN_EVENT => self.stats.rx_event += 1,
            CHAN_DATA => self.stats.rx_data += 1,
            _ => self.stats.rx_other += 1,
        }
        match chan {
            CHAN_CONTROL => self.ctl.push_back(payload),
            CHAN_EVENT | CHAN_DATA => {
                if payload.len() <= BDC_HDRLEN || payload[0] >> 4 != BDC_PROTO_VER {
                    debug!(
                        "rx: dropping frame without BDC header on channel {chan}: {:02x?}",
                        &payload[..payload.len().min(16)]
                    );
                    return Ok(true);
                }
                let skip = BDC_HDRLEN + 4 * payload[3] as usize;
                if skip >= payload.len() {
                    return Ok(true);
                }
                let eth = payload[skip..].to_vec();
                let is_event = eth.len() >= 14 && eth[12] == 0x88 && eth[13] == 0x6c;
                if chan == CHAN_EVENT || is_event {
                    self.events.push_back(eth);
                } else {
                    self.rx.push_back(eth);
                }
            }
            CHAN_GLOM => warn!("rx: dropping glom superframe ({len} bytes)"),
            _ => debug!("rx: dropping frame on channel {chan}"),
        }
        Ok(true)
    }

    /// Log the bus state after a control request got no answer, then read
    /// once whether or not the device signalled frames: that tells a
    /// firmware that stopped answering from frames nobody announced.
    fn report_stall(&mut self, what: &str) {
        let intstatus = self
            .bp
            .read32(self.sdio_base + SD_INTSTATUS)
            .unwrap_or(u32::MAX);
        warn!(
            "{what}: tx_seq {} tx_max {} rx_seq {} flow control {} rx_skip {} rx_more {} \
             queued ctl {} rx {} intstatus {intstatus:#x} {:?}",
            self.tx_seq,
            self.tx_max,
            self.rx_seq,
            self.fc_state,
            self.rx_skip,
            self.rx_more,
            self.ctl.len(),
            self.rx.len(),
            self.stats,
        );
        let (data, ctl) = (self.stats.rx_data, self.stats.rx_ctl);
        self.rx_more = true;
        let res = self.poll();
        warn!(
            "{what}: forced read {:?}: {} data and {} control frames",
            res.map(|_| ()),
            self.stats.rx_data - data,
            self.stats.rx_ctl - ctl,
        );
    }

    fn can_send(&self, reserve: u8) -> bool {
        let d = self.tx_max.wrapping_sub(self.tx_seq).wrapping_sub(reserve);
        d != 0 && d & 0x80 == 0
    }

    fn send(&mut self, chan: u8, payload: &[u8]) -> BusResult<()> {
        let len = SDPCM_HDRLEN + payload.len();
        let total = if len > F2_BLOCK_SIZE {
            len.next_multiple_of(F2_BLOCK_SIZE)
        } else {
            len.next_multiple_of(8)
        };
        let mut f = vec![0u8; total];
        f[0..2].copy_from_slice(&(len as u16).to_le_bytes());
        f[2..4].copy_from_slice(&(!(len as u16)).to_le_bytes());
        let sw0 = u32::from(self.tx_seq) | (u32::from(chan) << 8) | ((SDPCM_HDRLEN as u32) << 24);
        f[4..8].copy_from_slice(&sw0.to_le_bytes());
        f[SDPCM_HDRLEN..len].copy_from_slice(payload);
        let mut res = self.f2_write(&f);
        if res.is_err() {
            warn!("tx: frame write failed ({res:?}), retrying");
            let _ = self.bp.sdio.write8(0, sdio::CCCR_ABORT, FUNC2 as u8);
            let _ = self
                .bp
                .sdio
                .write8(FUNC1, SBSDIO_FUNC1_FRAMECTRL, SFC_WF_TERM);
            res = self.f2_write(&f);
        }
        res?;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        Ok(())
    }

    /// Wait (servicing the device) until a send credit is available.
    fn wait_credit(&mut self, reserve: u8, timeout: Duration) -> BusResult<()> {
        let start = Instant::now();
        while !self.can_send(reserve) {
            if start.elapsed() > timeout {
                self.report_stall("no send credit");
                return Err(BusError::NoCredit);
            }
            if !self.poll()? {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Send an Ethernet frame. Returns NoCredit if the firmware's window
    /// or flow control does not allow it now.
    pub fn send_data(&mut self, eth: &[u8]) -> BusResult<()> {
        if self.fc_state || !self.can_send(2) {
            return Err(BusError::NoCredit);
        }
        let mut p = Vec::with_capacity(BDC_HDRLEN + eth.len());
        p.extend_from_slice(&[BDC_PROTO_VER << 4, 0, 0, 0]);
        p.extend_from_slice(eth);
        self.send(CHAN_DATA, &p)?;
        self.stats.tx_data += 1;
        Ok(())
    }

    /// BCDC command: `data` is the request payload; the response payload
    /// (at most `resp_len` bytes) is returned.
    pub fn dcmd(
        &mut self,
        cmd: u32,
        set: bool,
        data: &[u8],
        resp_len: usize,
    ) -> BusResult<Vec<u8>> {
        if self.dead {
            return Err(BusError::Protocol("firmware halted".into()));
        }
        self.reqid = self.reqid.wrapping_add(1);
        let reqid = self.reqid;
        let len = data.len().max(resp_len);
        let mut msg = vec![0u8; BCDC_HDRLEN + len];
        msg[0..4].copy_from_slice(&cmd.to_le_bytes());
        msg[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        let flags = (u32::from(reqid) << 16) | if set { BCDC_FLAG_SET } else { 0 };
        msg[8..12].copy_from_slice(&flags.to_le_bytes());
        msg[BCDC_HDRLEN..BCDC_HDRLEN + data.len()].copy_from_slice(data);
        msg.truncate(BCDC_TX_MAX);
        self.wait_credit(0, DCMD_TIMEOUT)?;
        self.send(CHAN_CONTROL, &msg)?;

        let start = Instant::now();
        let mut idle_polls = 0u32;
        loop {
            while let Some(r) = self.ctl.pop_front() {
                if r.len() < BCDC_HDRLEN {
                    continue;
                }
                let rflags = le32(&r[8..]);
                if (rflags >> 16) as u16 != reqid {
                    debug!("dcmd: stale response id {} (want {reqid})", rflags >> 16);
                    continue;
                }
                if rflags & BCDC_FLAG_ERROR != 0 {
                    return Err(BusError::Firmware(le32(&r[12..]) as i32));
                }
                let body = &r[BCDC_HDRLEN..];
                return Ok(body[..body.len().min(resp_len)].to_vec());
            }
            if start.elapsed() > DCMD_TIMEOUT {
                self.report_stall(&format!("command {cmd} timed out"));
                return Err(BusError::Timeout);
            }
            // Every 50 idle polls, read even without an announcement (see
            // the timer read in net.rs): the reply may wait behind frames
            // the device never signalled.
            idle_polls += 1;
            if idle_polls % 50 == 0 {
                self.rx_more = true;
            }
            if self.poll()? {
                idle_polls = 0;
            } else {
                sleep_ms(1);
            }
        }
    }

    pub fn get_var(&mut self, name: &str, len: usize) -> BusResult<Vec<u8>> {
        let mut req = name.as_bytes().to_vec();
        req.push(0);
        self.dcmd(C_GET_VAR, false, &req, len.max(req.len()))
            .map(|mut v| {
                v.truncate(len);
                v
            })
    }

    pub fn set_var(&mut self, name: &str, data: &[u8]) -> BusResult<()> {
        let mut req = name.as_bytes().to_vec();
        req.push(0);
        req.extend_from_slice(data);
        self.dcmd(C_SET_VAR, true, &req, 0).map(|_| ())
    }

    pub fn get_var_u32(&mut self, name: &str) -> BusResult<u32> {
        let v = self.get_var(name, 4)?;
        if v.len() < 4 {
            return Err(BusError::Protocol(format!("short {name} response")));
        }
        Ok(le32(&v))
    }

    pub fn set_var_u32(&mut self, name: &str, v: u32) -> BusResult<()> {
        self.set_var(name, &v.to_le_bytes())
    }

    pub fn ioctl_get_u32(&mut self, cmd: u32) -> BusResult<u32> {
        let v = self.dcmd(cmd, false, &[0; 4], 4)?;
        if v.len() < 4 {
            return Err(BusError::Protocol(format!("short ioctl {cmd} response")));
        }
        Ok(le32(&v))
    }

    pub fn ioctl_set_u32(&mut self, cmd: u32, v: u32) -> BusResult<()> {
        self.dcmd(cmd, true, &v.to_le_bytes(), 0).map(|_| ())
    }

    pub fn ioctl_set(&mut self, cmd: u32, data: &[u8]) -> BusResult<()> {
        self.dcmd(cmd, true, data, 0).map(|_| ())
    }

    /// Let the card signal interrupts (F1 and F2, like Linux's in-band
    /// SDIO interrupt) and route them to the host controller's IRQ.
    pub fn enable_irq(&mut self) -> BusResult<()> {
        self.bp.sdio.write8(0, sdio::CCCR_IENX, 0x07)?;
        self.bp.sdio.enable_card_irq();
        Ok(())
    }

    /// Acknowledge the controller's record of the card interrupt after
    /// servicing the device.
    pub fn ack_irq(&mut self) {
        self.bp.sdio.clear_card_irq();
    }
}
