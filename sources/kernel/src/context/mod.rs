//! # Context management
//!
//! For resources on contexts, please consult [wikipedia](https://en.wikipedia.org/wiki/Context_switch) and  [osdev](https://wiki.osdev.org/Context_Switching)

use alloc::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
};
use core::{cell::Ref, cmp::Reverse, num::NonZeroUsize, ops::Deref};

use crate::{
    context::memory::AddrSpaceWrapper,
    cpu_set::{LogicalCpuId, LogicalCpuSet},
    cpu_stats::{CpuState, CpuStatsData},
    ipi::{ipi, IpiKind, IpiTarget},
    memory::{RmmA, RmmArch, TableKind},
    percpu::{self, get_percpu_block, PercpuBlock},
    sync::{
        ArcRwLockWriteGuard, CleanLockToken, LockToken, RwLock, RwLockReadGuard, RwLockWriteGuard,
        L1, L2, L3, L4,
    },
    syscall::error::Result,
};

use self::context::Kstack;
pub use self::{
    context::{BorrowedHtBuf, Context, Status},
    switch::switch,
};

pub type ContextLock = RwLock<L4, Context>;
pub type ArcContextLockWriteGuard = ArcRwLockWriteGuard<L4, Context>;

#[cfg(target_arch = "aarch64")]
#[path = "arch/aarch64.rs"]
mod arch;

#[cfg(target_arch = "x86")]
#[path = "arch/x86.rs"]
mod arch;

#[cfg(target_arch = "x86_64")]
#[path = "arch/x86_64.rs"]
mod arch;

#[cfg(target_arch = "riscv64")]
#[path = "arch/riscv64.rs"]
mod arch;

/// Context struct
pub mod context;

/// Context switch function
pub mod switch;

/// Load averages (/scheme/sys/loadavg).
pub mod loadavg;

/// File struct - defines a scheme and a file number
pub mod file;

/// Memory struct - contains a set of pages for a context
pub mod memory;

/// Signal handling
pub mod signal;

/// Timeout handling
pub mod timeout;

pub use self::switch::switch_finish_hook;

/// Maximum context files
pub const CONTEXT_MAX_FILES: usize = 65_536;

pub use self::arch::empty_cr3;

// Set of weak references to all contexts available for scheduling. The only strong references are
// the context file descriptors.
static CONTEXTS: RwLock<L2, BTreeSet<ContextRef>> = RwLock::new(BTreeSet::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContextQueueKey {
    vd: u64,
    rem_slice: Reverse<u64>,
    ctxt_id: u32,
    /// The CPU whose run queue holds the entry.
    cpu: u32,
}

impl ContextQueueKey {
    /// `cpu` of a context that is in no run queue yet.
    const NO_CPU: u32 = u32::MAX;
}

#[derive(Debug)]
pub struct ContextQueueValue {
    vtime: u64,
    weight: u64,
    context_ref: WeakContextRef,
}

#[derive(Debug)]
pub struct RunContextData {
    queue: BTreeMap<ContextQueueKey, ContextQueueValue>,
    timers: BTreeSet<(u128, WeakContextRef)>, // (wake, context)
    v: u64,
    total_weight: u64,
    min_vtime: u64,
}

impl RunContextData {
    pub const fn new() -> Self {
        Self {
            queue: BTreeMap::new(),
            timers: BTreeSet::new(),
            v: 0,
            total_weight: 0,
            min_vtime: 0,
        }
    }
    pub fn is_stealable(&self) -> bool {
        !self.queue.is_empty()
    }
    fn queue_insert(&mut self, k: ContextQueueKey, v: ContextQueueValue) {
        // it is forbidden to push kmain context
        /*
        if let Some(ctx) = v.context_ref.upgrade() {
            let mut t = unsafe { CleanLockToken::new() };
            if let Some(g) = ctx.try_read(t.token()) {
                if !g.userspace {
                    panic!(
                        "CPU {} was trying to push {:?} {id}",
                        crate::cpu_id().get(),
                        g.name.as_str(),
                    );
                }
            }
        }
        */
        self.queue.insert(k, v);
    }
}

/// Get the global schemes list, const
pub fn contexts(token: LockToken<'_, L1>) -> RwLockReadGuard<'_, L2, BTreeSet<ContextRef>> {
    CONTEXTS.read(token)
}

/// Get per cpu contexts, mutable
pub fn contexts_mut(token: LockToken<'_, L1>) -> RwLockWriteGuard<'_, L2, BTreeSet<ContextRef>> {
    CONTEXTS.write(token)
}

pub fn unblock_context(context_lock: &Arc<ContextLock>, token: &mut LockToken<'_, L3>) -> bool {
    let cpu_id = {
        let mut guard = context_lock.write(token.token());
        if !guard.unblock_no_ipi() {
            let guard_runnable = guard.status.is_runnable();
            let guard_cpu_id = guard.cpu_id;
            if guard_runnable {
                // already set to runnable externally
                drop(guard);
                wakeup_context(context_lock, guard_cpu_id, token);
            }
            return false;
        }
        guard.cpu_id
    };

    wakeup_context(context_lock, cpu_id, token);

    true
}

/// The relative performance of a CPU (1024 for the fastest kind). On
/// big.LITTLE parts (RK3399: four Cortex-A53 and two Cortex-A72) the little
/// cores are about half as fast.
pub fn cpu_capacity(percpu: &PercpuBlock) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        let midr = percpu
            .misc_arch_info
            .midr
            .load(core::sync::atomic::Ordering::Relaxed);
        // Arm in-order cores: Cortex-A53, A35, A55, A510, A520.
        if midr >> 24 == 0x41 && matches!((midr >> 4) & 0xfff, 0xd03 | 0xd04 | 0xd05 | 0xd46 | 0xd80)
        {
            return 512;
        }
    }
    let _ = percpu;
    1024
}

/// The CPU a waking context goes to: where it ran last (its caches), unless
/// that is a slower core while a faster one it may run on is idle. Contexts
/// otherwise stayed where they started: with work stealing taking only
/// queued contexts, a busy process kept a little core while the big ones
/// idled (CPython ran two to three times slower than it could).
///
/// A CPU outside the affinity is never returned (unless no CPU in it is
/// online): its scheduler skips the context, which then waited there for
/// good (a thread that pinned itself elsewhere never ran again).
pub(crate) fn wake_cpu(prev: LogicalCpuId, affinity: &LogicalCpuSet) -> LogicalCpuId {
    let prev_allowed = affinity.contains(prev);
    let prev_capacity = match get_percpu_block(prev) {
        Some(block) if prev_allowed => cpu_capacity(block),
        _ => 0,
    };
    let mut best = prev;
    let mut best_capacity = prev_capacity;
    // Without prev: the first allowed CPU, unless an idle one is found.
    let mut fallback = None;
    for block in percpu::all_percpu_blocks() {
        if !affinity.contains(block.cpu_id) {
            continue;
        }
        fallback.get_or_insert(block.cpu_id);
        let capacity = cpu_capacity(block);
        if capacity <= best_capacity {
            continue;
        }
        // Not its queue length: blocked contexts stay queued until that
        // CPU's scheduler walks past them, so an idle CPU rarely has 0.
        if block.stats.get_state() as u8 == CpuState::Idle as u8 {
            best = block.cpu_id;
            best_capacity = capacity;
        }
    }
    if best == prev && !prev_allowed {
        return fallback.unwrap_or(prev);
    }
    best
}

pub fn wakeup_context(
    context_lock: &Arc<ContextLock>,
    cpu_id: Option<LogicalCpuId>,
    token: &mut LockToken<'_, L3>,
) {
    let weak = WeakContextRef(Arc::downgrade(context_lock));
    let curr_cpu = crate::cpu_id();

    let mut target_cpu = cpu_id.unwrap_or(curr_cpu);
    // The context may be locked by the caller: then it wakes where it was.
    if let Some(guard) = context_lock.try_read(token.token()) {
        target_cpu = wake_cpu(target_cpu, &guard.sched_affinity);
    }

    if target_cpu != curr_cpu
        && let Some(percpu) = get_percpu_block(target_cpu)
    {
        // non-local wakeup
        percpu
            .switch_internals
            .ipi_context_wakeup_list
            .lock(token.token())
            .push(weak);
        ipi(IpiKind::Wakeup, IpiTarget::Other);
        return;
    }

    // local wakeup
    PercpuBlock::current()
        .switch_internals
        .local_wakeup_list
        .borrow_mut()
        .push(weak);
}

pub fn init(token: &mut CleanLockToken, kstack: Kstack) {
    let owner = None; // kmain not owned by any fd
    let mut context = Context::new(owner, kstack).expect("failed to create kmain context");
    context.sched_affinity = LogicalCpuSet::empty();
    context.sched_affinity.atomic_set(crate::cpu_id());

    context.name.clear();
    context.name.push_str("[kmain]");

    #[cfg(feature = "profiling")]
    {
        crate::profiling::DBG_ID_MAP
            .write(token.token())
            .insert(context.debug_id, context.name);
    }

    // On AArch64 TTBR0 still holds the bootloader's table here, which
    // identity-maps physical memory with global entries. Contexts without an
    // address space must map nothing at user addresses, and those entries
    // must not outlive the switch to a user table (with ASIDs, switches no
    // longer empty the TLB). Secondary CPUs install this table too.
    #[cfg(target_arch = "aarch64")]
    let empty = {
        let frame = crate::memory::allocate_frame(true).expect("no frame for the empty user table");
        unsafe { RmmA::set_table(TableKind::User, frame.base()) };
        frame.base()
    };
    #[cfg(not(target_arch = "aarch64"))]
    let empty = RmmA::table(TableKind::User);
    self::arch::EMPTY_CR3.call_once(|| empty);

    context.status = Status::Runnable;
    context.running = true;
    context.cpu_id = Some(crate::cpu_id());

    let context_lock = Arc::new(ContextLock::new(context));

    let context_ref = ContextRef(Arc::clone(&context_lock));
    contexts_mut(token.token().downgrade()).insert(context_ref.clone());
    // Set this as current context and idle context, but don't treat it as regular context queue
    unsafe {
        let percpu = PercpuBlock::current();
        percpu
            .switch_internals
            .set_current_context(Arc::clone(&context_lock));
        percpu
            .switch_internals
            .set_sched_context(Arc::clone(&context_lock));
        percpu.switch_internals.set_idle_context(context_lock);
    }
}

// TODO: Maybe use lock tokens to forbid holding this reference across context::switch (where the
// RefCell's borrow_mut will fail if the reference is kept?)? If so, maybe even avoid `RefCell`
// entirely, if it can be done sufficiently rigorously and without breaking soundness?
pub fn current() -> Ref<'static, Arc<ContextLock>> {
    PercpuBlock::current().switch_internals.current_context()
}

pub fn try_current() -> Ref<'static, Option<Arc<ContextLock>>> {
    PercpuBlock::current()
        .switch_internals
        .current_context_raw()
}
pub fn is_current(context: &Arc<ContextLock>) -> bool {
    PercpuBlock::current()
        .switch_internals
        .current_context_raw()
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, context))
}

#[derive(Clone)]
pub struct ContextRef(pub Arc<ContextLock>);
impl Deref for ContextRef {
    type Target = Arc<ContextLock>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Ord for ContextRef {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        Ord::cmp(&Arc::as_ptr(&self.0), &Arc::as_ptr(&other.0))
    }
}
impl PartialOrd for ContextRef {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(Ord::cmp(self, other))
    }
}
impl PartialEq for ContextRef {
    fn eq(&self, other: &Self) -> bool {
        Ord::cmp(self, other) == core::cmp::Ordering::Equal
    }
}
impl Eq for ContextRef {}

#[derive(Clone)]
pub struct WeakContextRef(pub Weak<ContextLock>);
impl WeakContextRef {
    pub fn upgrade(&self) -> Option<Arc<ContextLock>> {
        self.0.upgrade()
    }
}

impl Ord for WeakContextRef {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        Ord::cmp(&Weak::as_ptr(&self.0), &Weak::as_ptr(&other.0))
    }
}
impl PartialOrd for WeakContextRef {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(Ord::cmp(self, other))
    }
}
impl PartialEq for WeakContextRef {
    fn eq(&self, other: &Self) -> bool {
        Ord::cmp(self, other) == core::cmp::Ordering::Equal
    }
}
impl Eq for WeakContextRef {}
impl core::fmt::Debug for WeakContextRef {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:p}", Weak::as_ptr(&self.0))
    }
}

/// Spawn a context from a function.
pub fn spawn(
    userspace_allowed: bool,
    owner_proc_id: Option<NonZeroUsize>,
    func: extern "C" fn(),
    token: &mut CleanLockToken,
) -> Result<Arc<ContextLock>> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let cpu_id = percpu::PercpuBlock::current()
        .misc_arch_info
        .apic_id_opt
        .get()
        .map(|e| e.get());

    #[cfg(all(not(target_arch = "x86"), not(target_arch = "x86_64")))]
    let cpu_id = None;

    let stack = Kstack::new(cpu_id)?;

    let mut context = Context::new(owner_proc_id, stack)?;

    let _ = context.set_addr_space(Some(AddrSpaceWrapper::new()?), token.downgrade());
    context
        .arch
        .setup_initial_call(&context.kstack, func, userspace_allowed);

    context.userspace = userspace_allowed;
    context.queue_key = Some(ContextQueueKey {
        vd: context.vd,
        rem_slice: Reverse(context.rem_slice),
        ctxt_id: context.debug_id,
        cpu: ContextQueueKey::NO_CPU,
    });

    let context_lock = Arc::new(ContextLock::new(context));
    let context_ref = ContextRef(Arc::clone(&context_lock));
    contexts_mut(token.downgrade()).insert(context_ref);

    Ok(context_lock)
}

/// A guard that disables preemption for a context while it is alive.
///
/// This guard is used to ensure that a sequence of operations is atomic with respect to preemption.
/// It automatically re-enables preemption when dropped.
///
/// Because the guard must hold a mutable reference to the `CleanLockToken` to re-enable preemption
/// in `Drop`, it consumes the token. The `token()` method allows re-borrowing the token for use
/// within the guard's scope.
pub struct PreemptGuardL1<'a> {
    context: &'a ContextLock,
    token: &'a mut LockToken<'a, L1>,
}

impl<'a> PreemptGuardL1<'a> {
    pub fn new(context: &'a ContextLock, token: &'a mut LockToken<'a, L1>) -> PreemptGuardL1<'a> {
        context.write(token.token()).preempt_locks += 1;
        PreemptGuardL1 { context, token }
    }

    /// Get a mutable reference to the underlying `LockToken<L1>`.
    pub fn token(&mut self) -> &mut LockToken<'a, L1> {
        self.token
    }
}

impl Drop for PreemptGuardL1<'_> {
    fn drop(&mut self) {
        self.context.write(self.token.token()).preempt_locks -= 1;
    }
}

pub fn get_contexts_stats(token: &mut CleanLockToken) -> [usize; 6] {
    let alive = contexts(token.downgrade()).len();

    let mut running = 0;
    let mut switches = 0;
    let mut syscall_switches = 0;
    let mut idling_cpu = 0;

    for percpu in crate::percpu::all_percpu_blocks() {
        let queue = percpu.switch_internals.run_queue.lock().queue.len();
        let is_idle = percpu.stats.get_state() as u8 == CpuState::Idle as u8;

        running += queue + if !is_idle { 1 } else { 0 };

        let data = CpuStatsData::from(&percpu.stats);
        switches += data.context_switches as usize;
        syscall_switches += data.syscall_switches as usize;

        if is_idle {
            idling_cpu += 1;
        }
    }

    let blocked = alive.saturating_sub(running);

    [
        alive,
        running,
        blocked,
        switches,
        syscall_switches,
        idling_cpu,
    ]
}

/// busy_panic diagnostics: print the context that last took a lock
/// exclusively, and walk its saved kernel frame-pointer chain. Reads the
/// context without locking it (the system is already deadlocked).
#[cfg(feature = "busy_panic")]
pub fn debug_dump_lock_owner(ctx: *const ContextLock) {
    if ctx.is_null() {
        println!("lock owner context: unknown");
        return;
    }
    let context = unsafe { &*(*ctx).as_mut_ptr() };
    println!(
        "lock owner context {:p}: debug_id {} pid {} name {} status {:?} running {} cpu {:?}",
        ctx,
        context.debug_id,
        context.pid,
        context.name,
        context.status,
        context.running,
        context.cpu_id
    );
    #[cfg(target_arch = "aarch64")]
    {
        let (sp, mut fp, lr) = context.arch.saved_kernel_frame();
        println!("  saved sp {:#x} fp {:#x} lr {:#x}", sp, fp, lr);
        for _ in 0..24 {
            if fp < 0xffff_8000_0000_0000 || fp % 16 != 0 {
                break;
            }
            let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
            println!("  frame fp {:#x} lr {:#x}", fp, ret);
            if next <= fp {
                break;
            }
            fp = next;
        }
    }
}
