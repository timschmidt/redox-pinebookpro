//! EHCI (USB 2.0 high-speed) host controller backend.
//!
//! References are to the "Enhanced Host Controller Interface Specification for Universal Serial
//! Bus", revision 1.0 (EHCI).
//!
//! Full and low speed devices on the root ports are handed over to the companion OHCI
//! controller (PortOwner, EHCI 4.2.2), which is driven by its own ohcid process. Full and low
//! speed devices behind a high speed hub are driven here with split transactions through the
//! hub's transaction translator.
//!
//! Memory layout (all uncached DMA memory, see `hc.rs`):
//! - A 1024 entry periodic frame list.
//! - A pool of queue heads (QH, 64 byte slots). QHs 0..63 are the static interrupt tree, the
//!   same as in the OHCI backend: frame `f` points at the 32 ms node `f % 32`, node (p, i)
//!   links to node (p/2, i % (p/2)). Tree nodes never execute (S-mask 0, halted overlay); an
//!   interrupt endpoint QH is linked after a node of its period. QH 63 is the head of the
//!   circular asynchronous list (H bit), control and bulk QHs are linked after it.
//! - A pool of queue element transfer descriptors (qTD, 32 bytes).
//!
//! Like OHCI EDs, each QH owns an inactive dummy qTD at its tail that the overlay's next
//! pointer rests on when the endpoint is idle. A transfer is queued by filling the dummy (its
//! token, with the Active bit, written last), appending further qTDs and a new dummy. Short
//! packets jump to the new dummy through the alternate next pointer, which ends the transfer.
//! The QH overlay is only written while the QH is halted or unlinked, except for the
//! address/max packet size word of an idle control QH (as Linux does).

use std::collections::{BTreeMap, VecDeque};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use common::dma::Dma;
use log::{debug, error, info, trace, warn};
use syscall::error::{
    Error, Result, EBUSY, EINVAL, EIO, ENODEV, ENOMEM, EOPNOTSUPP, ETIMEDOUT, EXDEV,
};

use crate::hcd::{
    cc, iso_flags, CtrlData, Dir, EpKind, HostController, PortStatus, Speed, Tt, XferResult,
};
use crate::regs::{dma_barrier, Regs};

// Capability registers (EHCI 2.2).
const CAPLENGTH: usize = 0x00;
const HCSPARAMS: usize = 0x04;
const HCCPARAMS: usize = 0x08;

// Operational registers (EHCI 2.3), offsets from the operational base.
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const USBINTR: usize = 0x08;
const FRINDEX: usize = 0x0C;
const CTRLDSSEGMENT: usize = 0x10;
const PERIODICLISTBASE: usize = 0x14;
const ASYNCLISTADDR: usize = 0x18;
const CONFIGFLAG: usize = 0x40;
const PORTSC: usize = 0x44;

const CMD_RS: u32 = 1 << 0;
const CMD_HCRESET: u32 = 1 << 1;
const CMD_PSE: u32 = 1 << 4;
const CMD_ASE: u32 = 1 << 5;
const CMD_IAAD: u32 = 1 << 6;
const CMD_ITC_SHIFT: u32 = 16;

const STS_USBINT: u32 = 1 << 0;
const STS_USBERRINT: u32 = 1 << 1;
const STS_PCD: u32 = 1 << 2;
const STS_HSE: u32 = 1 << 4;
const STS_IAA: u32 = 1 << 5;
const STS_HCHALTED: u32 = 1 << 12;
const STS_ASS: u32 = 1 << 15;

const PORT_CCS: u32 = 1 << 0;
const PORT_CSC: u32 = 1 << 1;
const PORT_PE: u32 = 1 << 2;
const PORT_PEC: u32 = 1 << 3;
const PORT_OCA: u32 = 1 << 4;
const PORT_OCC: u32 = 1 << 5;
const PORT_SUSPEND: u32 = 1 << 7;
const PORT_PR: u32 = 1 << 8;
const PORT_LS_SHIFT: u32 = 10;
const PORT_PP: u32 = 1 << 12;
const PORT_PO: u32 = 1 << 13;
/// Write-one-to-clear bits, which must be written as 0 when changing other bits.
const PORT_W1C: u32 = PORT_CSC | PORT_PEC | PORT_OCC;
/// Line status K: a low speed device is attached (EHCI 2.3.9).
const PORT_LS_K: u32 = 0b01;

// Link pointers (EHCI 3.1).
const LINK_T: u32 = 1 << 0;
const LINK_TYP_QH: u32 = 1 << 1;

// QH endpoint characteristics (EHCI 3.6.2).
const QH_EP_SHIFT: u32 = 8;
const QH_EPS_SHIFT: u32 = 12;
const QH_DTC: u32 = 1 << 14;
const QH_H: u32 = 1 << 15;
const QH_MPS_SHIFT: u32 = 16;
const QH_MPS_MASK: u32 = 0x7FF << QH_MPS_SHIFT;
const QH_C: u32 = 1 << 27;
const QH_RL_SHIFT: u32 = 28;
// QH endpoint capabilities.
const QH_CMASK_SHIFT: u32 = 8;
const QH_HUB_SHIFT: u32 = 16;
const QH_PORT_SHIFT: u32 = 23;
const QH_MULT_1: u32 = 1 << 30;

// qTD token (EHCI 3.5.3).
const TOK_PING: u32 = 1 << 0;
const TOK_MMF: u32 = 1 << 2;
const TOK_XACT: u32 = 1 << 3;
const TOK_BABBLE: u32 = 1 << 4;
const TOK_DBE: u32 = 1 << 5;
const TOK_HALTED: u32 = 1 << 6;
const TOK_ACTIVE: u32 = 1 << 7;
const TOK_PID_OUT: u32 = 0 << 8;
const TOK_PID_IN: u32 = 1 << 8;
const TOK_PID_SETUP: u32 = 2 << 8;
const TOK_CERR_3: u32 = 3 << 10;
const TOK_IOC: u32 = 1 << 15;
const TOK_BYTES_SHIFT: u32 = 16;
const TOK_BYTES_MASK: u32 = 0x7FFF;
const TOK_DT: u32 = 1 << 31;

// Isochronous transfer descriptor (iTD, EHCI 3.3).
const ITD_ACTIVE: u32 = 1 << 31;
const ITD_DBE: u32 = 1 << 30;
const ITD_BABBLE: u32 = 1 << 29;
const ITD_XACT: u32 = 1 << 28;
const ITD_LEN_SHIFT: u32 = 16;
const ITD_LEN_MASK: u32 = 0xFFF;
const ITD_IOC: u32 = 1 << 15;
const ITD_PG_SHIFT: u32 = 12;
const ITD_DIR_IN: u32 = 1 << 11;
/// iTD slot size: 16 words, plus the 7 extended buffer pointer words of 64-bit controllers
/// (left zero), rounded up.
const ITD_WORDS: usize = 32;
/// iTDs in an isochronous ring. iTD `i` is linked into every frame `f` with `f % ISO_RING
/// == i`, in front of the interrupt tree node `f % 32`, so this has to be a multiple of 32.
/// It is also the buffering: 64 ms.
const ISO_RING: usize = 64;
/// An interrupt is raised after every this many frames of a stream.
const ISO_IRQ_FRAMES: usize = 4;
/// FRINDEX counts 2048 frames (bits 13:3).
const FRAME_MASK: u32 = 2047;

const FRAME_LIST_ENTRIES: usize = 1024;
const QH_POOL: usize = 128;
const QH_WORDS: usize = 16;
const TD_POOL: usize = 1024;
const TD_WORDS: usize = 8;

const INT_TREE_NODES: u16 = 63;
const ASYNC_HEAD: u16 = 63;
const FIRST_FREE_QH: u16 = 64;

/// Bytes per qTD: buffers are page aligned, so 16 KiB is four full pages (a qTD has five
/// page pointers), and a multiple of every max packet size.
const QTD_MAX_BYTES: usize = 16384;
pub const MAX_TRANSFER_BYTES: usize = 1024 * 1024;
pub const MAX_CONTROL_BYTES: usize = QTD_MAX_BYTES;

/// A hardware endpoint: a QH linked into one of the schedules, plus its dummy tail qTD.
#[derive(Debug)]
pub struct HwEndpoint {
    qh: u16,
    tail_td: u16,
    kind: EpKind,
    anchor: u16,
}

#[derive(Debug)]
struct TdRec {
    idx: u16,
    len: u32,
    /// Whether the bytes of this qTD count towards the transfer length (not for SETUP).
    counted: bool,
    /// A short packet in this qTD ends the transfer (bulk/interrupt data).
    short_ends: bool,
}

/// A transfer that has been queued on an endpoint and not yet collected.
#[derive(Debug)]
pub struct Pending {
    tds: Vec<TdRec>,
    len: usize,
    dir: Dir,
}

/// Where a qTD's alternate next pointer (taken on a short packet) leads.
#[derive(Clone, Copy)]
enum Alt {
    None,
    /// The new dummy qTD after the transfer.
    End,
    /// The qTD with this index in the transfer.
    Td(usize),
}

struct TdSpec {
    token: u32,
    buf: u32,
    len: u32,
    counted: bool,
    alt: Alt,
}

fn phys32(phys: usize) -> u32 {
    u32::try_from(phys).expect("ehci: DMA address above 4 GiB, 64-bit addressing not supported")
}

pub struct Hc {
    cap: Regs,
    op: Regs,
    frame_list: Dma<[u32; FRAME_LIST_ENTRIES]>,
    qhs: Dma<[[u32; QH_WORDS]]>,
    tds: Dma<[[u32; TD_WORDS]]>,
    setup_buf: Dma<[u8; 8]>,
    ctrl_buf: Dma<[u8]>,
    qh_free: VecDeque<u16>,
    td_free: VecDeque<u16>,
    /// QHs linked after each anchor (async head or interrupt tree node), in list order.
    anchors: BTreeMap<u16, Vec<u16>>,
    int_load: [u32; INT_TREE_NODES as usize],
    n_ports: u8,
    stopped: bool,
    // A confirmed halt permits unlinking without waiting for frame ticks.
    quiesced: bool,
    completion_irq: bool,
    /// An isochronous stream is linked into the frame list (only one is supported).
    iso_active: bool,
}

/// A running isochronous IN stream: a ring of `ISO_RING` iTDs with their buffers.
///
/// The controller executes iTD `f % ISO_RING` in frame `f`, each armed microframe slot once
/// (it clears the slot's Active bit). `iso_poll` collects the iTDs of all frames that have
/// passed, oldest first, and re-arms them for their next turn `ISO_RING` frames later. iTDs
/// of the frame being executed are never touched.
pub struct IsoStream {
    itds: Dma<[[u32; ITD_WORDS]]>,
    buf: Dma<[u8]>,
    /// Buffer bytes per iTD (page multiple).
    itd_bytes: usize,
    /// Bytes per transaction slot: max packet size times the high bandwidth multiplier.
    slot_bytes: usize,
    /// Microframes between transactions (1, 2, 4 or 8).
    stride: usize,
    armed: [bool; ISO_RING],
    /// The next frame (FRINDEX >> 3) whose iTD gets collected.
    next_frame: u32,
    /// Packets were lost since the last packet was passed on.
    gap: bool,
}

impl std::fmt::Debug for IsoStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IsoStream")
            .field("slot_bytes", &self.slot_bytes)
            .field("stride", &self.stride)
            .field("next_frame", &self.next_frame)
            .finish()
    }
}

impl IsoStream {
    fn word_ptr(&self, itd: usize, word: usize) -> *mut u32 {
        unsafe { (self.itds.virt() as *mut u32).add(itd * ITD_WORDS + word) }
    }

    fn read(&self, itd: usize, word: usize) -> u32 {
        unsafe { ptr::read_volatile(self.word_ptr(itd, word)) }
    }

    fn write(&self, itd: usize, word: usize, value: u32) {
        unsafe { ptr::write_volatile(self.word_ptr(itd, word), value) }
    }

    fn itd_phys(&self, itd: usize) -> u32 {
        phys32(self.itds.physical() + itd * ITD_WORDS * 4)
    }

    /// Byte offset of a microframe slot within the iTD's buffer.
    fn slot_offset(&self, uframe: usize) -> usize {
        (uframe / self.stride) * self.slot_bytes
    }

    /// Activates all transaction slots of an iTD.
    fn arm(&mut self, itd: usize) {
        let last = 8 - self.stride;
        for uframe in (0..8).step_by(self.stride) {
            let off = self.slot_offset(uframe);
            let ioc = if uframe == last && itd % ISO_IRQ_FRAMES == ISO_IRQ_FRAMES - 1 {
                ITD_IOC
            } else {
                0
            };
            let status = ITD_ACTIVE
                | ((self.slot_bytes as u32) << ITD_LEN_SHIFT)
                | ioc
                | (((off >> 12) as u32) << ITD_PG_SHIFT)
                | (off & 0xFFF) as u32;
            self.write(itd, 1 + uframe, status);
        }
        self.armed[itd] = true;
    }
}

impl Hc {
    /// # Safety
    /// `base` must map the controller's registers (capability and operational).
    pub unsafe fn new(base: *mut u8) -> Result<Self> {
        let cap = unsafe { Regs::new(base) };
        let caplength = (cap.read(CAPLENGTH) & 0xFF) as usize;
        if caplength < 0x10 || caplength > 0x100 {
            error!("invalid CAPLENGTH {:#x}", caplength);
            return Err(Error::new(ENODEV));
        }
        let op = unsafe { Regs::new(base.add(caplength)) };
        let frame_list = unsafe { Dma::<[u32; FRAME_LIST_ENTRIES]>::zeroed()?.assume_init() };
        let qhs = unsafe { Dma::<[[u32; QH_WORDS]]>::zeroed_slice(QH_POOL)?.assume_init() };
        let tds = unsafe { Dma::<[[u32; TD_WORDS]]>::zeroed_slice(TD_POOL)?.assume_init() };
        let setup_buf = unsafe { Dma::<[u8; 8]>::zeroed()?.assume_init() };
        let ctrl_buf = unsafe { Dma::<[u8]>::zeroed_slice(MAX_CONTROL_BYTES)?.assume_init() };
        for (name, phys, len) in [
            ("frame list", frame_list.physical(), FRAME_LIST_ENTRIES * 4),
            ("QH pool", qhs.physical(), QH_POOL * QH_WORDS * 4),
            ("qTD pool", tds.physical(), TD_POOL * TD_WORDS * 4),
            ("setup buffer", setup_buf.physical(), 8),
            ("control buffer", ctrl_buf.physical(), MAX_CONTROL_BYTES),
        ] {
            if phys + len > 1 << 32 || phys & 0xFFF != 0 {
                error!("{} at {:#x} is not usable by the controller", name, phys);
                return Err(Error::new(ENOMEM));
            }
        }
        let mut anchors = BTreeMap::new();
        for node in 0..INT_TREE_NODES {
            anchors.insert(node, Vec::new());
        }
        anchors.insert(ASYNC_HEAD, Vec::new());
        let n_ports = (cap.read(HCSPARAMS) & 0xF) as u8;
        Ok(Self {
            cap,
            op,
            frame_list,
            qhs,
            tds,
            setup_buf,
            ctrl_buf,
            qh_free: (FIRST_FREE_QH..QH_POOL as u16).collect(),
            td_free: (0..TD_POOL as u16).collect(),
            anchors,
            int_load: [0; INT_TREE_NODES as usize],
            n_ports,
            stopped: false,
            quiesced: false,
            completion_irq: false,
            iso_active: false,
        })
    }

    /// Resets the controller, sets up the schedules, starts it and routes all root ports to
    /// it (CONFIGFLAG).
    pub fn start(&mut self) -> Result<()> {
        let version = self.cap.read(CAPLENGTH) >> 16;
        let hcsparams = self.cap.read(HCSPARAMS);
        let hccparams = self.cap.read(HCCPARAMS);
        info!(
            "EHCI version {:x}.{:02x}, HCSPARAMS {:#x} ({} ports), HCCPARAMS {:#x}, USBCMD {:#x}, USBSTS {:#x}",
            version >> 8,
            version & 0xFF,
            hcsparams,
            self.n_ports,
            hccparams,
            self.op.read(USBCMD),
            self.op.read(USBSTS)
        );
        if version == 0 || version == 0xFFFF {
            error!("registers not responding");
            return Err(Error::new(ENODEV));
        }

        // Stop (EHCI 2.3.1: HCRESET only while halted) and reset.
        self.op.write(USBCMD, self.op.read(USBCMD) & !CMD_RS);
        let start = Instant::now();
        while self.op.read(USBSTS) & STS_HCHALTED == 0 {
            if start.elapsed() > Duration::from_millis(50) {
                warn!("controller does not halt, resetting anyway");
                break;
            }
            thread::yield_now();
        }
        self.op.write(USBCMD, CMD_HCRESET);
        let start = Instant::now();
        while self.op.read(USBCMD) & CMD_HCRESET != 0 {
            if start.elapsed() > Duration::from_millis(250) {
                error!("controller reset does not complete");
                return Err(Error::new(ETIMEDOUT));
            }
            thread::sleep(Duration::from_millis(1));
        }

        if hccparams & 1 != 0 {
            // 64-bit capable: all structures are below 4 GiB.
            self.op.write(CTRLDSSEGMENT, 0);
        }
        self.op.write(USBINTR, 0);

        // Interrupt tree and async head.
        for period in [1usize, 2, 4, 8, 16, 32] {
            for i in 0..period {
                let node = Self::int_node(period, i);
                let next = if period == 1 {
                    LINK_T
                } else {
                    self.qh_link(Self::int_node(period / 2, i % (period / 2)))
                };
                self.init_static_qh(node, next, 0);
            }
        }
        self.init_static_qh(ASYNC_HEAD, self.qh_link(ASYNC_HEAD), QH_H);
        for f in 0..FRAME_LIST_ENTRIES {
            let link = self.qh_link(Self::int_node(32, f % 32));
            unsafe { ptr::write_volatile((self.frame_list.virt() as *mut u32).add(f), link) };
        }
        dma_barrier();

        self.op
            .write(PERIODICLISTBASE, phys32(self.frame_list.physical()));
        self.op.write(ASYNCLISTADDR, self.qh_phys(ASYNC_HEAD));
        // 1024 entry frame list, interrupt threshold of one microframe.
        self.op
            .write(USBCMD, (1 << CMD_ITC_SHIFT) | CMD_PSE | CMD_ASE | CMD_RS);
        let start = Instant::now();
        while self.op.read(USBSTS) & STS_HCHALTED != 0 {
            if start.elapsed() > Duration::from_millis(50) {
                error!("controller does not start: USBSTS {:#x}", self.op.read(USBSTS));
                return Err(Error::new(EIO));
            }
            thread::yield_now();
        }

        // Route the ports to this controller (EHCI 4.2).
        self.op.write(CONFIGFLAG, 1);
        let _ = self.op.read(CONFIGFLAG);
        if hcsparams & (1 << 4) != 0 {
            for port in 1..=self.n_ports {
                let v = self.op.read(Self::portsc(port));
                self.op.write(Self::portsc(port), (v & !PORT_W1C) | PORT_PP);
            }
        }
        // Power good time (and time for the ports to see connections).
        thread::sleep(Duration::from_millis(20));
        for port in 1..=self.n_ports {
            info!(
                "root port {}: {}",
                port,
                port_status_str(self.op.read(Self::portsc(port)))
            );
        }
        info!(
            "controller running: USBCMD {:#x}, USBSTS {:#x}",
            self.op.read(USBCMD),
            self.op.read(USBSTS)
        );
        Ok(())
    }

    fn init_static_qh(&self, qh: u16, next: u32, flags: u32) {
        self.qh_write(qh, 0, next);
        self.qh_write(qh, 1, (2 << QH_EPS_SHIFT) | flags);
        self.qh_write(qh, 2, QH_MULT_1);
        self.qh_write(qh, 3, 0);
        self.qh_write(qh, 4, LINK_T);
        self.qh_write(qh, 5, LINK_T);
        self.qh_write(qh, 6, TOK_HALTED);
        for w in 7..QH_WORDS {
            self.qh_write(qh, w, 0);
        }
    }

    fn int_node(period: usize, index: usize) -> u16 {
        (period - 1 + index) as u16
    }

    fn portsc(port: u8) -> usize {
        PORTSC + 4 * (usize::from(port) - 1)
    }

    /// Hands a port over to the companion controller.
    fn release_port(&self, port: u8) {
        let off = Self::portsc(port);
        let v = self.op.read(off);
        self.op.write(off, (v & !PORT_W1C) | PORT_PO);
    }

    fn frame_index(&self) -> u32 {
        self.op.read(FRINDEX) & 0x3FFF
    }

    /// Waits until `n` frames (8n microframes) have passed.
    fn wait_frames(&self, n: u32) {
        if self.quiesced {
            return;
        }
        let start = self.frame_index();
        let deadline = Instant::now() + Duration::from_millis(u64::from(n) + 10);
        while (self.frame_index().wrapping_sub(start) & 0x3FFF) < 8 * n {
            if Instant::now() > deadline {
                warn!("frame index stalled while waiting for {} frames", n);
                return;
            }
            thread::yield_now();
        }
    }

    /// Waits until the controller no longer caches anything from the async schedule
    /// (Interrupt on Async Advance doorbell, EHCI 4.8.2).
    fn async_advance(&self) {
        if self.quiesced || self.op.read(USBSTS) & STS_ASS == 0 {
            return;
        }
        self.op.write(USBSTS, STS_IAA);
        self.op.write(USBCMD, self.op.read(USBCMD) | CMD_IAAD);
        let start = Instant::now();
        while self.op.read(USBSTS) & STS_IAA == 0 {
            if start.elapsed() > Duration::from_millis(20) {
                warn!(
                    "async advance doorbell not acknowledged: USBCMD {:#x} USBSTS {:#x}",
                    self.op.read(USBCMD),
                    self.op.read(USBSTS)
                );
                return;
            }
            thread::yield_now();
        }
        self.op.write(USBSTS, STS_IAA);
    }

    // --- raw descriptor memory accessors ---

    fn qh_ptr(&self, qh: u16) -> *mut u32 {
        assert!(usize::from(qh) < QH_POOL);
        unsafe { (self.qhs.virt() as *mut u32).add(usize::from(qh) * QH_WORDS) }
    }
    fn qh_read(&self, qh: u16, word: usize) -> u32 {
        unsafe { ptr::read_volatile(self.qh_ptr(qh).add(word)) }
    }
    fn qh_write(&self, qh: u16, word: usize, value: u32) {
        unsafe { ptr::write_volatile(self.qh_ptr(qh).add(word), value) }
    }
    fn qh_phys(&self, qh: u16) -> u32 {
        phys32(self.qhs.physical() + usize::from(qh) * QH_WORDS * 4)
    }
    fn qh_link(&self, qh: u16) -> u32 {
        self.qh_phys(qh) | LINK_TYP_QH
    }
    fn td_ptr(&self, td: u16) -> *mut u32 {
        assert!(usize::from(td) < TD_POOL);
        unsafe { (self.tds.virt() as *mut u32).add(usize::from(td) * TD_WORDS) }
    }
    fn td_read(&self, td: u16, word: usize) -> u32 {
        unsafe { ptr::read_volatile(self.td_ptr(td).add(word)) }
    }
    fn td_write(&self, td: u16, word: usize, value: u32) {
        unsafe { ptr::write_volatile(self.td_ptr(td).add(word), value) }
    }
    fn td_phys(&self, td: u16) -> u32 {
        phys32(self.tds.physical() + usize::from(td) * TD_WORDS * 4)
    }
    /// Makes a qTD an inactive dummy.
    fn td_clear(&self, td: u16) {
        self.td_write(td, 0, LINK_T);
        self.td_write(td, 1, LINK_T);
        self.td_write(td, 2, 0);
        for w in 3..TD_WORDS {
            self.td_write(td, w, 0);
        }
    }

    fn alloc_tds(&mut self, count: usize) -> Result<Vec<u16>> {
        if self.td_free.len() < count {
            error!("out of qTDs (need {}, have {})", count, self.td_free.len());
            return Err(Error::new(ENOMEM));
        }
        Ok(self.td_free.drain(..count).collect())
    }

    // --- schedule linking ---

    fn link(&mut self, qh: u16, anchor: u16) {
        let next = self.qh_read(anchor, 0);
        self.qh_write(qh, 0, next);
        dma_barrier();
        self.qh_write(anchor, 0, self.qh_link(qh));
        dma_barrier();
        self.anchors.get_mut(&anchor).unwrap().insert(0, qh);
    }

    /// Removes a QH from its schedule and waits until the controller no longer uses it.
    fn unlink(&mut self, ep: &HwEndpoint) {
        let list = self.anchors.get_mut(&ep.anchor).unwrap();
        let pos = list.iter().position(|qh| *qh == ep.qh).unwrap();
        let prev = if pos == 0 { ep.anchor } else { list[pos - 1] };
        list.remove(pos);
        let next = self.qh_read(ep.qh, 0);
        self.qh_write(prev, 0, next);
        dma_barrier();
        if ep.anchor == ASYNC_HEAD {
            self.async_advance();
        } else {
            self.wait_frames(2);
        }
    }

    /// Chooses the least loaded tree node for a period of `frames` (a power of two <= 32).
    fn pick_int_node(&self, frames: usize) -> u16 {
        (0..frames)
            .map(|i| Self::int_node(frames, i))
            .min_by_key(|node| self.int_load[usize::from(*node)])
            .unwrap()
    }

    /// Queues qTDs on an endpoint: the endpoint's dummy becomes the first qTD, and a new
    /// dummy is appended.
    fn queue(&mut self, ep: &mut HwEndpoint, specs: &[TdSpec]) -> Result<Vec<TdRec>> {
        assert!(!specs.is_empty());
        let new = self.alloc_tds(specs.len())?;
        let mut chain = Vec::with_capacity(specs.len() + 1);
        chain.push(ep.tail_td);
        chain.extend_from_slice(&new);
        let new_tail = *chain.last().unwrap();
        self.td_clear(new_tail);

        let mut recs = Vec::with_capacity(specs.len());
        // Fill back to front so the first qTD (visible to the controller) is completed last.
        for (i, spec) in specs.iter().enumerate().rev() {
            let td = chain[i];
            let alt = match spec.alt {
                Alt::None => LINK_T,
                Alt::End => self.td_phys(new_tail),
                Alt::Td(j) => self.td_phys(chain[j]),
            };
            self.td_write(td, 0, self.td_phys(chain[i + 1]));
            self.td_write(td, 1, alt);
            self.td_write(td, 3, spec.buf);
            let page = spec.buf & !0xFFF;
            for k in 1..5u32 {
                self.td_write(td, 3 + k as usize, page.wrapping_add(k * 0x1000));
            }
            dma_barrier();
            self.td_write(
                td,
                2,
                spec.token | TOK_ACTIVE | (spec.len << TOK_BYTES_SHIFT),
            );
            recs.push(TdRec {
                idx: td,
                len: spec.len,
                counted: spec.counted,
                short_ends: matches!(spec.alt, Alt::End),
            });
        }
        recs.reverse();
        dma_barrier();
        ep.tail_td = new_tail;
        Ok(recs)
    }

    fn token_cc(token: u32, dir: Dir) -> u32 {
        if token & TOK_HALTED == 0 {
            cc::NO_ERROR
        } else if token & TOK_BABBLE != 0 {
            cc::DATA_OVERRUN
        } else if token & TOK_DBE != 0 {
            if dir == Dir::In {
                cc::BUFFER_OVERRUN
            } else {
                cc::BUFFER_UNDERRUN
            }
        } else if token & (TOK_XACT | TOK_MMF) != 0 {
            cc::DEVICE_NOT_RESPONDING
        } else {
            cc::STALL
        }
    }

    fn halted(&self, ep: &HwEndpoint) -> bool {
        self.qh_read(ep.qh, 6) & TOK_HALTED != 0
    }

    fn done(&self, ep: &HwEndpoint, pending: &Pending) -> bool {
        if self.halted(ep) {
            return true;
        }
        for td in pending.tds.iter() {
            let token = self.td_read(td.idx, 2);
            if token & TOK_ACTIVE != 0 {
                return false;
            }
            if token & TOK_HALTED != 0 {
                return true;
            }
            let remaining = (token >> TOK_BYTES_SHIFT) & TOK_BYTES_MASK;
            if remaining > 0 && td.short_ends {
                return true;
            }
        }
        true
    }

    fn collect_inner(&mut self, ep: &mut HwEndpoint, pending: Pending, keep_stall_halt: bool) -> XferResult {
        dma_barrier();
        let mut result = XferResult {
            cc: cc::NO_ERROR,
            bytes: 0,
        };
        for td in pending.tds.iter() {
            let token = self.td_read(td.idx, 2);
            if token & TOK_ACTIVE != 0 {
                // Skipped after a short packet, or not reached because the QH halted.
                if self.halted(ep) && result.cc == cc::NO_ERROR {
                    result.cc = Self::token_cc(self.qh_read(ep.qh, 6), pending.dir);
                }
                break;
            }
            let remaining = (token >> TOK_BYTES_SHIFT) & TOK_BYTES_MASK;
            if td.counted {
                result.bytes += td.len.saturating_sub(remaining) as usize;
            }
            if token & TOK_HALTED != 0 {
                result.cc = Self::token_cc(token, pending.dir);
                if result.cc != cc::STALL {
                    debug!(
                        "QH {} qTD {} halted with token {:#010x}",
                        ep.qh, td.idx, token
                    );
                }
                break;
            }
            if remaining > 0 && td.short_ends {
                break;
            }
        }

        let token = self.qh_read(ep.qh, 6);
        if token & TOK_HALTED != 0 {
            // Rewind the halted QH to the dummy; the controller does not touch halted QHs.
            let keep_halt = keep_stall_halt && result.cc == cc::STALL;
            self.qh_write(ep.qh, 4, self.td_phys(ep.tail_td));
            self.qh_write(ep.qh, 5, LINK_T);
            dma_barrier();
            self.qh_write(
                ep.qh,
                6,
                (token & TOK_DT) | if keep_halt { TOK_HALTED } else { 0 },
            );
            dma_barrier();
        }

        for td in pending.tds {
            self.td_free.push_back(td.idx);
        }
        result
    }
}

impl HostController for Hc {
    type Endpoint = HwEndpoint;
    type Pending = Pending;
    type IsoStream = IsoStream;

    fn iso_start(
        &mut self,
        address: u8,
        endpoint_number: u8,
        speed: Speed,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<IsoStream> {
        if speed != Speed::High {
            // Full speed isochronous endpoints behind a hub need split iTDs (siTD).
            warn!("isochronous transfers are only supported for high speed devices");
            return Err(Error::new(EOPNOTSUPP));
        }
        if self.iso_active {
            warn!("only one isochronous stream at a time is supported");
            return Err(Error::new(EBUSY));
        }
        let mps = usize::from(max_packet_size & 0x7FF);
        let mult = usize::from((max_packet_size >> 11) & 3) + 1;
        let stride = match interval {
            1 => 1,
            2 => 2,
            3 => 4,
            4 => 8,
            _ => {
                warn!("isochronous interval {} is not supported", interval);
                return Err(Error::new(EOPNOTSUPP));
            }
        };
        if mps == 0 || mult > 3 {
            return Err(Error::new(EINVAL));
        }
        let slot_bytes = mps * mult;
        // At most 8 x 3072 bytes = 6 pages, within the iTD's 7 page pointers.
        let itd_bytes = (slot_bytes * (8 / stride)).next_multiple_of(4096);
        let itds = unsafe { Dma::<[[u32; ITD_WORDS]]>::zeroed_slice(ISO_RING)?.assume_init() };
        let buf = unsafe { Dma::<[u8]>::zeroed_slice(ISO_RING * itd_bytes)?.assume_init() };
        if itds.physical() + ISO_RING * ITD_WORDS * 4 > 1 << 32
            || buf.physical() + buf.len() > 1 << 32
            || buf.physical() & 0xFFF != 0
        {
            error!("isochronous buffers are not usable by the controller");
            return Err(Error::new(ENOMEM));
        }
        let mut stream = IsoStream {
            itds,
            buf,
            itd_bytes,
            slot_bytes,
            stride,
            armed: [false; ISO_RING],
            next_frame: 0,
            gap: true,
        };
        let pages = itd_bytes / 4096;
        for i in 0..ISO_RING {
            let base = phys32(stream.buf.physical() + i * itd_bytes);
            let page = |k: usize| if k < pages { base + (k as u32) * 4096 } else { 0 };
            stream.write(
                i,
                9,
                page(0) | (u32::from(endpoint_number) << 8) | u32::from(address),
            );
            stream.write(i, 10, page(1) | ITD_DIR_IN | mps as u32);
            stream.write(i, 11, page(2) | mult as u32);
            for k in 3..7 {
                stream.write(i, 9 + k, page(k));
            }
        }

        // Arm everything except the iTDs of this and the next frame, which the controller
        // may already be executing; they are armed when their frame has passed.
        let now = self.frame_index() >> 3;
        let skip = [now as usize % ISO_RING, (now as usize + 1) % ISO_RING];
        for i in 0..ISO_RING {
            if !skip.contains(&i) {
                stream.arm(i);
            }
        }
        stream.next_frame = now.wrapping_add(2) & FRAME_MASK;

        // Link: iTD i in front of what frame i (and i + ISO_RING, ...) pointed at.
        let fl = self.frame_list.virt() as *mut u32;
        for i in 0..ISO_RING {
            let next = unsafe { ptr::read_volatile(fl.add(i)) };
            stream.write(i, 0, next);
        }
        dma_barrier();
        for f in 0..FRAME_LIST_ENTRIES {
            let i = f % ISO_RING;
            debug_assert_eq!(unsafe { ptr::read_volatile(fl.add(f)) }, stream.read(i, 0));
            // Typ 00: iTD.
            unsafe { ptr::write_volatile(fl.add(f), stream.itd_phys(i)) };
        }
        dma_barrier();
        self.iso_active = true;
        info!(
            "isochronous stream started: address {} endpoint {}, {} x {} bytes every {} microframe(s)",
            address, endpoint_number, mult, mps, stride
        );
        Ok(stream)
    }

    fn iso_poll(&mut self, s: &mut IsoStream, out: &mut dyn FnMut(&[u8], u16)) {
        let now = self.frame_index() >> 3;
        let behind = now.wrapping_sub(s.next_frame) & FRAME_MASK;
        // `behind` frames have passed since the last collection. More than a full ring means
        // the controller found iTDs still waiting to be collected and skipped them.
        let overrun = behind as usize > ISO_RING;
        let count = (behind as usize).min(ISO_RING);
        dma_barrier();
        for j in 0..count {
            let i = (s.next_frame as usize + j) % ISO_RING;
            if !s.armed[i] {
                s.arm(i);
                continue;
            }
            for uframe in (0..8).step_by(s.stride) {
                let status = s.read(i, 1 + uframe);
                if status & ITD_ACTIVE != 0 {
                    // Armed too late for this turn of the frame.
                    s.gap = true;
                    continue;
                }
                let len = ((status >> ITD_LEN_SHIFT) & ITD_LEN_MASK) as usize;
                let mut flags = 0;
                if status & (ITD_DBE | ITD_BABBLE | ITD_XACT) != 0 {
                    flags |= iso_flags::ERROR;
                }
                if len == 0 && flags == 0 {
                    continue;
                }
                if s.gap {
                    flags |= iso_flags::GAP;
                    s.gap = false;
                }
                let off = i * s.itd_bytes + s.slot_offset(uframe);
                let len = len.min(s.slot_bytes);
                out(&s.buf[off..off + len], flags);
            }
            s.arm(i);
        }
        // iTDs left unarmed at the start, once the controller is past their frame.
        let busy = [now as usize % ISO_RING, (now as usize + 1) % ISO_RING];
        for i in 0..ISO_RING {
            if !s.armed[i] && !busy.contains(&i) {
                s.arm(i);
            }
        }
        dma_barrier();
        if overrun {
            s.gap = true;
            s.next_frame = now;
        } else {
            s.next_frame = (s.next_frame + count as u32) & FRAME_MASK;
        }
    }

    fn iso_stop(&mut self, s: IsoStream) {
        let fl = self.frame_list.virt() as *mut u32;
        for f in 0..FRAME_LIST_ENTRIES {
            let next = s.read(f % ISO_RING, 0);
            unsafe { ptr::write_volatile(fl.add(f), next) };
        }
        dma_barrier();
        // The controller may still hold an iTD of the current frame.
        self.wait_frames(2);
        self.iso_active = false;
        info!("isochronous stream stopped");
        drop(s);
    }

    const MAX_TRANSFER_BYTES: usize = MAX_TRANSFER_BYTES;
    const MAX_CONTROL_BYTES: usize = MAX_CONTROL_BYTES;

    fn ports(&self) -> u8 {
        self.n_ports
    }

    fn port_status(&self, port: u8) -> PortStatus {
        let raw = self.op.read(Self::portsc(port));
        PortStatus {
            connected: raw & PORT_CCS != 0 && raw & PORT_PO == 0,
            enabled: raw & PORT_PE != 0,
            connect_change: raw & PORT_CSC != 0,
            enable_change: raw & PORT_PEC != 0,
            overcurrent_change: raw & PORT_OCC != 0,
            speed: Speed::High,
            raw,
        }
    }

    fn port_status_str(&self, status: &PortStatus) -> String {
        port_status_str(status.raw)
    }

    fn port_clear_change(&self, port: u8, status: &PortStatus) {
        let off = Self::portsc(port);
        let v = self.op.read(off);
        self.op.write(off, (v & !PORT_W1C) | (status.raw & PORT_W1C));
    }

    /// Port reset as in EHCI 4.2.2: low speed devices are handed over right away (line state
    /// K), full speed devices after a reset that does not enable the port (no chirp).
    fn reset_port(&mut self, port: u8) -> Result<Speed> {
        let off = Self::portsc(port);
        let v = self.op.read(off);
        if v & PORT_CCS == 0 {
            return Err(Error::new(ENODEV));
        }
        if (v >> PORT_LS_SHIFT) & 0b11 == PORT_LS_K {
            info!("root port {}: low-speed device, releasing it to the companion", port);
            self.release_port(port);
            return Err(Error::new(EXDEV));
        }
        self.op.write(off, (v & !(PORT_W1C | PORT_PE)) | PORT_PR);
        thread::sleep(Duration::from_millis(50));
        let v = self.op.read(off);
        self.op.write(off, v & !(PORT_W1C | PORT_PR));
        let start = Instant::now();
        let mut v = self.op.read(off);
        while v & PORT_PR != 0 {
            if start.elapsed() > Duration::from_millis(100) {
                error!("root port {} reset does not complete: {}", port, port_status_str(v));
                return Err(Error::new(ETIMEDOUT));
            }
            thread::yield_now();
            v = self.op.read(off);
        }
        // The port enable bit can lag the end of reset by a few microseconds.
        thread::sleep(Duration::from_millis(2));
        let v = self.op.read(off);
        info!("root port {} after reset: {}", port, port_status_str(v));
        if v & PORT_CCS == 0 {
            return Err(Error::new(ENODEV));
        }
        if v & PORT_PE == 0 {
            info!("root port {}: full-speed device, releasing it to the companion", port);
            self.release_port(port);
            return Err(Error::new(EXDEV));
        }
        // Reset recovery time (USB 2.0 7.1.7.5 TRSTRCY).
        thread::sleep(Duration::from_millis(10));
        Ok(Speed::High)
    }

    fn enable_completion_interrupt(&mut self) {
        self.completion_irq = true;
        self.op.write(USBSTS, STS_USBINT | STS_USBERRINT);
        self.op.write(USBINTR, STS_USBINT | STS_USBERRINT);
    }

    fn clear_completion_interrupt(&mut self) -> bool {
        let sts = self.op.read(USBSTS) & (STS_USBINT | STS_USBERRINT | STS_PCD);
        if sts != 0 {
            self.op.write(USBSTS, sts);
        }
        sts & STS_USBINT != 0
    }

    fn quiesce(&mut self) -> Result<()> {
        let version = self.cap.read(CAPLENGTH) >> 16;
        if version == 0 || version == 0xffff {
            return Err(Error::new(ENODEV));
        }
        self.op.write(USBINTR, 0);
        self.op.write(USBCMD, self.op.read(USBCMD) & !CMD_RS);
        let start = Instant::now();
        loop {
            let status = self.op.read(USBSTS);
            if status != u32::MAX && status & STS_HCHALTED != 0
                && self.op.read(USBCMD) & CMD_RS == 0
            {
                dma_barrier();
                self.quiesced = true;
                return Ok(());
            }
            if start.elapsed() > Duration::from_millis(50) {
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

    fn check_health(&mut self) -> bool {
        let sts = self.op.read(USBSTS);
        if sts & STS_HSE != 0 {
            error!(
                "host system error (DMA): USBCMD {:#x} USBSTS {:#x}",
                self.op.read(USBCMD),
                sts
            );
            self.op.write(USBSTS, STS_HSE);
        }
        if sts & STS_HCHALTED != 0 {
            if !self.stopped {
                error!("controller halted: USBSTS {:#x}", sts);
            }
            self.stopped = true;
            return false;
        }
        true
    }

    fn create_endpoint(
        &mut self,
        kind: EpKind,
        address: u8,
        endpoint_number: u8,
        dir: Option<Dir>,
        speed: Speed,
        tt: Option<Tt>,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<HwEndpoint> {
        if speed != Speed::High && tt.is_none() {
            error!("{} endpoint without a transaction translator", speed.name());
            return Err(Error::new(EINVAL));
        }
        let qh = self.qh_free.pop_front().ok_or_else(|| {
            error!("out of queue heads");
            Error::new(ENOMEM)
        })?;
        let tail = match self.alloc_tds(1) {
            Ok(tds) => tds[0],
            Err(err) => {
                self.qh_free.push_back(qh);
                return Err(err);
            }
        };
        self.td_clear(tail);

        let eps = match speed {
            Speed::Full => 0,
            Speed::Low => 1,
            Speed::High => 2,
        };
        let mut chars = u32::from(address & 0x7F)
            | (u32::from(endpoint_number & 0xF) << QH_EP_SHIFT)
            | (eps << QH_EPS_SHIFT)
            | ((u32::from(max_packet_size) << QH_MPS_SHIFT) & QH_MPS_MASK);
        if kind == EpKind::Control {
            chars |= QH_DTC;
            if speed != Speed::High {
                chars |= QH_C;
            }
        }
        if speed == Speed::High && kind != EpKind::Interrupt {
            // NAK counter reload (Linux EHCI_TUNE_RL_HS).
            chars |= 4 << QH_RL_SHIFT;
        }

        let (smask, cmask, anchor) = if kind == EpKind::Interrupt {
            let (smask, cmask, frames) = if speed == Speed::High {
                // bInterval is an exponent: 2^(bInterval-1) microframes.
                let uframes = 1usize << (interval.clamp(1, 16) - 1);
                match uframes {
                    1 => (0xFF, 0, 1),
                    2 => (0x55, 0, 1),
                    4 => (0x11, 0, 1),
                    n => (0x01, 0, (n / 8).min(32)),
                }
            } else {
                // bInterval in frames; start split in microframe 0, complete splits in 2-4.
                let interval = usize::from(interval.max(1)).min(32);
                let mut frames = 1;
                while frames * 2 <= interval {
                    frames *= 2;
                }
                (0x01, 0x1C, frames)
            };
            (smask, cmask, self.pick_int_node(frames))
        } else {
            (0, 0, ASYNC_HEAD)
        };
        let tt = tt.unwrap_or(Tt {
            hub_address: 0,
            hub_port: 0,
        });
        let caps = QH_MULT_1
            | (u32::from(tt.hub_port & 0x7F) << QH_PORT_SHIFT)
            | (u32::from(tt.hub_address & 0x7F) << QH_HUB_SHIFT)
            | (cmask << QH_CMASK_SHIFT)
            | smask;

        self.qh_write(qh, 1, chars);
        self.qh_write(qh, 2, caps);
        self.qh_write(qh, 3, 0);
        self.qh_write(qh, 4, self.td_phys(tail));
        self.qh_write(qh, 5, LINK_T);
        self.qh_write(qh, 6, 0);
        for w in 7..QH_WORDS {
            self.qh_write(qh, w, 0);
        }
        self.link(qh, anchor);
        if kind == EpKind::Interrupt {
            self.int_load[usize::from(anchor)] += 1;
        }
        debug!(
            "created {:?} QH {} (phys {:#x}) addr {} ep {} dir {:?} {} mps {} interval {} anchor {} chars {:#010x} caps {:#010x}",
            kind,
            qh,
            self.qh_phys(qh),
            address,
            endpoint_number,
            dir,
            speed.name(),
            max_packet_size,
            interval,
            anchor,
            chars,
            caps
        );
        Ok(HwEndpoint {
            qh,
            tail_td: tail,
            kind,
            anchor,
        })
    }

    fn set_address(&mut self, ep: &HwEndpoint, address: u8, max_packet_size: u16) {
        let chars = self.qh_read(ep.qh, 1);
        let chars = (chars & !(0x7F | QH_MPS_MASK))
            | u32::from(address & 0x7F)
            | ((u32::from(max_packet_size) << QH_MPS_SHIFT) & QH_MPS_MASK);
        self.qh_write(ep.qh, 1, chars);
        dma_barrier();
    }

    fn destroy_endpoint(&mut self, ep: HwEndpoint, pending: Option<Pending>) {
        self.unlink(&ep);
        if ep.kind == EpKind::Interrupt {
            self.int_load[usize::from(ep.anchor)] -= 1;
        }
        if let Some(pending) = pending {
            for td in pending.tds {
                self.td_free.push_back(td.idx);
            }
        }
        self.td_free.push_back(ep.tail_td);
        self.qh_free.push_back(ep.qh);
        debug!("destroyed QH {}", ep.qh);
    }

    fn endpoint_kind(&self, ep: &HwEndpoint) -> EpKind {
        ep.kind
    }

    fn submit(&mut self, ep: &mut HwEndpoint, dir: Dir, buf: &Dma<[u8]>, len: usize) -> Result<Pending> {
        if len > buf.len() || len > MAX_TRANSFER_BYTES {
            return Err(Error::new(EINVAL));
        }
        let base = phys32(buf.physical());
        let pid = match dir {
            Dir::In => TOK_PID_IN,
            Dir::Out => TOK_PID_OUT,
        };
        let mut specs = Vec::new();
        let mut offset = 0;
        loop {
            let chunk = (len - offset).min(QTD_MAX_BYTES);
            let last = offset + chunk == len;
            specs.push(TdSpec {
                token: pid | TOK_CERR_3 | if last { TOK_IOC } else { 0 },
                buf: base + offset as u32,
                len: chunk as u32,
                counted: true,
                alt: Alt::End,
            });
            offset += chunk;
            if last {
                break;
            }
        }
        let tds = self.queue(ep, &specs)?;
        trace!("QH {} queued {:?} transfer of {} bytes in {} qTDs", ep.qh, dir, len, tds.len());
        Ok(Pending { tds, len, dir })
    }

    fn pending_len(pending: &Pending) -> usize {
        pending.len
    }

    fn pending_dir(pending: &Pending) -> Dir {
        pending.dir
    }

    fn is_done(&self, ep: &HwEndpoint, pending: &Pending) -> bool {
        self.done(ep, pending)
    }

    fn is_halted(&self, ep: &HwEndpoint) -> bool {
        self.halted(ep)
    }

    fn collect(&mut self, ep: &mut HwEndpoint, pending: Pending, keep_stall_halt: bool) -> XferResult {
        self.collect_inner(ep, pending, keep_stall_halt)
    }

    fn cancel(&mut self, ep: &mut HwEndpoint, pending: Pending) {
        debug!("cancelling transfer of {} bytes on QH {}", pending.len, ep.qh);
        self.unlink(ep);
        let token = self.qh_read(ep.qh, 6);
        self.qh_write(ep.qh, 4, self.td_phys(ep.tail_td));
        self.qh_write(ep.qh, 5, LINK_T);
        self.qh_write(ep.qh, 6, token & (TOK_DT | TOK_PING));
        dma_barrier();
        self.link(ep.qh, ep.anchor);
        for td in pending.tds {
            self.td_free.push_back(td.idx);
        }
    }

    fn reset_endpoint(&mut self, ep: &HwEndpoint) {
        self.qh_write(ep.qh, 4, self.td_phys(ep.tail_td));
        self.qh_write(ep.qh, 5, LINK_T);
        dma_barrier();
        self.qh_write(ep.qh, 6, 0);
        dma_barrier();
    }

    fn control(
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
        let data_dir = if data_len == 0 { None } else { data_dir };

        self.setup_buf.copy_from_slice(&setup);
        if let CtrlData::Out(buf) = &data {
            self.ctrl_buf[..buf.len()].copy_from_slice(buf);
        }
        let mut specs = vec![TdSpec {
            token: TOK_PID_SETUP | TOK_CERR_3,
            buf: phys32(self.setup_buf.physical()),
            len: 8,
            counted: false,
            alt: Alt::None,
        }];
        if let Some(dir) = data_dir {
            specs.push(TdSpec {
                token: TOK_DT
                    | TOK_CERR_3
                    | if dir == Dir::In { TOK_PID_IN } else { TOK_PID_OUT },
                buf: phys32(self.ctrl_buf.physical()),
                len: data_len as u32,
                counted: true,
                // A short data stage continues with the status stage.
                alt: Alt::Td(2),
            });
        }
        // Status stage: opposite direction of the data stage, IN if there is none.
        specs.push(TdSpec {
            token: TOK_DT
                | TOK_CERR_3
                | TOK_IOC
                | if data_dir == Some(Dir::In) { TOK_PID_OUT } else { TOK_PID_IN },
            buf: 0,
            len: 0,
            counted: false,
            alt: Alt::None,
        });
        let tds = self.queue(ep, &specs)?;
        let pending = Pending {
            tds,
            len: data_len,
            dir: data_dir.unwrap_or(Dir::Out),
        };

        let start = Instant::now();
        while !self.done(ep, &pending) {
            if start.elapsed() > timeout {
                warn!(
                    "control transfer {:02x?} timed out after {:?} (QH {} chars {:#x} caps {:#x} overlay next {:#x} token {:#x}, USBCMD {:#x} USBSTS {:#x})",
                    setup,
                    timeout,
                    ep.qh,
                    self.qh_read(ep.qh, 1),
                    self.qh_read(ep.qh, 2),
                    self.qh_read(ep.qh, 4),
                    self.qh_read(ep.qh, 6),
                    self.op.read(USBCMD),
                    self.op.read(USBSTS),
                );
                self.cancel(ep, pending);
                return Err(Error::new(ETIMEDOUT));
            }
            thread::yield_now();
        }

        let result = self.collect_inner(ep, pending, false);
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

pub fn port_status_str(status: u32) -> String {
    let mut s = format!("{:#010x}", status);
    for (bit, name) in [
        (PORT_CCS, "CCS"),
        (PORT_CSC, "CSC"),
        (PORT_PE, "PE"),
        (PORT_PEC, "PEC"),
        (PORT_OCA, "OCA"),
        (PORT_OCC, "OCC"),
        (PORT_SUSPEND, "SUSPEND"),
        (PORT_PR, "PR"),
        (PORT_PP, "PP"),
        (PORT_PO, "OWNER"),
    ] {
        if status & bit != 0 {
            s.push(' ');
            s.push_str(name);
        }
    }
    s.push_str(match (status >> PORT_LS_SHIFT) & 0b11 {
        0b00 => " SE0",
        0b01 => " K",
        0b10 => " J",
        _ => " LS?",
    });
    s
}
