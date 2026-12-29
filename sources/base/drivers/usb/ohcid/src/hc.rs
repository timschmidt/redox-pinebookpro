//! Low level OHCI host controller handling: controller reset/start, root hub port control and
//! the Endpoint Descriptor (ED) / General Transfer Descriptor (TD) lists in DMA memory.
//!
//! All descriptors live in three physically contiguous DMA allocations (HCCA, ED pool, TD pool).
//! On aarch64 `common::dma::Dma` maps them uncached, so no cache maintenance is needed; ordering
//! is enforced with `regs::dma_barrier`.
//!
//! List layout:
//! - Control and bulk lists each start at a permanent, skipped "anchor" ED, so the
//!   HcControlHeadED/HcBulkHeadED registers never change after start-up. Real EDs are linked
//!   after the anchor.
//! - The periodic (interrupt) schedule is the classic static binary tree of 63 skipped EDs:
//!   32 nodes for a 32 ms interval, 16 for 16 ms, ..., one for 1 ms. HCCA interrupt table entry
//!   `i` points at 32 ms node `i`; node (p, i) links to node (p/2, i % (p/2)). An interrupt ED
//!   with an interval of p frames is linked directly after one node of level p.
//!
//! Each ED always owns one dummy TD at its tail (HeadP == TailP means "empty"); a transfer fills
//! the dummy, appends new TDs and a new dummy, then advances TailP (OHCI 5.2.8).
//!
//! Completion is detected by polling: a transfer is complete when the ED's HeadP reached the
//! tail dummy, or the controller halted the ED (H bit) on an error. The done queue is not used.

use std::collections::{BTreeMap, VecDeque};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use common::dma::Dma;
use log::{debug, error, info, trace, warn};
use syscall::error::{Error, Result, EINVAL, EIO, ENODEV, ENOMEM, ETIMEDOUT};

use crate::hcd::{CtrlData, Dir, EpKind, PortStatus, Speed, Tt, XferResult};
use crate::regs::*;

const ED_POOL: usize = 256;
const TD_POOL: usize = 1024;
/// Data buffers are page aligned, so a TD of at most 8 KiB crosses at most one 4 KiB page
/// boundary, which is all a general TD can describe (OHCI 4.3.1.3.1).
pub const TD_MAX_BYTES: usize = 8192;
/// Upper bound for one bulk/interrupt transfer request.
pub const MAX_TRANSFER_BYTES: usize = 1024 * 1024;
/// Upper bound for a control transfer data stage (single TD).
pub const MAX_CONTROL_BYTES: usize = TD_MAX_BYTES;

const INT_TREE_NODES: u16 = 63;
const CONTROL_ANCHOR: u16 = 63;
const BULK_ANCHOR: u16 = 64;
const FIRST_FREE_ED: u16 = 65;

/// A hardware endpoint: an ED linked into one of the schedules, plus its dummy tail TD.
#[derive(Debug)]
pub struct HwEndpoint {
    ed: u16,
    tail_td: u16,
    pub kind: EpKind,
    anchor: u16,
}

#[derive(Debug)]
struct TdRec {
    idx: u16,
    start: u32,
    len: u32,
    /// Whether the bytes of this TD count towards the transfer length (not for SETUP).
    counted: bool,
}

/// A transfer that has been queued on an endpoint and not yet collected.
#[derive(Debug)]
pub struct Pending {
    tds: Vec<TdRec>,
    pub len: usize,
    pub dir: Dir,
}

fn phys32(phys: usize) -> u32 {
    u32::try_from(phys).expect("ohcid: DMA address above 4 GiB, OHCI only supports 32-bit")
}

pub struct Hc {
    pub regs: Regs,
    hcca: Dma<[u32; HCCA_WORDS]>,
    eds: Dma<[[u32; 4]]>,
    tds: Dma<[[u32; 4]]>,
    setup_buf: Dma<[u8; 8]>,
    ctrl_buf: Dma<[u8]>,
    ed_free: VecDeque<u16>,
    td_free: VecDeque<u16>,
    /// EDs linked after each anchor ED, in list order.
    anchors: BTreeMap<u16, Vec<u16>>,
    int_load: [u32; INT_TREE_NODES as usize],
    pub ndp: u8,
    fm_interval: u32,
    stopped: bool,
    // A confirmed halt permits unlinking without waiting for frame ticks.
    quiesced: bool,
    /// Completions raise WDH (the controller has an IRQ line).
    completion_irq: bool,
}

impl Hc {
    pub fn new(regs: Regs) -> Result<Self> {
        let hcca = unsafe { Dma::<[u32; HCCA_WORDS]>::zeroed()?.assume_init() };
        let eds = unsafe { Dma::<[[u32; 4]]>::zeroed_slice(ED_POOL)?.assume_init() };
        let tds = unsafe { Dma::<[[u32; 4]]>::zeroed_slice(TD_POOL)?.assume_init() };
        let setup_buf = unsafe { Dma::<[u8; 8]>::zeroed()?.assume_init() };
        let ctrl_buf = unsafe { Dma::<[u8]>::zeroed_slice(MAX_CONTROL_BYTES)?.assume_init() };

        // All structures must be addressable with 32 bits; HCCA needs 256 byte alignment, EDs
        // and TDs 16 bytes. Dma allocations are page aligned.
        for (name, phys, len) in [
            ("HCCA", hcca.physical(), HCCA_WORDS * 4),
            ("ED pool", eds.physical(), ED_POOL * 16),
            ("TD pool", tds.physical(), TD_POOL * 16),
            ("setup buffer", setup_buf.physical(), 8),
            ("control buffer", ctrl_buf.physical(), MAX_CONTROL_BYTES),
        ] {
            if phys + len > 1 << 32 {
                error!("{} at {:#x} is not 32-bit addressable", name, phys);
                return Err(Error::new(ENOMEM));
            }
            assert_eq!(phys & 0xFF, 0, "{} not aligned", name);
            debug!("{} at phys {:#010x}", name, phys);
        }

        let mut hc = Self {
            regs,
            hcca,
            eds,
            tds,
            setup_buf,
            ctrl_buf,
            ed_free: (FIRST_FREE_ED..ED_POOL as u16).collect(),
            td_free: (0..TD_POOL as u16).collect(),
            anchors: BTreeMap::new(),
            int_load: [0; INT_TREE_NODES as usize],
            ndp: 0,
            fm_interval: 0,
            stopped: false,
            quiesced: false,
            completion_irq: false,
        };

        // Static interrupt tree.
        let mut p = 1usize;
        while p <= 32 {
            for i in 0..p {
                let node = Self::int_node(p, i);
                let next = if p == 1 {
                    0
                } else {
                    hc.ed_phys(Self::int_node(p / 2, i % (p / 2)))
                };
                hc.ed_write(node, 0, ED_K);
                hc.ed_write(node, 1, 0);
                hc.ed_write(node, 2, 0);
                hc.ed_write(node, 3, next);
                hc.anchors.insert(node, Vec::new());
            }
            p *= 2;
        }
        for anchor in [CONTROL_ANCHOR, BULK_ANCHOR] {
            hc.ed_write(anchor, 0, ED_K);
            hc.ed_write(anchor, 1, 0);
            hc.ed_write(anchor, 2, 0);
            hc.ed_write(anchor, 3, 0);
            hc.anchors.insert(anchor, Vec::new());
        }
        for i in 0..HCCA_INT_TABLE_ENTRIES {
            let phys = hc.ed_phys(Self::int_node(32, i));
            hc.hcca_write(i, phys);
        }
        for i in HCCA_INT_TABLE_ENTRIES..HCCA_WORDS {
            hc.hcca_write(i, 0);
        }
        dma_barrier();

        Ok(hc)
    }

    fn int_node(period: usize, index: usize) -> u16 {
        (period - 1 + index) as u16
    }

    // --- raw descriptor memory accessors ---

    fn hcca_write(&self, word: usize, value: u32) {
        unsafe { ptr::write_volatile((self.hcca.virt() as *mut u32).add(word), value) }
    }
    fn hcca_read(&self, word: usize) -> u32 {
        unsafe { ptr::read_volatile((self.hcca.virt() as *const u32).add(word)) }
    }
    fn ed_ptr(&self, ed: u16) -> *mut u32 {
        assert!(usize::from(ed) < ED_POOL);
        unsafe { (self.eds.virt() as *mut u32).add(usize::from(ed) * 4) }
    }
    fn ed_read(&self, ed: u16, word: usize) -> u32 {
        unsafe { ptr::read_volatile(self.ed_ptr(ed).add(word)) }
    }
    fn ed_write(&self, ed: u16, word: usize, value: u32) {
        unsafe { ptr::write_volatile(self.ed_ptr(ed).add(word), value) }
    }
    fn ed_phys(&self, ed: u16) -> u32 {
        phys32(self.eds.physical() + usize::from(ed) * 16)
    }
    fn td_ptr(&self, td: u16) -> *mut u32 {
        assert!(usize::from(td) < TD_POOL);
        unsafe { (self.tds.virt() as *mut u32).add(usize::from(td) * 4) }
    }
    fn td_read(&self, td: u16, word: usize) -> u32 {
        unsafe { ptr::read_volatile(self.td_ptr(td).add(word)) }
    }
    fn td_write(&self, td: u16, word: usize, value: u32) {
        unsafe { ptr::write_volatile(self.td_ptr(td).add(word), value) }
    }
    fn td_phys(&self, td: u16) -> u32 {
        phys32(self.tds.physical() + usize::from(td) * 16)
    }
    fn td_clear(&self, td: u16) {
        for w in 0..4 {
            self.td_write(td, w, 0);
        }
    }

    // --- controller bring-up ---

    /// Take the controller over from firmware, reset it and bring it to USBOPERATIONAL with
    /// all three lists enabled, then power the root hub ports. (OHCI 5.1.1)
    pub fn start(&mut self) -> Result<()> {
        let rev = self.regs.read(HC_REVISION);
        info!(
            "OHCI revision {}.{} (raw {:#x})",
            (rev >> 4) & 0xF,
            rev & 0xF,
            rev
        );
        if rev == 0 || rev == 0xFFFF_FFFF {
            error!(
                "HcRevision reads {:#x}: registers not responding (controller clock or power \
                 may have been switched off by the firmware)",
                rev
            );
            return Err(Error::new(ENODEV));
        }
        if rev & 0xFF != 0x10 {
            warn!("unexpected OHCI revision {:#x}, continuing anyway", rev & 0xFF);
        }
        if rev & (1 << 8) != 0 {
            info!("controller reports legacy (emulation) support");
        }

        let control = self.regs.read(HC_CONTROL);
        info!(
            "initial HcControl {:#x} (HCFS {}), HcFmInterval {:#x}, HcHCCA {:#x}, HcRhDescriptorA {:#x}",
            control,
            hcfs_name(control),
            self.regs.read(HC_FM_INTERVAL),
            self.regs.read(HC_HCCA),
            self.regs.read(HC_RH_DESCRIPTOR_A),
        );

        // OHCI 5.1.1.3.3: an SMM driver owns the controller if InterruptRouting is set.
        if control & CTRL_IR != 0 {
            info!("controller owned by SMM/firmware (IR set), requesting ownership change");
            self.regs.write(HC_INTERRUPT_ENABLE, INT_OC);
            self.regs.write(HC_COMMAND_STATUS, CMD_OCR);
            let start = Instant::now();
            while self.regs.read(HC_CONTROL) & CTRL_IR != 0 {
                if start.elapsed() > Duration::from_secs(5) {
                    warn!("ownership change timed out, forcing a reset anyway");
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        // No interrupts: completion is polled.
        self.regs.write(HC_INTERRUPT_DISABLE, INT_ALL | INT_MIE);

        let mut fi = self.regs.read(HC_FM_INTERVAL) & FM_INTERVAL_FI_MASK;
        if !(0x2E00..=0x2F00).contains(&fi) {
            warn!(
                "implausible frame interval {:#x} left by firmware, using default {:#x}",
                fi, FI_DEFAULT
            );
            fi = FI_DEFAULT;
        }
        // FSLargestDataPacket, as computed by the spec / Linux (FSMP macro).
        let fsmps = (6 * (fi - 210) / 7) & 0x7FFF;
        self.fm_interval = fi | (fsmps << 16);

        // Put the bus into USBRESET for 50 ms so every downstream device goes back to its
        // default state (firmware may have left devices addressed/configured).
        let rwc = self.regs.read(HC_CONTROL) & CTRL_RWC;
        self.regs.write(HC_CONTROL, rwc | CTRL_HCFS_RESET);
        let _ = self.regs.read(HC_CONTROL);
        thread::sleep(Duration::from_millis(50));

        // HCCA frame number / done head are owned by the controller after reset.
        self.hcca_write(HCCA_FRAME_NUMBER_WORD, 0);
        self.hcca_write(HCCA_DONE_HEAD_WORD, 0);
        dma_barrier();

        // Software reset. Completes within 10 us; afterwards the controller is in USBSUSPEND
        // and must be set to USBOPERATIONAL within 2 ms, so do not sleep or yield here.
        self.regs.write(HC_COMMAND_STATUS, CMD_HCR);
        let start = Instant::now();
        while self.regs.read(HC_COMMAND_STATUS) & CMD_HCR != 0 {
            if start.elapsed() > Duration::from_millis(1) {
                error!("HcCommandStatus.HCR did not clear, controller reset failed");
                return Err(Error::new(EIO));
            }
            std::hint::spin_loop();
        }

        self.regs
            .write(HC_CONTROL_HEAD_ED, self.ed_phys(CONTROL_ANCHOR));
        self.regs.write(HC_CONTROL_CURRENT_ED, 0);
        self.regs.write(HC_BULK_HEAD_ED, self.ed_phys(BULK_ANCHOR));
        self.regs.write(HC_BULK_CURRENT_ED, 0);
        self.regs.write(HC_HCCA, phys32(self.hcca.physical()));
        let fit = self.regs.read(HC_FM_INTERVAL) & FM_INTERVAL_FIT;
        self.regs
            .write(HC_FM_INTERVAL, (fit ^ FM_INTERVAL_FIT) | self.fm_interval);
        self.regs.write(HC_PERIODIC_START, (9 * fi / 10) & 0x3FFF);
        self.regs.write(HC_LS_THRESHOLD, 0x628);
        self.regs.write(HC_INTERRUPT_STATUS, INT_ALL);
        self.regs.write(
            HC_CONTROL,
            rwc | CTRL_CBSR_MASK | CTRL_PLE | CTRL_CLE | CTRL_BLE | CTRL_HCFS_OPERATIONAL,
        );
        let control = self.regs.read(HC_CONTROL);
        let elapsed = start.elapsed();

        let fm_interval = self.regs.read(HC_FM_INTERVAL);
        let periodic_start = self.regs.read(HC_PERIODIC_START);
        info!(
            "controller reset done in {:?}: HcControl {:#x} (HCFS {}), HcFmInterval {:#x}, HcPeriodicStart {:#x}, HcHCCA {:#x}",
            elapsed,
            control,
            hcfs_name(control),
            fm_interval,
            periodic_start,
            self.regs.read(HC_HCCA),
        );
        if fm_interval & 0x3FFF_0000 == 0 || periodic_start == 0 {
            error!("frame interval / periodic start registers did not take their values");
            return Err(Error::new(EIO));
        }
        if control & CTRL_HCFS_MASK != CTRL_HCFS_OPERATIONAL {
            error!("controller did not enter USBOPERATIONAL");
            return Err(Error::new(EIO));
        }

        // Check that frames are running.
        let fm0 = self.regs.read(HC_FM_NUMBER) & 0xFFFF;
        thread::sleep(Duration::from_millis(5));
        let fm1 = self.regs.read(HC_FM_NUMBER) & 0xFFFF;
        if fm0 == fm1 {
            error!(
                "frame number not advancing ({:#x}); controller clock may be off",
                fm0
            );
            return Err(Error::new(EIO));
        }
        debug!(
            "frame number advanced {:#x} -> {:#x}, HCCA frame number {:#x}",
            fm0,
            fm1,
            self.hcca_read(HCCA_FRAME_NUMBER_WORD) & 0xFFFF
        );

        self.power_ports();
        Ok(())
    }

    fn power_ports(&mut self) {
        let a = self.regs.read(HC_RH_DESCRIPTOR_A);
        let b = self.regs.read(HC_RH_DESCRIPTOR_B);
        self.ndp = (a & RH_A_NDP_MASK) as u8;
        let potpgt_ms = ((a >> RH_A_POTPGT_SHIFT) & 0xFF) * 2;
        info!(
            "root hub: {} port(s), HcRhDescriptorA {:#x} ({}{}{}POTPGT {} ms), HcRhDescriptorB {:#x}, HcRhStatus {:#x}",
            self.ndp,
            a,
            if a & RH_A_NPS != 0 { "always powered, " } else if a & RH_A_PSM != 0 { "per-port power, " } else { "ganged power, " },
            if a & RH_A_NOCP != 0 { "no overcurrent protection, " } else { "" },
            if b & RH_B_PPCM_MASK != 0 { "port power control mask set, " } else { "" },
            potpgt_ms,
            b,
            self.regs.read(HC_RH_STATUS),
        );
        if self.ndp == 0 || self.ndp > 15 {
            warn!("implausible number of downstream ports {}", self.ndp);
            self.ndp = self.ndp.clamp(0, 15);
        }

        // SetGlobalPower powers ganged ports; SetPortPower powers per-port switched ports.
        // Either write is ignored when it does not apply.
        self.regs.write(HC_RH_STATUS, RH_HS_LPSC);
        for port in 1..=self.ndp {
            self.regs.write(Regs::port_offset(port), RH_PS_PPS);
        }
        // Power-on to power-good, then the 100 ms the USB spec gives devices to connect.
        thread::sleep(Duration::from_millis(u64::from(potpgt_ms.max(20)) + 100));
        for port in 1..=self.ndp {
            let status = self.port_status(port);
            info!("root port {}: status {}", port, port_status_str(status));
        }
    }

    pub fn port_status(&self, port: u8) -> u32 {
        self.regs.read(Regs::port_offset(port))
    }

    /// Writes 1 to the given change bits to clear them.
    pub fn port_clear_change(&self, port: u8, bits: u32) {
        self.regs
            .write(Regs::port_offset(port), bits & RH_PS_CHANGE_MASK);
    }

    /// Resets a root hub port for 50 ms (USB 2.0 7.1.7.5 TDRSTR for root ports), in 10 ms steps
    /// like Linux does, and returns whether a low speed device is attached.
    pub fn reset_port(&self, port: u8) -> Result<bool> {
        let off = Regs::port_offset(port);
        let start = Instant::now();
        let mut resets = 0;
        while start.elapsed() < Duration::from_millis(50) || resets == 0 {
            // Wait for a running reset to finish.
            let wait = Instant::now();
            let mut status = self.regs.read(off);
            while status & RH_PS_PRS != 0 {
                if wait.elapsed() > Duration::from_millis(100) {
                    error!(
                        "root port {} reset does not complete: {}",
                        port,
                        port_status_str(status)
                    );
                    return Err(Error::new(ETIMEDOUT));
                }
                thread::yield_now();
                status = self.regs.read(off);
            }
            if status & RH_PS_CCS == 0 {
                warn!("root port {}: device disconnected during reset", port);
                return Err(Error::new(ENODEV));
            }
            if status & RH_PS_PRSC != 0 {
                self.regs.write(off, RH_PS_PRSC);
            }
            self.regs.write(off, RH_PS_PRS);
            resets += 1;
            thread::sleep(Duration::from_millis(10));
        }
        let wait = Instant::now();
        let mut status = self.regs.read(off);
        while status & RH_PS_PRS != 0 && wait.elapsed() < Duration::from_millis(100) {
            thread::yield_now();
            status = self.regs.read(off);
        }
        self.regs.write(off, RH_PS_PRSC | RH_PS_CSC | RH_PS_PESC);
        // Reset recovery time (USB 2.0 7.1.7.5 TRSTRCY).
        thread::sleep(Duration::from_millis(10));
        let status = self.regs.read(off);
        info!(
            "root port {} after {} reset(s): {}",
            port,
            resets,
            port_status_str(status)
        );
        if status & RH_PS_CCS == 0 {
            return Err(Error::new(ENODEV));
        }
        if status & RH_PS_PES == 0 {
            error!("root port {} not enabled after reset", port);
            return Err(Error::new(EIO));
        }
        Ok(status & RH_PS_LSDA != 0)
    }

    /// Interrupt on writeback of the done queue, i.e. whenever a transfer
    /// descriptor completes (used when the controller has an IRQ line).
    pub fn enable_completion_interrupt(&mut self) {
        self.completion_irq = true;
        self.regs.write(HC_INTERRUPT_STATUS, INT_WDH);
        self.regs.write(HC_INTERRUPT_ENABLE, INT_WDH | INT_MIE);
    }

    /// TD DelayInterrupt: with an IRQ line, write the done queue back (and
    /// raise WDH) at the end of the frame in which a TD completes;
    /// otherwise never, completion is polled.
    fn td_di(&self) -> u32 {
        if self.completion_irq {
            TD_DI_0
        } else {
            TD_DI_NONE
        }
    }

    /// Clear a pending completion interrupt so the IRQ line drops.
    pub fn clear_completion_interrupt(&mut self) -> bool {
        if self.regs.read(HC_INTERRUPT_STATUS) & INT_WDH != 0 {
            self.regs.write(HC_INTERRUPT_STATUS, INT_WDH);
            true
        } else {
            false
        }
    }

    /// Logs (and acknowledges) controller error conditions. Returns false if the controller
    /// stopped working.
    pub fn check_health(&mut self) -> bool {
        let status = self.regs.read(HC_INTERRUPT_STATUS);
        let control = self.regs.read(HC_CONTROL);
        let errors = status & (INT_UE | INT_SO);
        if errors != 0 {
            if status & INT_UE != 0 {
                error!(
                    "controller reported an unrecoverable (DMA) error: HcInterruptStatus {:#x}, HcControl {:#x} (HCFS {})",
                    status,
                    control,
                    hcfs_name(control)
                );
            }
            if status & INT_SO != 0 {
                warn!(
                    "scheduling overrun, HcCommandStatus {:#x}",
                    self.regs.read(HC_COMMAND_STATUS)
                );
            }
            self.regs.write(HC_INTERRUPT_STATUS, errors);
        }
        if control & CTRL_HCFS_MASK != CTRL_HCFS_OPERATIONAL {
            if !self.stopped {
                error!(
                    "controller left USBOPERATIONAL: HcControl {:#x} (HCFS {})",
                    control,
                    hcfs_name(control)
                );
            }
            self.stopped = true;
            return false;
        }
        true
    }

    pub fn frame_number(&self) -> u32 {
        self.regs.read(HC_FM_NUMBER) & 0xFFFF
    }

    /// Waits until `n` frame boundaries (SOF) have passed.
    pub fn wait_frames(&self, n: u32) {
        let start = self.frame_number();
        let deadline = Instant::now() + Duration::from_millis(u64::from(n) + 10);
        while (self.frame_number().wrapping_sub(start) & 0xFFFF) < n {
            if Instant::now() > deadline {
                warn!("frame counter stalled while waiting for {} frames", n);
                return;
            }
            thread::yield_now();
        }
    }

    // --- ED / TD management ---

    fn alloc_ed(&mut self) -> Result<u16> {
        self.ed_free.pop_front().ok_or_else(|| {
            error!("out of endpoint descriptors");
            Error::new(ENOMEM)
        })
    }
    fn alloc_tds(&mut self, count: usize) -> Result<Vec<u16>> {
        if self.td_free.len() < count {
            error!(
                "out of transfer descriptors (need {}, have {})",
                count,
                self.td_free.len()
            );
            return Err(Error::new(ENOMEM));
        }
        Ok(self.td_free.drain(..count).collect())
    }

    /// Creates an ED and links it into the schedule.
    #[allow(clippy::too_many_arguments)]
    pub fn create_endpoint(
        &mut self,
        kind: EpKind,
        function_address: u8,
        endpoint_number: u8,
        dir: Option<Dir>,
        low_speed: bool,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<HwEndpoint> {
        let ed = self.alloc_ed()?;
        let td = match self.alloc_tds(1) {
            Ok(tds) => tds[0],
            Err(err) => {
                self.ed_free.push_back(ed);
                return Err(err);
            }
        };
        self.td_clear(td);

        let dir_bits = match (kind, dir) {
            (EpKind::Control, _) | (_, None) => ED_DIR_TD,
            (_, Some(Dir::In)) => ED_DIR_IN,
            (_, Some(Dir::Out)) => ED_DIR_OUT,
        };
        let ctrl = Self::ed_ctrl(function_address, endpoint_number, max_packet_size)
            | (dir_bits << ED_DIR_SHIFT)
            | if low_speed { ED_S } else { 0 };
        self.ed_write(ed, 0, ctrl);
        self.ed_write(ed, 1, self.td_phys(td));
        self.ed_write(ed, 2, self.td_phys(td));
        self.ed_write(ed, 3, 0);

        let anchor = match kind {
            EpKind::Control => CONTROL_ANCHOR,
            EpKind::Bulk => BULK_ANCHOR,
            EpKind::Interrupt => self.pick_int_node(interval),
        };
        // Insert at the front of the anchor's chain.
        let next = self.ed_read(anchor, 3);
        self.ed_write(ed, 3, next);
        dma_barrier();
        self.ed_write(anchor, 3, self.ed_phys(ed));
        dma_barrier();
        self.anchors.get_mut(&anchor).unwrap().insert(0, ed);
        if kind == EpKind::Interrupt {
            self.int_load[usize::from(anchor)] += 1;
        }

        debug!(
            "created {:?} ED {} (phys {:#x}) addr {} ep {} dir {:?} {} mps {} interval {} anchor {}",
            kind,
            ed,
            self.ed_phys(ed),
            function_address,
            endpoint_number,
            dir,
            if low_speed { "low-speed" } else { "full-speed" },
            max_packet_size,
            interval,
            anchor
        );

        Ok(HwEndpoint {
            ed,
            tail_td: td,
            kind,
            anchor,
        })
    }

    fn ed_ctrl(function_address: u8, endpoint_number: u8, max_packet_size: u16) -> u32 {
        (u32::from(function_address) & ED_FA_MASK)
            | ((u32::from(endpoint_number) & 0xF) << ED_EN_SHIFT)
            | ((u32::from(max_packet_size) << ED_MPS_SHIFT) & ED_MPS_MASK)
    }

    /// Chooses the least loaded tree node for the largest power-of-two period <= `interval` ms.
    fn pick_int_node(&self, interval: u8) -> u16 {
        let interval = usize::from(interval.max(1)).min(32);
        let mut period = 1;
        while period * 2 <= interval {
            period *= 2;
        }
        (0..period)
            .map(|i| Self::int_node(period, i))
            .min_by_key(|node| self.int_load[usize::from(*node)])
            .unwrap()
    }

    /// Updates the function address and max packet size of an idle ED (after SET_ADDRESS).
    pub fn set_ed_address(&mut self, ep: &HwEndpoint, function_address: u8, max_packet_size: u16) {
        let ctrl = self.ed_read(ep.ed, 0);
        let keep = ctrl & !(ED_FA_MASK | (0xF << ED_EN_SHIFT) | ED_MPS_MASK);
        let en = ((ctrl >> ED_EN_SHIFT) & 0xF) as u8;
        self.ed_write(
            ep.ed,
            0,
            keep | Self::ed_ctrl(function_address, en, max_packet_size),
        );
        dma_barrier();
    }

    /// Unlinks an ED from its list and frees it together with all TDs of `pending`.
    pub fn destroy_endpoint(&mut self, ep: HwEndpoint, pending: Option<Pending>) {
        let ed_phys = self.ed_phys(ep.ed);
        let ctrl = self.ed_read(ep.ed, 0);
        self.ed_write(ep.ed, 0, ctrl | ED_K);
        dma_barrier();

        let list = self.anchors.get_mut(&ep.anchor).unwrap();
        let pos = list.iter().position(|ed| *ed == ep.ed).unwrap();
        let prev = if pos == 0 { ep.anchor } else { list[pos - 1] };
        list.remove(pos);
        let next = self.ed_read(ep.ed, 3);
        self.ed_write(prev, 3, next);
        dma_barrier();
        if ep.kind == EpKind::Interrupt {
            self.int_load[usize::from(ep.anchor)] -= 1;
        }

        // The controller may still hold a pointer to the ED until the list it is on has been
        // processed again; wait for frame boundaries and for the current-ED registers to move.
        if !self.quiesced {
            self.wait_frames(2);
            let start = Instant::now();
            while [HC_CONTROL_CURRENT_ED, HC_BULK_CURRENT_ED, HC_PERIOD_CURRENT_ED]
                .iter()
                .any(|reg| self.regs.read(*reg) & ED_PTR_MASK == ed_phys)
            {
                if start.elapsed() > Duration::from_millis(20) {
                    warn!("ED {} still referenced by controller after unlink", ep.ed);
                    break;
                }
                thread::yield_now();
            }
        }

        if let Some(pending) = pending {
            for td in pending.tds {
                self.td_free.push_back(td.idx);
            }
        }
        self.td_free.push_back(ep.tail_td);
        self.ed_free.push_back(ep.ed);
        debug!("destroyed ED {}", ep.ed);
    }

    /// Queues TDs `(control word, buffer physical address, length, counted)` on an endpoint.
    fn queue(&mut self, ep: &mut HwEndpoint, specs: &[(u32, u32, u32, bool)]) -> Result<Vec<TdRec>> {
        assert!(!specs.is_empty());
        let new = self.alloc_tds(specs.len())?;
        let mut chain = Vec::with_capacity(specs.len() + 1);
        chain.push(ep.tail_td);
        chain.extend_from_slice(&new);
        let new_tail = *chain.last().unwrap();
        self.td_clear(new_tail);

        let mut recs = Vec::with_capacity(specs.len());
        for (i, &(ctrl, buf, len, counted)) in specs.iter().enumerate() {
            let td = chain[i];
            let (cbp, be) = if len == 0 { (0, 0) } else { (buf, buf + len - 1) };
            self.td_write(td, 0, ctrl);
            self.td_write(td, 1, cbp);
            self.td_write(td, 2, self.td_phys(chain[i + 1]));
            self.td_write(td, 3, be);
            recs.push(TdRec {
                idx: td,
                start: buf,
                len,
                counted,
            });
        }
        dma_barrier();
        self.ed_write(ep.ed, 1, self.td_phys(new_tail));
        ep.tail_td = new_tail;
        dma_barrier();
        match ep.kind {
            EpKind::Control => self.regs.write(HC_COMMAND_STATUS, CMD_CLF),
            EpKind::Bulk => self.regs.write(HC_COMMAND_STATUS, CMD_BLF),
            EpKind::Interrupt => {}
        }
        Ok(recs)
    }

    /// Queues a bulk or interrupt transfer of `len` bytes from/to `buf`.
    pub fn submit(
        &mut self,
        ep: &mut HwEndpoint,
        dir: Dir,
        buf: &Dma<[u8]>,
        len: usize,
    ) -> Result<Pending> {
        if len > buf.len() || len > MAX_TRANSFER_BYTES {
            return Err(Error::new(EINVAL));
        }
        let base = phys32(buf.physical());
        let dp = match dir {
            Dir::In => TD_DP_IN,
            Dir::Out => TD_DP_OUT,
        };
        let common = TD_CC_NOT_ACCESSED | dp | TD_T_CARRY | self.td_di();
        let mut specs = Vec::new();
        let mut offset = 0;
        loop {
            let chunk = (len - offset).min(TD_MAX_BYTES);
            let last = offset + chunk == len;
            // Short packets are only acceptable in the last TD; a short packet earlier makes
            // the controller halt the ED with DataUnderrun, which ends the transfer.
            let ctrl = common | if last { TD_R } else { 0 };
            specs.push((ctrl, base + offset as u32, chunk as u32, true));
            offset += chunk;
            if last {
                break;
            }
        }
        let tds = self.queue(ep, &specs)?;
        trace!("ED {} queued {:?} transfer of {} bytes in {} TDs", ep.ed, dir, len, tds.len());
        Ok(Pending { tds, len, dir })
    }

    pub fn is_done(&self, ep: &HwEndpoint) -> bool {
        let head = self.ed_read(ep.ed, 2);
        head & ED_HEAD_H != 0 || head & ED_PTR_MASK == self.td_phys(ep.tail_td)
    }

    pub fn is_halted(&self, ep: &HwEndpoint) -> bool {
        self.ed_read(ep.ed, 2) & ED_HEAD_H != 0
    }

    /// Evaluates a finished transfer, removes leftover TDs from the ED and frees the TDs.
    ///
    /// If the ED was halted, the halt is cleared unless `keep_stall_halt` is set and the error
    /// was a STALL (so clients can observe the halted endpoint and reset it).
    pub fn collect(&mut self, ep: &mut HwEndpoint, pending: Pending, keep_stall_halt: bool) -> XferResult {
        dma_barrier();
        if !self.is_halted(ep) {
            // All TDs were retired. The controller writes a TD back before advancing the ED's
            // HeadP, but give the write-back a moment in case they become visible out of order.
            let start = Instant::now();
            while pending.tds.iter().any(|td| {
                let code = self.td_read(td.idx, 0) >> TD_CC_SHIFT;
                code == cc::NOT_ACCESSED_E || code == cc::NOT_ACCESSED_F
            }) && start.elapsed() < Duration::from_millis(2)
            {
                std::hint::spin_loop();
                dma_barrier();
            }
        }
        let mut result = XferResult {
            cc: cc::NO_ERROR,
            bytes: 0,
        };
        for td in pending.tds.iter() {
            let ctrl = self.td_read(td.idx, 0);
            let code = ctrl >> TD_CC_SHIFT;
            if code == cc::NOT_ACCESSED_E || code == cc::NOT_ACCESSED_F {
                // Not retired (the ED halted on an earlier TD).
                if result.cc == cc::NO_ERROR {
                    result.cc = code;
                }
                break;
            }
            let cbp = self.td_read(td.idx, 1);
            let bytes = if td.len == 0 || cbp == 0 {
                if code == cc::NO_ERROR {
                    td.len
                } else {
                    0
                }
            } else {
                cbp.wrapping_sub(td.start).min(td.len)
            };
            if td.counted {
                result.bytes += bytes as usize;
            }
            if code != cc::NO_ERROR {
                result.cc = code;
                break;
            }
            // A short packet without error is only possible in a TD with buffer rounding: the
            // last data TD of a bulk/interrupt transfer, or the data stage of a control
            // transfer, which is followed by the status stage TD that still has to be checked.
        }

        let head = self.ed_read(ep.ed, 2);
        let tail_phys = self.td_phys(ep.tail_td);
        if head & ED_HEAD_H != 0 || head & ED_PTR_MASK != tail_phys {
            let keep_halt = keep_stall_halt && result.cc == cc::STALL && head & ED_HEAD_H != 0;
            if head & ED_HEAD_H == 0 {
                // Should not happen: the transfer was considered done but TDs remain.
                warn!("ED {} collected while still active (head {:#x})", ep.ed, head);
                self.skip_and_wait(ep);
            }
            let head = self.ed_read(ep.ed, 2);
            self.ed_write(
                ep.ed,
                2,
                tail_phys | (head & ED_HEAD_C) | if keep_halt { ED_HEAD_H } else { 0 },
            );
            self.unskip(ep);
            dma_barrier();
        }

        for td in pending.tds {
            self.td_free.push_back(td.idx);
        }
        result
    }

    fn skip_and_wait(&mut self, ep: &HwEndpoint) {
        let ctrl = self.ed_read(ep.ed, 0);
        self.ed_write(ep.ed, 0, ctrl | ED_K);
        dma_barrier();
        self.wait_frames(2);
    }
    fn unskip(&mut self, ep: &HwEndpoint) {
        let ctrl = self.ed_read(ep.ed, 0);
        if ctrl & ED_K != 0 {
            dma_barrier();
            self.ed_write(ep.ed, 0, ctrl & !ED_K);
        }
    }

    /// Aborts a queued transfer.
    pub fn cancel(&mut self, ep: &mut HwEndpoint, pending: Pending) {
        debug!("cancelling transfer of {} bytes on ED {}", pending.len, ep.ed);
        self.skip_and_wait(ep);
        let head = self.ed_read(ep.ed, 2);
        self.ed_write(ep.ed, 2, self.td_phys(ep.tail_td) | (head & ED_HEAD_C));
        dma_barrier();
        self.unskip(ep);
        for td in pending.tds {
            self.td_free.push_back(td.idx);
        }
    }

    /// Clears the halt bit and resets the data toggle to DATA0. The ED must be idle.
    pub fn reset_endpoint(&mut self, ep: &HwEndpoint) {
        let head = self.ed_read(ep.ed, 2);
        self.ed_write(ep.ed, 2, head & ED_PTR_MASK);
        dma_barrier();
        if ep.kind == EpKind::Bulk {
            self.regs.write(HC_COMMAND_STATUS, CMD_BLF);
        }
    }

    /// Performs a complete control transfer on `ep`, polling for completion.
    pub fn control(
        &mut self,
        ep: &mut HwEndpoint,
        setup: [u8; 8],
        data: CtrlData<'_>,
        timeout: Duration,
    ) -> Result<XferResult> {
        let (data_dir, data_len) = match &data {
            CtrlData::None => (None, 0),
            CtrlData::In(buf) => (Some(Dir::In), buf.len()),
            CtrlData::Out(buf) => (Some(Dir::Out), buf.len()),
        };
        if data_len > MAX_CONTROL_BYTES {
            error!("control transfer data stage of {} bytes is too large", data_len);
            return Err(Error::new(EINVAL));
        }
        if data_len == 0 && data_dir.is_some() {
            // A zero length data stage is equivalent to no data stage.
            return self.control(ep, setup, CtrlData::None, timeout);
        }

        self.setup_buf.copy_from_slice(&setup);
        if let CtrlData::Out(buf) = &data {
            self.ctrl_buf[..buf.len()].copy_from_slice(buf);
        }

        let setup_phys = phys32(self.setup_buf.physical());
        let buf_phys = phys32(self.ctrl_buf.physical());
        let mut specs = vec![(
            TD_CC_NOT_ACCESSED | TD_DP_SETUP | TD_T_DATA0 | self.td_di(),
            setup_phys,
            8,
            false,
        )];
        if let Some(dir) = data_dir {
            let dp = if dir == Dir::In { TD_DP_IN } else { TD_DP_OUT };
            specs.push((
                TD_CC_NOT_ACCESSED | dp | TD_T_DATA1 | self.td_di() | TD_R,
                buf_phys,
                data_len as u32,
                true,
            ));
        }
        // Status stage: opposite direction of the data stage, IN if there is none.
        let status_dp = if data_dir == Some(Dir::In) { TD_DP_OUT } else { TD_DP_IN };
        specs.push((
            TD_CC_NOT_ACCESSED | status_dp | TD_T_DATA1 | self.td_di(),
            0,
            0,
            false,
        ));

        let tds = self.queue(ep, &specs)?;
        let pending = Pending {
            tds,
            len: data_len,
            dir: data_dir.unwrap_or(Dir::Out),
        };

        let start = Instant::now();
        while !self.is_done(ep) {
            if start.elapsed() > timeout {
                warn!(
                    "control transfer {:02x?} timed out after {:?} (ED head {:#x} tail {:#x}, HcControl {:#x}, HcCommandStatus {:#x}, HcControlCurrentED {:#x})",
                    setup,
                    timeout,
                    self.ed_read(ep.ed, 2),
                    self.ed_read(ep.ed, 1),
                    self.regs.read(HC_CONTROL),
                    self.regs.read(HC_COMMAND_STATUS),
                    self.regs.read(HC_CONTROL_CURRENT_ED),
                );
                self.cancel(ep, pending);
                return Err(Error::new(ETIMEDOUT));
            }
            thread::yield_now();
        }

        let result = self.collect(ep, pending, false);
        if let CtrlData::In(buf) = data {
            let n = result.bytes.min(buf.len());
            buf[..n].copy_from_slice(&self.ctrl_buf[..n]);
        }
        trace!(
            "control {:02x?} -> {} ({} bytes) in {:?}",
            setup,
            cc::name(result.cc),
            result.bytes,
            start.elapsed()
        );
        Ok(result)
    }
}

pub fn hcfs_name(control: u32) -> &'static str {
    match control & CTRL_HCFS_MASK {
        CTRL_HCFS_RESET => "USBRESET",
        CTRL_HCFS_RESUME => "USBRESUME",
        CTRL_HCFS_OPERATIONAL => "USBOPERATIONAL",
        _ => "USBSUSPEND",
    }
}

pub fn port_status_str(status: u32) -> String {
    let mut s = format!("{:#010x}", status);
    for (bit, name) in [
        (RH_PS_CCS, "CCS"),
        (RH_PS_PES, "PES"),
        (RH_PS_PSS, "PSS"),
        (RH_PS_POCI, "POCI"),
        (RH_PS_PRS, "PRS"),
        (RH_PS_PPS, "PPS"),
        (RH_PS_LSDA, "LSDA"),
        (RH_PS_CSC, "CSC"),
        (RH_PS_PESC, "PESC"),
        (RH_PS_PSSC, "PSSC"),
        (RH_PS_OCIC, "OCIC"),
        (RH_PS_PRSC, "PRSC"),
    ] {
        if status & bit != 0 {
            s.push(' ');
            s.push_str(name);
        }
    }
    s
}

impl crate::hcd::HostController for Hc {
    type Endpoint = HwEndpoint;
    type Pending = Pending;
    /// Isochronous transfers are not implemented for OHCI.
    type IsoStream = ();

    fn iso_start(
        &mut self,
        _address: u8,
        _endpoint_number: u8,
        _speed: Speed,
        _max_packet_size: u16,
        _interval: u8,
    ) -> Result<()> {
        Err(Error::new(syscall::error::EOPNOTSUPP))
    }

    fn iso_poll(&mut self, _stream: &mut (), _out: &mut dyn FnMut(&[u8], u16)) {}

    fn iso_stop(&mut self, _stream: ()) {}

    const MAX_TRANSFER_BYTES: usize = MAX_TRANSFER_BYTES;
    const MAX_CONTROL_BYTES: usize = MAX_CONTROL_BYTES;

    fn ports(&self) -> u8 {
        self.ndp
    }

    fn port_status(&self, port: u8) -> PortStatus {
        let raw = Hc::port_status(self, port);
        PortStatus {
            connected: raw & RH_PS_CCS != 0,
            enabled: raw & RH_PS_PES != 0,
            connect_change: raw & RH_PS_CSC != 0,
            enable_change: raw & RH_PS_PESC != 0,
            overcurrent_change: raw & RH_PS_OCIC != 0,
            speed: if raw & RH_PS_LSDA != 0 { Speed::Low } else { Speed::Full },
            raw,
        }
    }

    fn port_status_str(&self, status: &PortStatus) -> String {
        port_status_str(status.raw)
    }

    fn port_clear_change(&self, port: u8, status: &PortStatus) {
        Hc::port_clear_change(self, port, status.raw & (RH_PS_CSC | RH_PS_PESC | RH_PS_OCIC));
    }

    fn reset_port(&mut self, port: u8) -> Result<Speed> {
        Ok(if Hc::reset_port(self, port)? { Speed::Low } else { Speed::Full })
    }

    fn enable_completion_interrupt(&mut self) {
        Hc::enable_completion_interrupt(self)
    }

    fn clear_completion_interrupt(&mut self) -> bool {
        Hc::clear_completion_interrupt(self)
    }

    fn check_health(&mut self) -> bool {
        Hc::check_health(self)
    }

    fn quiesce(&mut self) -> Result<()> {
        let rev = self.regs.read(HC_REVISION);
        if rev == 0 || rev == u32::MAX {
            return Err(Error::new(ENODEV));
        }
        self.regs.write(HC_INTERRUPT_DISABLE, INT_ALL | INT_MIE);
        let rwc = self.regs.read(HC_CONTROL) & CTRL_RWC;
        self.regs.write(HC_CONTROL, rwc | CTRL_HCFS_RESET);
        let _ = self.regs.read(HC_CONTROL);
        self.regs.write(HC_COMMAND_STATUS, CMD_HCR);
        let start = Instant::now();
        loop {
            let control = self.regs.read(HC_CONTROL);
            let idle = control & (CTRL_PLE | CTRL_IE | CTRL_CLE | CTRL_BLE) == 0;
            let state = control & CTRL_HCFS_MASK;
            if idle && matches!(state, CTRL_HCFS_RESET | CTRL_HCFS_SUSPEND)
                && self.regs.read(HC_COMMAND_STATUS) & CMD_HCR == 0
            {
                dma_barrier();
                self.quiesced = true;
                return Ok(());
            }
            if start.elapsed() > Duration::from_millis(10) {
                return Err(Error::new(ETIMEDOUT));
            }
            thread::yield_now();
        }
    }

    fn restart(&mut self) -> Result<()> {
        self.start()?;
        self.quiesced = false;
        self.stopped = false;
        Ok(())
    }

    fn create_endpoint(
        &mut self,
        kind: EpKind,
        address: u8,
        endpoint_number: u8,
        dir: Option<Dir>,
        speed: Speed,
        _tt: Option<Tt>,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<HwEndpoint> {
        if speed == Speed::High {
            error!("OHCI cannot drive high-speed devices");
            return Err(Error::new(EINVAL));
        }
        Hc::create_endpoint(
            self,
            kind,
            address,
            endpoint_number,
            dir,
            speed == Speed::Low,
            max_packet_size,
            interval,
        )
    }

    fn set_address(&mut self, ep: &HwEndpoint, address: u8, max_packet_size: u16) {
        self.set_ed_address(ep, address, max_packet_size)
    }

    fn destroy_endpoint(&mut self, ep: HwEndpoint, pending: Option<Pending>) {
        Hc::destroy_endpoint(self, ep, pending)
    }

    fn endpoint_kind(&self, ep: &HwEndpoint) -> EpKind {
        ep.kind
    }

    fn submit(&mut self, ep: &mut HwEndpoint, dir: Dir, buf: &Dma<[u8]>, len: usize) -> Result<Pending> {
        Hc::submit(self, ep, dir, buf, len)
    }

    fn pending_len(pending: &Pending) -> usize {
        pending.len
    }

    fn pending_dir(pending: &Pending) -> Dir {
        pending.dir
    }

    fn is_done(&self, ep: &HwEndpoint, _pending: &Pending) -> bool {
        Hc::is_done(self, ep)
    }

    fn is_halted(&self, ep: &HwEndpoint) -> bool {
        Hc::is_halted(self, ep)
    }

    fn collect(&mut self, ep: &mut HwEndpoint, pending: Pending, keep_stall_halt: bool) -> XferResult {
        Hc::collect(self, ep, pending, keep_stall_halt)
    }

    fn cancel(&mut self, ep: &mut HwEndpoint, pending: Pending) {
        Hc::cancel(self, ep, pending)
    }

    fn reset_endpoint(&mut self, ep: &HwEndpoint) {
        Hc::reset_endpoint(self, ep)
    }

    fn control(
        &mut self,
        ep: &mut HwEndpoint,
        setup: [u8; 8],
        data: CtrlData<'_>,
        timeout: Duration,
    ) -> Result<XferResult> {
        Hc::control(self, ep, setup, data, timeout)
    }
}
