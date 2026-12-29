use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::convert::TryFrom;
use std::iter;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::Arc;

use common::dma::Dma;
use common::io::{Io, Mmio};
use common::timeout::Timeout;
use parking_lot::{Mutex, ReentrantMutex, RwLock};
use pcid_interface::irq_helpers::InterruptVector;
use pcid_interface::PciFunctionHandle;
use syscall::error::{Error, Result, EIO};

pub mod cmd;
pub mod executor;
pub mod identify;
pub mod queues;

use self::executor::NvmeExecutor;
pub use self::queues::{NvmeCmd, NvmeCmdQueue, NvmeComp, NvmeCompQueue};

#[repr(C, packed)]
pub struct NvmeRegs {
    /// Controller Capabilities
    cap_low: Mmio<u32>,
    cap_high: Mmio<u32>,
    /// Version
    vs: Mmio<u32>,
    /// Interrupt mask set
    intms: Mmio<u32>,
    /// Interrupt mask clear
    intmc: Mmio<u32>,
    /// Controller configuration
    cc: Mmio<u32>,
    /// Reserved
    _rsvd: Mmio<u32>,
    /// Controller status
    csts: Mmio<u32>,
    /// NVM subsystem reset
    nssr: Mmio<u32>,
    /// Admin queue attributes
    aqa: Mmio<u32>,
    /// Admin submission queue base address
    asq_low: Mmio<u32>,
    asq_high: Mmio<u32>,
    /// Admin completion queue base address
    acq_low: Mmio<u32>,
    acq_high: Mmio<u32>,
    /// Controller memory buffer location
    cmbloc: Mmio<u32>,
    /// Controller memory buffer size
    cmbsz: Mmio<u32>,
}

#[derive(Copy, Clone, Debug)]
pub struct NvmeNamespace {
    pub id: u32,
    pub blocks: u64,
    pub block_size: u64,
}

pub type CqId = u16;
pub type SqId = u16;
pub type CmdId = u16;
pub type AtomicCqId = AtomicU16;
pub type AtomicSqId = AtomicU16;
pub type AtomicCmdId = AtomicU16;
pub type Iv = u16;

struct Caps(u64);

impl Caps {
    fn dstrd(&self) -> u8 {
        ((self.0 >> 32) & 0b1111) as u8
    }
    /// Maximum entries of an I/O queue (MQES + 1).
    fn max_queue_entries(&self) -> usize {
        (self.0 & 0xffff) as usize + 1
    }
    /// The largest power of two up to `wanted` that the controller allows
    /// for an I/O queue (some, like the Optane M10, allow only 128).
    fn io_queue_len(&self, wanted: usize) -> usize {
        let max = self.max_queue_entries().min(wanted);
        1 << (usize::BITS - 1 - max.leading_zeros())
    }
    /// Smallest memory page size the controller supports (CAP.MPSMIN), in
    /// bytes: the unit of MDTS.
    fn min_page_size(&self) -> usize {
        4096 << ((self.0 >> 48) & 0b1111)
    }
}

/// Bytes one I/O command may move: the 2 MiB bounce buffer, which is also
/// what one page of PRP entries describes.
const MAX_TRANSFER_CAP: usize = 512 * 4096;
/// Until the controller is identified, stay with what two PRP entries hold.
const MAX_TRANSFER_DEFAULT: usize = 8192;

pub struct Nvme {
    interrupt_vector: Mutex<InterruptVector>,
    pcid_interface: Mutex<PciFunctionHandle>,
    regs: RwLock<&'static mut NvmeRegs>,

    sq_ivs: RwLock<HashMap<SqId, Iv>>,
    cq_ivs: RwLock<HashMap<CqId, Iv>>,

    // maps interrupt vectors with the completion queues they have
    thread_ctxts: RwLock<HashMap<Iv, Arc<ReentrantMutex<ThreadCtxt>>>>,

    next_sqid: AtomicSqId,
    next_cqid: AtomicCqId,

    caps: Caps,

    /// Largest transfer per I/O command, from MDTS (see identify_controller).
    max_transfer: AtomicUsize,
    /// Spare PRP list pages for zero-copy commands. Several of those can be
    /// in flight at once (each ring request is its own task), so each
    /// command takes its own page.
    prp_pool: Mutex<Vec<Dma<[u64; 512]>>>,
}

pub struct ThreadCtxt {
    buffer: RefCell<Dma<[u8; 512 * 4096]>>, // 2MB of buffer
    buffer_prp: RefCell<Dma<[u64; 512]>>,   // 4KB of PRP for the buffer

    // Yes, technically NVME allows multiple submission queues to be mapped to the same completion
    // queue, but we don't use that feature.
    queues: RefCell<HashMap<u16, (NvmeCmdQueue, NvmeCompQueue)>>,
}

impl ThreadCtxt {
    pub fn push_sqe(
        &self,
        sq_id: SqId,
        cmd_init: impl FnOnce(CmdId) -> NvmeCmd,
        fail: impl FnOnce(),
    ) -> Option<(CqId, CmdId)> {
        match self.queues.borrow_mut().get_mut(&sq_id).unwrap() {
            (sq, _cq) => {
                if sq.is_full() {
                    fail();
                    return None;
                }
                let cmd_id = sq.next_cid;
                sq.next_cid = sq.next_cid.wrapping_add(1);
                let _tail = sq.submit_unchecked(cmd_init(cmd_id));

                Some((sq_id, cmd_id))
            }
        }
    }

    pub fn submit(&self, sq_id: SqId) {
        match self.queues.borrow_mut().get_mut(&sq_id).unwrap() {
            (sq, _cq) => sq.kick(),
        }
    }
}

unsafe impl Send for Nvme {}
unsafe impl Sync for Nvme {}

/// How to handle full submission queues.
pub enum FullSqHandling {
    /// Return an error immediately prior to posting the command.
    ErrorDirectly,

    /// Tell the executor that we want to be notified when a command on the same submission queue
    /// has been completed.
    Wait,
}

impl Nvme {
    pub fn new(
        address: usize,
        interrupt_vector: InterruptVector,
        pcid_interface: PciFunctionHandle,
    ) -> Result<Self> {
        let regs = unsafe { &mut *(address as *mut NvmeRegs) };
        log::debug!("CAP_LOW: {:X}", regs.cap_low.read());
        log::debug!("CAP_HIGH: {:X}", regs.cap_high.read());
        log::debug!("VS: {:X}", regs.vs.read());
        log::debug!("CC: {:X}", regs.cc.read());
        log::debug!("CSTS: {:X}", regs.csts.read());

        let cap_low = u64::from(regs.cap_low.read());
        let cap_high = u64::from(regs.cap_high.read());
        let caps = Caps(cap_low | cap_high << 32);

        Ok(Nvme {
            regs: RwLock::new(unsafe { &mut *(address as *mut NvmeRegs) }),
            thread_ctxts: RwLock::new(
                iter::once((
                    0_u16,
                    Arc::new(ReentrantMutex::new(ThreadCtxt {
                        buffer: RefCell::new(unsafe { Dma::zeroed()?.assume_init() }),
                        buffer_prp: RefCell::new(unsafe { Dma::zeroed()?.assume_init() }),
                        queues: RefCell::new(HashMap::new()),
                    })),
                ))
                .collect(),
            ),

            cq_ivs: RwLock::new(iter::once((0, 0)).collect()),
            sq_ivs: RwLock::new(iter::once((0, 0)).collect()),

            interrupt_vector: Mutex::new(interrupt_vector),
            pcid_interface: Mutex::new(pcid_interface),

            // TODO
            next_sqid: AtomicSqId::new(2),
            next_cqid: AtomicCqId::new(2),

            caps,

            max_transfer: AtomicUsize::new(MAX_TRANSFER_DEFAULT),
            prp_pool: Mutex::new(Vec::new()),
        })
    }
    /// # Locking
    /// Locks `regs`.
    unsafe fn get_doorbell(&self, index: usize) -> &'static mut Mmio<u32> {
        use std::ops::DerefMut;

        let mut regs_guard = self.regs.write();
        let regs: &mut NvmeRegs = regs_guard.deref_mut();

        let addr = (regs as *mut NvmeRegs as usize) + 0x1000 + index * (4 << self.caps.dstrd());
        &mut *(addr as *mut Mmio<u32>)
    }
    fn cur_thread_ctxt(&self) -> Arc<ReentrantMutex<ThreadCtxt>> {
        // TODO: multi-threading
        Arc::clone(self.thread_ctxts.read().get(&0).unwrap())
    }

    pub unsafe fn init(&mut self) -> Result<()> {
        // first (zero) offset of io_cq_id / io_sq_id
        let asq_doorbell = self.get_doorbell(0);
        let acq_doorbell = self.get_doorbell(1);

        let thread_ctxts = self.thread_ctxts.get_mut();

        log::debug!("Disabling controller.");
        self.regs.get_mut().cc.writef(1, false);

        {
            log::trace!("Waiting for not ready.");
            let timeout = Timeout::from_secs(1);
            loop {
                let csts = self.regs.get_mut().csts.read();
                log::trace!("CSTS: {:X}", csts);
                if csts & 1 == 1 {
                    timeout.run().map_err(|()| {
                        log::error!("failed to wait for not ready");
                        Error::new(EIO)
                    })?;
                } else {
                    break;
                }
            }
        }

        if !self.interrupt_vector.get_mut().set_masked_if_fast(false) {
            self.regs.get_mut().intms.write(0xFFFF_FFFF);
            self.regs.get_mut().intmc.write(0x0000_0001);
        }

        {
            let main_ctxt = thread_ctxts.get(&0).unwrap().lock();

            for (i, prp) in main_ctxt.buffer_prp.borrow_mut().iter_mut().enumerate() {
                *prp = (main_ctxt.buffer.borrow_mut().physical() + i * 4096) as u64;
            }

            let regs = self.regs.get_mut();

            let mut queues = main_ctxt.queues.borrow_mut();
            let asq = NvmeCmdQueue::new(asq_doorbell, NvmeCmdQueue::DEFAULT_LEN)?;
            let acq = NvmeCompQueue::new(acq_doorbell, NvmeCompQueue::DEFAULT_LEN)?;

            regs.aqa
                .write(((acq.data.len() as u32 - 1) << 16) | (asq.data.len() as u32 - 1));
            regs.asq_low.write(asq.data.physical() as u32);
            regs.asq_high
                .write((asq.data.physical() as u64 >> 32) as u32);
            regs.acq_low.write(acq.data.physical() as u32);
            regs.acq_high
                .write((acq.data.physical() as u64 >> 32) as u32);

            // Set IOCQES, IOSQES, AMS, MPS, and CSS
            let mut cc = regs.cc.read();
            cc &= 0xFF00000F;
            cc |= (4 << 20) | (6 << 16);
            regs.cc.write(cc);

            queues.insert(0, (asq, acq));
        }

        log::debug!("Enabling controller.");
        self.regs.get_mut().cc.writef(1, true);

        {
            log::debug!("Waiting for ready");
            let timeout = Timeout::from_secs(1);
            loop {
                let csts = self.regs.get_mut().csts.read();
                log::debug!("CSTS: {:X}", csts);
                if csts & 1 == 0 {
                    timeout.run().map_err(|()| {
                        log::error!("failed to wait for ready");
                        Error::new(EIO)
                    })?;
                } else {
                    break;
                }
            }
        }

        Ok(())
    }

    pub fn set_vector_masked(&self, vector: u16, masked: bool) {
        let mut interrupt_vector_guard = (&self).interrupt_vector.lock();

        if !interrupt_vector_guard.set_masked_if_fast(masked) {
            let mut to_mask = 0x0000_0000;
            let mut to_clear = 0x0000_0000;

            let vector = vector as u8;

            if masked {
                assert_ne!(
                    to_clear & (1 << vector),
                    (1 << vector),
                    "nvmed: internal error: cannot both mask and set"
                );
                to_mask |= 1 << vector;
            } else {
                assert_ne!(
                    to_mask & (1 << vector),
                    (1 << vector),
                    "nvmed: internal error: cannot both mask and set"
                );
                to_clear |= 1 << vector;
            }

            if to_mask != 0 {
                (&self).regs.write().intms.write(to_mask);
            }
            if to_clear != 0 {
                (&self).regs.write().intmc.write(to_clear);
            }
        }
    }

    pub async fn submit_and_complete_command(
        &self,
        sq_id: SqId,
        cmd_init: impl FnMut(CmdId) -> NvmeCmd,
    ) -> NvmeComp {
        NvmeExecutor::current().submit(sq_id, cmd_init).await
    }

    pub async fn submit_and_complete_admin_command(
        &self,
        cmd_init: impl FnMut(CmdId) -> NvmeCmd,
    ) -> NvmeComp {
        self.submit_and_complete_command(0, cmd_init).await
    }
    pub async fn create_io_completion_queue(
        &self,
        io_cq_id: CqId,
        vector: Option<Iv>,
    ) -> NvmeCompQueue {
        let doorbell = unsafe { self.get_doorbell(2 * (io_cq_id as usize) + 1) };
        let queue = NvmeCompQueue::new(doorbell, self.caps.io_queue_len(NvmeCompQueue::DEFAULT_LEN))
            .expect("nvmed: failed to allocate I/O completion queue");

        let len = u16::try_from(queue.data.len())
            .expect("nvmed: internal error: I/O CQ longer than 2^16 entries");
        let raw_len = len
            .checked_sub(1)
            .expect("nvmed: internal error: CQID 0 for I/O CQ");

        let comp = self
            .submit_and_complete_admin_command(|cid| {
                NvmeCmd::create_io_completion_queue(
                    cid,
                    io_cq_id,
                    queue.data.physical(),
                    raw_len,
                    vector,
                )
            })
            .await;

        // A queue the controller refused would swallow every command.
        let status = comp.status >> 1;
        if status != 0 {
            panic!("nvmed: creating I/O completion queue {io_cq_id} ({len} entries) failed: status {status:#x}");
        }

        queue
    }
    pub async fn create_io_submission_queue(&self, io_sq_id: SqId, io_cq_id: CqId) -> NvmeCmdQueue {
        let doorbell = unsafe { self.get_doorbell(2 * (io_sq_id as usize)) };
        let q = NvmeCmdQueue::new(doorbell, self.caps.io_queue_len(NvmeCmdQueue::DEFAULT_LEN))
            .expect("failed to create submission queue");

        let len = u16::try_from(q.data.len())
            .expect("nvmed: internal error: I/O SQ longer than 2^16 entries");
        let raw_len = len
            .checked_sub(1)
            .expect("nvmed: internal error: SQID 0 for I/O SQ");

        let comp = self
            .submit_and_complete_admin_command(|cid| {
                NvmeCmd::create_io_submission_queue(
                    cid,
                    io_sq_id,
                    q.data.physical(),
                    raw_len,
                    io_cq_id,
                )
            })
            .await;
        let status = comp.status >> 1;
        if status != 0 {
            panic!("nvmed: creating I/O submission queue {io_sq_id} ({len} entries) failed: status {status:#x}");
        }

        q
    }

    /// Logs the state of the I/O queues and the controller, for a command
    /// that does not complete.
    pub fn log_stuck_state(&self) {
        // No register reads: a controller that stopped answering turns
        // them into completion timeouts, which some host bridges (RK3399)
        // report as a fatal SError.
        let ctxts = self.thread_ctxts.read();
        let Some(ctxt) = ctxts.get(&0) else { return };
        let ctxt = ctxt.lock();
        log::warn!(
            "nvmed: buffer at {:#x}, prp list at {:#x}, prp[0]={:#x}",
            ctxt.buffer.borrow().physical(),
            ctxt.buffer_prp.borrow().physical(),
            ctxt.buffer_prp.borrow()[0]
        );
        for (qid, (sq, cq)) in ctxt.queues.borrow().iter() {
            log::warn!(
                "nvmed: queue {qid}: sq at {:#x} tail {} head {}, cq at {:#x} head {} phase {}",
                sq.data.physical(),
                sq.tail,
                sq.head,
                cq.data.physical(),
                cq.head,
                cq.phase
            );
            for i in 0..2.min(cq.data.len()) {
                let c = unsafe { core::ptr::read_volatile(cq.data[i].get()) };
                let (cid, status, sq_head, sq_id) = (c.cid, c.status, c.sq_head, c.sq_id);
                log::warn!("nvmed:   cqe {i}: cid {cid} status {status:#x} sq_head {sq_head} sq_id {sq_id}");
            }
        }
    }

    pub async fn init_with_queues(&self) -> BTreeMap<u32, NvmeNamespace> {
        log::trace!("preinit");

        self.identify_controller().await;

        let nsids = self.identify_namespace_list(0).await;

        log::debug!("first commands");

        let mut namespaces = BTreeMap::new();

        for nsid in nsids.iter().copied() {
            namespaces.insert(nsid, self.identify_namespace(nsid).await);
        }

        // TODO: Multiple queues
        let cq = self.create_io_completion_queue(1, Some(0)).await;
        log::trace!("created compq");
        let sq = self.create_io_submission_queue(1, 1).await;
        log::trace!("created subq");
        self.thread_ctxts
            .read()
            .get(&0)
            .unwrap()
            .lock()
            .queues
            .borrow_mut()
            .insert(1, (sq, cq));
        self.sq_ivs.write().insert(1, 0);
        self.cq_ivs.write().insert(1, 0);

        namespaces
    }

    async fn namespace_rw(
        &self,
        ctxt: &ThreadCtxt,
        namespace: &NvmeNamespace,
        lba: u64,
        blocks_1: u16,
        write: bool,
    ) -> Result<()> {
        let block_size = namespace.block_size;

        // The timeout path can inspect the list while the read future
        // is pending. Only borrow it while building the command.
        let bytes = (u64::from(blocks_1) + 1) * block_size;
        let (ptr0, ptr1) = {
            let prp = ctxt.buffer_prp.borrow();
            if bytes <= 4096 {
                (prp[0], 0)
            } else if bytes <= 8192 {
                (prp[0], prp[1])
            } else {
                (prp[0], (prp.physical() + 8) as u64)
            }
        };

        let mut cmd = NvmeCmd::default();
        let comp = self
            .submit_and_complete_command(1, |cid| {
                cmd = if write {
                    NvmeCmd::io_write(cid, namespace.id, lba, blocks_1, ptr0, ptr1)
                } else {
                    NvmeCmd::io_read(cid, namespace.id, lba, blocks_1, ptr0, ptr1)
                };
                cmd.clone()
            })
            .await;

        let status = comp.status >> 1;
        if status == 0 {
            Ok(())
        } else {
            log::error!("command {:#x?} failed with status {:#x}", cmd, status);
            Err(Error::new(EIO))
        }
    }

    /// Largest whole number of blocks per I/O command, in bytes.
    fn max_transfer_bytes(&self, block_size: usize) -> usize {
        let max = self.max_transfer.load(Ordering::Relaxed);
        (max / block_size).max(1) * block_size
    }

    pub(crate) fn set_max_transfer(&self, mdts: u8) {
        let max = if mdts == 0 {
            MAX_TRANSFER_CAP
        } else {
            self.caps
                .min_page_size()
                .checked_shl(u32::from(mdts))
                .unwrap_or(MAX_TRANSFER_CAP)
                .min(MAX_TRANSFER_CAP)
        };
        self.max_transfer.store(max, Ordering::Relaxed);
        log::info!("  - Max transfer per command: {} KiB (MDTS {})", max / 1024, mdts);
    }

    pub async fn namespace_read(
        &self,
        namespace: &NvmeNamespace,
        mut lba: u64,
        buf: &mut [u8],
    ) -> Result<usize> {
        let ctxt = self.cur_thread_ctxt();
        let ctxt = ctxt.lock();

        let block_size = namespace.block_size as usize;

        for chunk in buf.chunks_mut(self.max_transfer_bytes(block_size)) {
            let blocks = (chunk.len() + block_size - 1) / block_size;

            assert!(blocks > 0);
            assert!(blocks <= 0x1_0000);

            self.namespace_rw(&*ctxt, namespace, lba, (blocks - 1) as u16, false)
                .await?;

            chunk.copy_from_slice(&ctxt.buffer.borrow()[..chunk.len()]);

            lba += blocks as u64;
        }

        Ok(buf.len())
    }

    pub async fn namespace_write(
        &self,
        namespace: &NvmeNamespace,
        mut lba: u64,
        buf: &[u8],
    ) -> Result<usize> {
        let ctxt = self.cur_thread_ctxt();
        let ctxt = ctxt.lock();

        let block_size = namespace.block_size as usize;

        for chunk in buf.chunks(self.max_transfer_bytes(block_size)) {
            let blocks = (chunk.len() + block_size - 1) / block_size;

            assert!(blocks > 0);
            assert!(blocks <= 0x1_0000);

            ctxt.buffer.borrow_mut()[..chunk.len()].copy_from_slice(chunk);

            self.namespace_rw(&*ctxt, namespace, lba, (blocks - 1) as u16, true)
                .await?;

            lba += blocks as u64;
        }

        Ok(buf.len())
    }

    async fn namespace_rw_zerocopy(
        &self,
        namespace: &NvmeNamespace,
        lba: u64,
        blocks_1: u16,
        write: bool,
        phys_addr: u64,
    ) -> Result<()> {
        let block_size = namespace.block_size;

        let bytes = (u64::from(blocks_1) + 1) * block_size;
        // PRP1 covers up to the end of the first page; the following pages
        // are page-aligned and go either in PRP2 or in a PRP list.
        let page_offset = phys_addr % 4096;
        let first = 4096 - page_offset;
        let mut list_page = None;
        let (ptr0, ptr1) = if bytes <= first {
            (phys_addr, 0)
        } else if bytes <= first + 4096 {
            (phys_addr, phys_addr - page_offset + 4096)
        } else {
            let pages = (bytes - first).div_ceil(4096) as usize;
            if pages > 512 {
                return Err(Error::new(syscall::EINVAL));
            }
            let pooled = self.prp_pool.lock().pop();
            let mut list = match pooled {
                Some(list) => list,
                None => unsafe { Dma::<[u64; 512]>::zeroed()?.assume_init() },
            };
            for (i, entry) in list.iter_mut().take(pages).enumerate() {
                *entry = phys_addr - page_offset + 4096 * (i as u64 + 1);
            }
            let list_phys = list.physical() as u64;
            list_page = Some(list);
            (phys_addr, list_phys)
        };

        let mut cmd = NvmeCmd::default();
        let comp = self
            .submit_and_complete_command(1, |cid| {
                cmd = if write {
                    NvmeCmd::io_write(cid, namespace.id, lba, blocks_1, ptr0, ptr1)
                } else {
                    NvmeCmd::io_read(cid, namespace.id, lba, blocks_1, ptr0, ptr1)
                };
                cmd.clone()
            })
            .await;
        if let Some(list) = list_page {
            self.prp_pool.lock().push(list);
        }

        let status = comp.status >> 1;
        if status == 0 {
            Ok(())
        } else {
            log::error!("command {:#x?} failed with status {:#x}", cmd, status);
            Err(Error::new(EIO))
        }
    }

    pub async fn namespace_read_zerocopy(
        &self,
        namespace: &NvmeNamespace,
        start_lba: u64,
        mut phys_addr: u64,
        num_sectors: u64,
    ) -> Result<()> {
        let end_lba = start_lba + num_sectors;

        let max_blocks = (self.max_transfer_bytes(namespace.block_size as usize)
            / namespace.block_size as usize) as u64;

        let mut lba = start_lba;
        while lba < end_lba {
            let blocks = (end_lba - lba).min(max_blocks);

            self.namespace_rw_zerocopy(namespace, lba, (blocks - 1) as u16, false, phys_addr)
                .await?;

            phys_addr += blocks * namespace.block_size;
            lba += blocks;
        }

        Ok(())
    }

    pub async fn namespace_write_zerocopy(
        &self,
        namespace: &NvmeNamespace,
        start_lba: u64,
        mut phys_addr: u64,
        num_sectors: u64,
    ) -> Result<()> {
        let end_lba = start_lba + num_sectors;
        let max_blocks = (self.max_transfer_bytes(namespace.block_size as usize)
            / namespace.block_size as usize) as u64;

        let mut lba = start_lba;
        while lba < end_lba {
            let blocks = (end_lba - lba).min(max_blocks);

            self.namespace_rw_zerocopy(namespace, lba, (blocks - 1) as u16, true, phys_addr)
                .await?;

            phys_addr += blocks * namespace.block_size;
            lba += blocks;
        }

        Ok(())
    }
}
