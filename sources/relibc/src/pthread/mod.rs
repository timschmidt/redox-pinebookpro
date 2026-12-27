//! Relibc Threads, or RLCT.

use core::{
    cell::UnsafeCell,
    ptr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use alloc::collections::BTreeMap;
#[cfg(target_os = "redox")]
use redox_rt::{
    RtTcb,
    arch::{STACK_SIZE, STACK_TOP},
};

use crate::{
    error::Errno,
    header::{errno::*, pthread as header, sched::sched_param, sys_mman},
    ld_so::tcb::Tcb,
    platform::{
        Pal, Sys,
        types::{c_int, c_void, clockid_t, pthread_t},
    },
};

use crate::sync::{Mutex, waitval::Waitval};

/// Called only by the main thread, as part of relibc_start.
pub unsafe fn init() {
    //TODO: what is the best way to get these values?
    #[cfg(target_os = "redox")]
    let (stack_base, stack_size) = ((STACK_TOP - STACK_SIZE) as *mut c_void, STACK_SIZE);
    #[cfg(target_os = "linux")]
    let (stack_base, stack_size) = (ptr::null_mut(), 0);

    let thread = Pthread {
        waitval: Waitval::new(),
        has_enabled_cancelation: AtomicBool::new(true),
        has_queued_cancelation: AtomicBool::new(false),
        has_async_cancelation: AtomicBool::new(false),
        in_cancel_point: AtomicUsize::new(0),
        flags: PthreadFlags::empty().bits().into(),

        //index: FIRST_THREAD_IDX,

        // TODO: set these values on Linux as well
        stack_base,
        stack_size,

        tcb_selfref: UnsafeCell::new(core::ptr::null_mut()),

        os_tid: UnsafeCell::new(Sys::current_os_tid()),
    };

    let current_tcb = unsafe { Tcb::current() }.expect("no TCB present for main thread");
    current_tcb.pthread = thread;
    unsafe {
        current_tcb.pthread.tcb_selfref.get().write(current_tcb);
    }

    // pthread_cancel signals the thread; this decides whether it goes.
    let action = crate::header::signal::sigaction {
        sa_handler: Some(cancel_sighandler),
        sa_flags: crate::header::signal::SA_RESTART as c_int,
        sa_restorer: None,
        sa_mask: 0,
    };
    let _ = <Sys as crate::platform::PalSignal>::sigaction(
        SIGRT_RLCT_CANCEL as c_int,
        Some(&action),
        None,
    );
}

//static NEXT_INDEX: AtomicU32 = AtomicU32::new(FIRST_THREAD_IDX + 1);
//const FIRST_THREAD_IDX: usize = 1;

pub unsafe fn terminate_from_main_thread() {
    // Only flagged: exit ends them, and acting on it now would run their
    // cleanup while this thread tears the process down.
    for tcb in OS_TID_TO_PTHREAD.lock().values() {
        unsafe { &(*tcb.0).pthread }
            .has_queued_cancelation
            .store(true, Ordering::Release);
    }
}

bitflags::bitflags! {
    pub struct PthreadFlags: usize {
        const DETACHED = 1;
        /// Set by the exiting thread before it posts its return value.
        const EXITED = 2;
    }
}

#[derive(Debug)]
pub struct Pthread {
    pub(crate) waitval: Waitval<Retval>,
    pub(crate) has_queued_cancelation: AtomicBool,
    pub(crate) has_enabled_cancelation: AtomicBool,
    pub(crate) has_async_cancelation: AtomicBool,
    /// Nonzero while the thread is in a cancellation point (a blocking
    /// call cancellation may end; see `CancelPoint`).
    pub(crate) in_cancel_point: AtomicUsize,
    pub(crate) flags: AtomicUsize,

    pub(crate) stack_base: *mut c_void,
    pub(crate) stack_size: usize,

    pub(crate) tcb_selfref: UnsafeCell<*mut Tcb>,

    pub os_tid: UnsafeCell<OsTid>,
}

#[derive(Clone, Copy, Debug, Default, Ord, Eq, PartialOrd, PartialEq)]
pub struct OsTid {
    #[cfg(target_os = "redox")]
    pub thread_fd: usize,
    #[cfg(target_os = "linux")]
    pub thread_id: usize,
}

unsafe impl Send for Pthread {}
unsafe impl Sync for Pthread {}

#[derive(Clone, Copy, Debug)]
pub struct Retval(pub *mut c_void);

struct MmapGuard {
    page_start: *mut c_void,
    mmap_size: usize,
}
impl Drop for MmapGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = Sys::munmap(self.page_start, self.mmap_size);
        }
    }
}

pub(crate) unsafe fn create(
    attrs: Option<&header::RlctAttr>,
    start_routine: extern "C" fn(arg: *mut c_void) -> *mut c_void,
    arg: *mut c_void,
) -> Result<pthread_t, Errno> {
    let attrs = attrs.cloned().unwrap_or_default();

    #[cfg(not(target_os = "redox"))]
    let current_sigmask = 0_u64;
    #[cfg(target_os = "redox")]
    let current_sigmask =
        redox_rt::signal::get_sigmask().expect("failed to obtain sigprocmask for caller");

    // Create a locked mutex, unlocked by the thread after it has started.
    let synchronization_mutex = unsafe { Mutex::locked(current_sigmask) };
    let synchronization_mutex = &synchronization_mutex;

    let stack_size = attrs.stacksize.next_multiple_of(Sys::getpagesize());

    let stack_base = if attrs.stack != 0 {
        attrs.stack as *mut c_void
    } else {
        let ret = unsafe {
            sys_mman::mmap(
                core::ptr::null_mut(),
                stack_size,
                sys_mman::PROT_READ | sys_mman::PROT_WRITE,
                sys_mman::MAP_PRIVATE | sys_mman::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ret as isize == -1 {
            // "Insufficient resources"
            return Err(Errno(EAGAIN));
        }
        ret
    };

    let mut flags = PthreadFlags::empty();
    match i32::from(attrs.detachstate) {
        header::PTHREAD_CREATE_DETACHED => flags |= PthreadFlags::DETACHED,
        header::PTHREAD_CREATE_JOINABLE => (),

        other => unreachable!("unknown detachstate {}", other),
    }

    let stack_raii = MmapGuard {
        page_start: stack_base,
        mmap_size: stack_size,
    };

    let current_tcb = unsafe { Tcb::current() }.expect("no TCB!");
    let new_tcb = unsafe { Tcb::new(current_tcb.tls_len) }.map_err(|_| Errno(ENOMEM))?;
    new_tcb.pthread.flags = flags.bits().into();
    new_tcb.pthread.stack_base = stack_base;
    new_tcb.pthread.stack_size = stack_size;

    new_tcb.masters_ptr = current_tcb.masters_ptr;
    new_tcb.masters_len = current_tcb.masters_len;
    new_tcb.linker_ptr = current_tcb.linker_ptr;

    let stack_end = unsafe { stack_base.add(stack_size) };
    let mut stack = stack_end.cast::<usize>();
    {
        let mut push = |value: usize| {
            stack = unsafe { stack.sub(1) };
            unsafe { stack.write(value) };
        };

        if cfg!(target_arch = "aarch64") {
            // Aarch64 requires the stack to be 16 byte aligned after
            // the call instruction, unlike x86 which requires it to be
            // aligned before the call instruction. As such push an
            // extra word on the stack to align the stack to 16 bytes.
            push(0);
        }
        push(0);
        push(0);
        push(ptr::from_ref(synchronization_mutex) as usize);
        push(ptr::from_mut(new_tcb) as usize);

        push(arg as usize);
        push(start_routine as usize);

        push(new_thread_shim as *const () as usize);
    }

    let Ok(os_tid) = (unsafe { Sys::rlct_clone(stack, &mut new_tcb.os_specific) }) else {
        return Err(Errno(EAGAIN));
    };
    core::mem::forget(stack_raii);

    let _ = synchronization_mutex.lock();

    OS_TID_TO_PTHREAD
        .lock()
        .insert(os_tid, ForceSendSync(new_tcb));

    Ok(&raw const new_tcb.pthread as *mut _)
}

/// A shim to wrap thread entry points in logic to set up TLS, for example
unsafe extern "C" fn new_thread_shim(
    entry_point: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    arg: *mut c_void,
    tcb: *mut Tcb,
    synchronization_mutex: *const Mutex<u64>,
) -> ! {
    let tcb = unsafe { tcb.as_mut() }.expect("non-null TLS is required");

    #[cfg(not(target_os = "redox"))]
    {
        unsafe { tcb.activate() };
    }
    #[cfg(target_os = "redox")]
    {
        // `thr_fd` in `tcb` is set by [`Sys::rlct_clone`] *before* jumping to
        // the entry point of the new thread.
        unsafe {
            tcb.activate(None);
        }
        redox_rt::signal::setup_sighandler(&tcb.os_specific, false);
    }

    #[cfg(target_os = "redox")]
    let procmask = unsafe { (&*synchronization_mutex).as_ptr().read() };

    unsafe { tcb.copy_masters() }.unwrap();

    unsafe { tcb.pthread.os_tid.get().write(Sys::current_os_tid()) };

    unsafe { (&*synchronization_mutex).manual_unlock() };

    #[cfg(target_os = "redox")]
    {
        redox_rt::signal::set_sigmask(Some(procmask), None)
            .expect("failed to set procmask in child thread");
    }

    let retval = unsafe { entry_point(arg) };

    unsafe { exit_current_thread(Retval(retval)) }
}
pub unsafe fn join(thread: &Pthread) -> Result<Retval, Errno> {
    // We don't have to return EDEADLK, but unlike e.g. pthread_t lifetime checking, it's a
    // relatively easy check.
    if core::ptr::eq(
        thread,
        current_thread().expect("current thread not present"),
    ) {
        return Err(Errno(EDEADLK));
    }

    // Waitval starts locked, and is unlocked when the thread finishes.
    let retval = *thread.waitval.wait();

    // We have now awaited the thread and received its return value. POSIX states that the
    // pthread_t of this thread, will no longer be valid. In practice, we can thus deallocate the
    // thread state.

    unsafe { dealloc_thread(thread) };

    Ok(retval)
}

pub unsafe fn detach(thread: &Pthread) -> Result<(), Errno> {
    let prev = thread
        .flags
        .fetch_or(PthreadFlags::DETACHED.bits(), Ordering::AcqRel);
    // A thread that has already exited is no longer around to free itself:
    // free it here, once its return value is posted (after which it does
    // not touch its state, as for join). Rust detaches every JoinHandle it
    // drops, usually after the thread has finished; each such thread used
    // to leak its TCB and thread handle.
    if prev & PthreadFlags::EXITED.bits() != 0 && prev & PthreadFlags::DETACHED.bits() == 0 {
        thread.waitval.wait();
        unsafe { dealloc_thread(thread) };
    }
    Ok(())
}

pub fn current_thread() -> Option<&'static Pthread> {
    unsafe { Tcb::current().map(|p| &p.pthread) }
}

pub unsafe fn testcancel() {
    let this_thread = current_thread().expect("current thread not present");

    if this_thread.has_queued_cancelation.load(Ordering::Acquire)
        && this_thread.has_enabled_cancelation.load(Ordering::Acquire)
    {
        unsafe { cancel_current_thread() };
    }
}

pub unsafe fn exit_current_thread(retval: Retval) -> ! {
    // Run pthread_cleanup_push/pthread_cleanup_pop destructors.
    unsafe { header::run_destructor_stack() };

    unsafe { header::tls::run_all_destructors() };

    crate::sync::pthread_mutex::release_robust_held();

    let this = current_thread().expect("failed to obtain current thread when exiting");
    let stack_base = this.stack_base;
    // The main thread's stack (set up by exec, see init) stays mapped when
    // the main thread exits with pthread_exit, as on Linux: it also holds
    // argv and auxv, and the remaining threads may still use data on it
    // (Rust's thread::scope does). Unmapping it made them fault.
    #[cfg(target_os = "redox")]
    let stack_size = if stack_base == (STACK_TOP - STACK_SIZE) as *mut c_void {
        0
    } else {
        this.stack_size
    };
    #[cfg(not(target_os = "redox"))]
    let stack_size = this.stack_size;

    // dealloc_thread() or waitval.post() might unmaps the tcb so extract the thread_fd now
    #[cfg(target_os = "redox")]
    let status_fd = {
        let _guard = redox_rt::signal::tmp_disable_signals();
        let thread_fd = RtTcb::current().thread_fd();
        thread_fd.dup_into_upper(b"status").unwrap()
    };

    // Exiting and detaching race: whichever comes second frees the thread.
    let prev = this
        .flags
        .fetch_or(PthreadFlags::EXITED.bits(), Ordering::AcqRel);
    if prev & PthreadFlags::DETACHED.bits() != 0 {
        // When detached, the thread state no longer makes any sense, and can immediately be
        // deallocated.
        unsafe { dealloc_thread(this) };
    } else {
        // When joinable, the return value should be made available to other threads.
        unsafe { this.waitval.post(retval) };
    }

    #[cfg(target_os = "redox")]
    unsafe {
        redox_rt::thread::exit_this_thread_inner(stack_base.cast(), stack_size, status_fd)
    }
    unsafe { Sys::exit_thread(stack_base.cast(), stack_size) }
}

unsafe fn dealloc_thread(thread: &Pthread) {
    // TODO: How should this be handled on Linux?
    unsafe {
        OS_TID_TO_PTHREAD.lock().remove(&thread.os_tid.get().read());
    }
    #[cfg(target_os = "redox")]
    unsafe {
        let tcb = thread.tcb_selfref.get().read();
        if !tcb.is_null() {
            // The thread's own handle lives in its TCB, which is unmapped
            // below without running destructors: close it first. Every
            // thread used to leave it open in the process's file table (and
            // its state in procmgr), making each later thread creation and
            // fork slower until the system crawled.
            let tcb_ref: &Tcb = &*tcb;
            drop(tcb_ref.os_specific.thr_fd.get().replace(None));
            // Tcb::new maps [ABI page | TLS | TCB page] as one region: unmap
            // all of it. Only the TCB page used to be unmapped, so every
            // thread left its ABI page and TLS behind, and the growing
            // number of mappings slowed every later mmap in the process.
            let tls_len = tcb_ref.tls_len;
            let start = tcb as usize - tls_len - syscall::PAGE_SIZE;
            let len = tls_len + 2 * syscall::PAGE_SIZE;
            loop {
                match syscall::funmap(start, len) {
                    Ok(_) => break,
                    // might be not guarded by tmp_disable_signals()
                    Err(syscall::Error { errno: EINTR }) => continue,
                    Err(e) => {
                        log::warn!("Cannot dealloc_thread: {e:?}");
                        break;
                    }
                }
            }
        }
    }
}
pub const SIGRT_RLCT_CANCEL: usize = 33;
pub const SIGRT_RLCT_TIMER: usize = 34;

extern "C" fn cancel_sighandler(_: c_int) {
    let Some(this) = current_thread() else {
        return;
    };
    // Asynchronous cancellation acts anywhere, deferred cancellation only
    // in a cancellation point: the blocking call it interrupted. Otherwise
    // it waits, queued, for the next one.
    if this.has_queued_cancelation.load(Ordering::Acquire)
        && this.has_enabled_cancelation.load(Ordering::Acquire)
        && (this.has_async_cancelation.load(Ordering::Acquire)
            || this.in_cancel_point.load(Ordering::Acquire) != 0)
    {
        unsafe { cancel_current_thread() };
    }
}

/// Marks the calling thread as in a cancellation point while alive: a
/// cancellation request ends the thread now, or as it arrives.
pub struct CancelPoint(Option<&'static Pthread>);

impl CancelPoint {
    pub fn enter() -> Self {
        let this = current_thread();
        if let Some(this) = this {
            // Before the check, so that a request arriving after it finds
            // the thread in the cancellation point.
            this.in_cancel_point.fetch_add(1, Ordering::SeqCst);
            unsafe { testcancel() };
        }
        Self(this)
    }
}

impl Drop for CancelPoint {
    fn drop(&mut self) {
        if let Some(this) = self.0 {
            this.in_cancel_point.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
unsafe fn cancel_current_thread() {
    // Terminate the thread
    unsafe { exit_current_thread(Retval(header::PTHREAD_CANCELED)) };
}

pub unsafe fn cancel(thread: &Pthread) -> Result<(), Errno> {
    // TODO: What order should these atomic bools be accessed in?
    thread.has_queued_cancelation.store(true, Ordering::Release);

    // Interrupt whatever it's doing; the handler decides whether that's
    // where it ends. With cancellation disabled, enabling it does that.
    if thread.has_enabled_cancelation.load(Ordering::Acquire) {
        (unsafe { Sys::rlct_kill(thread.os_tid.get().read(), SIGRT_RLCT_CANCEL) })?;
    }

    Ok(())
}

// Every thread runs with the time-sharing policy at priority 0, as the
// process-wide sched_* functions describe; real-time policies fail with
// EPERM, as for an unprivileged Linux process.
pub fn set_sched_param(
    _thread: &Pthread,
    policy: c_int,
    param: &sched_param,
) -> Result<(), Errno> {
    use crate::header::sched::{SCHED_FIFO, SCHED_OTHER, SCHED_RR};
    match (policy, param.sched_priority) {
        (SCHED_OTHER, 0) => Ok(()),
        (SCHED_FIFO | SCHED_RR, 1..=99) => Err(Errno(EPERM)),
        _ => Err(Errno(EINVAL)),
    }
}
pub fn set_sched_priority(_thread: &Pthread, prio: c_int) -> Result<(), Errno> {
    if prio == 0 { Ok(()) } else { Err(Errno(EINVAL)) }
}
pub fn set_cancel_state(state: c_int) -> Result<c_int, Errno> {
    let this_thread = current_thread().expect("current thread not present");

    let was_cancelable = match state {
        header::PTHREAD_CANCEL_ENABLE => {
            let old = this_thread
                .has_enabled_cancelation
                .swap(true, Ordering::Release);

            // Not a cancellation point: a deferred request waits for one.
            if this_thread.has_queued_cancelation.load(Ordering::Acquire)
                && this_thread.has_async_cancelation.load(Ordering::Acquire)
            {
                unsafe {
                    cancel_current_thread();
                }
            }
            old
        }
        header::PTHREAD_CANCEL_DISABLE => this_thread
            .has_enabled_cancelation
            .swap(false, Ordering::Release),

        _ => return Err(Errno(EINVAL)),
    };

    Ok(match was_cancelable {
        true => header::PTHREAD_CANCEL_ENABLE,
        false => header::PTHREAD_CANCEL_DISABLE,
    })
}
pub fn set_cancel_type(ty: c_int) -> Result<c_int, Errno> {
    let this_thread = current_thread().expect("current thread not present");

    let new_async = match ty {
        header::PTHREAD_CANCEL_DEFERRED => false,
        header::PTHREAD_CANCEL_ASYNCHRONOUS => true,

        _ => return Err(Errno(EINVAL)),
    };

    let was_async = this_thread
        .has_async_cancelation
        .swap(new_async, Ordering::AcqRel);
    if new_async
        && this_thread.has_queued_cancelation.load(Ordering::Acquire)
        && this_thread.has_enabled_cancelation.load(Ordering::Acquire)
    {
        unsafe { cancel_current_thread() };
    }

    Ok(match was_async {
        true => header::PTHREAD_CANCEL_ASYNCHRONOUS,
        false => header::PTHREAD_CANCEL_DEFERRED,
    })
}
pub fn get_cpu_clkid(thread: &Pthread) -> Result<clockid_t, Errno> {
    // A clock of its own for each thread, as on Linux (CPython checks it
    // is not CLOCK_THREAD_CPUTIME_ID): clock_gettime reads the thread's CPU
    // time through its thread descriptor.
    #[cfg(target_os = "redox")]
    {
        let thread_fd = unsafe { (*thread.os_tid.get()).thread_fd };
        crate::platform::sys::thread_cpu_clock_id(thread_fd).ok_or(Errno(ENOENT))
    }
    #[cfg(not(target_os = "redox"))]
    match current_thread() {
        Some(cur) if ptr::eq(cur, thread) => Ok(crate::header::time::CLOCK_THREAD_CPUTIME_ID),
        _ => Err(Errno(ENOENT)),
    }
}
pub fn get_sched_param(_thread: &Pthread) -> Result<(clockid_t, sched_param), Errno> {
    Ok((
        crate::header::sched::SCHED_OTHER,
        sched_param { sched_priority: 0 },
    ))
}

// TODO: Hash map?
// TODO: RwLock to improve perf?
static OS_TID_TO_PTHREAD: Mutex<BTreeMap<OsTid, ForceSendSync<*mut Tcb>>> =
    Mutex::new(BTreeMap::new());

/// fork(): the thread table, which a child's exit() and pthread_create()
/// take, is held across the copy (other threads take it while they start
/// and end).
pub(crate) fn lock_threads_for_fork() {
    unsafe { OS_TID_TO_PTHREAD.manual_lock() };
}

/// Releases [`lock_threads_for_fork`], in the parent and in the child.
pub(crate) fn unlock_threads_after_fork() {
    unsafe { OS_TID_TO_PTHREAD.manual_unlock() };
}

#[derive(Clone, Copy)]
struct ForceSendSync<T>(T);
unsafe impl<T> Send for ForceSendSync<T> {}
unsafe impl<T> Sync for ForceSendSync<T> {}

/*pub(crate) fn current_thread_index() -> u32 {
    current_thread().expect("current thread not present").index
}*/

#[derive(Clone, Copy, Default, Debug)]
pub enum Pshared {
    #[default]
    Private,

    Shared,
}
impl Pshared {
    pub const fn from_raw(raw: c_int) -> Option<Self> {
        Some(match raw {
            header::PTHREAD_PROCESS_PRIVATE => Self::Private,
            header::PTHREAD_PROCESS_SHARED => Self::Shared,

            _ => return None,
        })
    }
    pub const fn raw(self) -> c_int {
        match self {
            Self::Private => header::PTHREAD_PROCESS_PRIVATE,
            Self::Shared => header::PTHREAD_PROCESS_SHARED,
        }
    }
}
