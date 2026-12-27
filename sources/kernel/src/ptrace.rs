//! The backend of the "proc:" scheme. Most internal breakpoint
//! handling should go here, unless they closely depend on the design
//! of the scheme.

use crate::{
    event,
    percpu::PercpuBlock,
    scheme::SchemeExt,
    sync::{CleanLockToken, WaitCondition},
    syscall::{data::PtraceEvent, error::*, flag::*, ptrace_event},
};

use alloc::{collections::VecDeque, sync::Arc};
use core::{
    cmp,
    sync::atomic::{AtomicUsize, Ordering},
};

/// Open trace sessions: syscalls look for a session of their thread only
/// while there is one somewhere.
pub static SESSIONS: AtomicUsize = AtomicUsize::new(0);
use spin::Mutex;
use syscall::data::GlobalSchemes;

//  ____                _
// / ___|  ___  ___ ___(_) ___  _ __  ___
// \___ \ / _ \/ __/ __| |/ _ \| '_ \/ __|
//  ___) |  __/\__ \__ \ | (_) | | | \__ \
// |____/ \___||___/___/_|\___/|_| |_|___/

#[derive(Debug)]
pub struct SessionData {
    pub(crate) breakpoint: Option<Breakpoint>,
    events: VecDeque<PtraceEvent>,
    pub(crate) file_id: usize,
    /// The traced thread has exited: reads return what is queued, then 0.
    pub(crate) tracee_gone: bool,
}
impl SessionData {
    fn add_event(&mut self, event: PtraceEvent, token: &mut CleanLockToken) {
        self.events.push_back(event);

        // Notify nonblocking tracers
        if self.events.len() == 1 {
            // If the list of events was previously empty, alert now
            proc_trigger_event(self.file_id, EVENT_READ, token);
        }
    }

    /// Override the breakpoint for the specified tracee. Pass `None` to clear
    /// breakpoint.
    pub fn set_breakpoint(&mut self, flags: Option<PtraceFlags>) {
        self.breakpoint = flags.map(|flags| Breakpoint {
            reached: false,
            flags,
        });
    }

    /// Returns true if the breakpoint is reached, or if there isn't a
    /// breakpoint
    pub fn is_reached(&self) -> bool {
        self.breakpoint.as_ref().map(|b| b.reached).unwrap_or(false)
    }

    /// Used for getting the flags in fevent
    pub fn session_fevent_flags(&self) -> EventFlags {
        let mut flags = EventFlags::empty();

        if !self.events.is_empty() {
            flags |= EVENT_READ;
        }

        flags
    }

    /// Poll events, return the amount read. This drains events from the queue.
    pub fn recv_events(&mut self, out: &mut [PtraceEvent]) -> usize {
        let len = cmp::min(out.len(), self.events.len());
        for (dst, src) in out.iter_mut().zip(self.events.drain(..len)) {
            *dst = src;
        }
        len
    }
}

#[derive(Debug)]
pub struct Session {
    pub data: Mutex<SessionData>,
    pub tracee: WaitCondition,
    pub tracer: WaitCondition,
}
impl Session {
    pub fn current() -> Option<Arc<Session>> {
        PercpuBlock::current()
            .ptrace_session
            .borrow()
            .as_ref()?
            .upgrade()
    }
    pub fn new(file_id: usize) -> Arc<Session> {
        Arc::new(Session {
            data: Mutex::new(SessionData {
                breakpoint: None,
                events: VecDeque::new(),
                file_id,
                tracee_gone: false,
            }),
            tracee: WaitCondition::new(),
            tracer: WaitCondition::new(),
        })
    }
}

/// Remove the session from the list of open sessions and notify any
/// waiting processes
// TODO
pub fn close_session(session: &Session, token: &mut CleanLockToken) {
    session.tracer.notify(token);
    session.tracee.notify(token);
}

/// Wake up the tracer to make sure it catches on that the tracee is dead. This
/// is different from `close_session` in that it doesn't actually close the
/// session, and instead waits for the file handle to be closed, where the
/// session will *actually* be closed. This is partly to ensure ENOSRCH is
/// returned rather than ENODEV (which occurs when there's no session - should
/// never really happen).
pub fn close_tracee(session: &Session, token: &mut CleanLockToken) {
    session.tracer.notify(token);

    let data = session.data.lock();
    proc_trigger_event(data.file_id, EVENT_READ, token);
}

/// Trigger a notification to the event: scheme
fn proc_trigger_event(file_id: usize, flags: EventFlags, token: &mut CleanLockToken) {
    event::trigger(GlobalSchemes::Proc.scheme_id(), file_id, flags, token);
}

/// Dispatch an event to any tracer tracing `self`. This will cause
/// the tracer to wake up and poll for events. Returns Some(()) if an
/// event was sent.
pub fn send_event(event: PtraceEvent, token: &mut CleanLockToken) -> Option<()> {
    let session = current_session(token)?;
    let mut data = session.data.lock();
    let breakpoint = data.breakpoint.as_ref()?;

    if event.cause & breakpoint.flags != event.cause {
        return None;
    }

    // Add event to queue
    data.add_event(event, token);
    // Notify tracer
    session.tracer.notify(token);

    Some(())
}

//  ____                 _                _       _
// | __ ) _ __ ___  __ _| | ___ __   ___ (_)_ __ | |_ ___
// |  _ \| '__/ _ \/ _` | |/ / '_ \ / _ \| | '_ \| __/ __|
// | |_) | | |  __/ (_| |   <| |_) | (_) | | | | | |_\__ \
// |____/|_|  \___|\__,_|_|\_\ .__/ \___/|_|_| |_|\__|___/
//                           |_|

#[derive(Debug, Clone, Copy)]
pub(crate) struct Breakpoint {
    reached: bool,
    pub(crate) flags: PtraceFlags,
}

/// Wait for the tracee to stop, or return immediately if there's an unread
/// event.
///
/// Note: Don't call while holding any locks or allocated data, this will
/// switch contexts and may in fact just never terminate.
/// Waits until the session has an event to read or its thread has exited.
/// A signal to the tracer ends the wait with EINTR.
pub fn wait_event(session: &Session, token: &mut CleanLockToken) -> Result<()> {
    loop {
        let data = session.data.lock();
        if !data.events.is_empty() || data.tracee_gone {
            return Ok(());
        }
        let mut token = token.downgrade();
        if !session.tracer.wait(data, "ptrace::wait_event", &mut token) {
            return Err(Error::new(EINTR));
        }
    }
}

pub fn wait(session: Arc<Session>, token: &mut CleanLockToken) -> Result<()> {
    loop {
        // Lock the data, to make sure we're reading the final value before going
        // to sleep.
        let data = session.data.lock();
        let mut token = token.downgrade();

        // Wake up if a breakpoint is already reached or there's an unread event
        if data.breakpoint.as_ref().map(|b| b.reached).unwrap_or(false)
            || !data.events.is_empty()
            || data.tracee_gone
        {
            break;
        }

        // Go to sleep, and drop the lock on our data, which will allow other the
        // tracer to wake us up.
        if session.tracer.wait(data, "ptrace::wait", &mut token) {
            // We successfully waited, wake up!
            break;
        }
    }

    Ok(())
}

/// Notify the tracer and await green flag to continue. If the breakpoint was
/// set and reached, return the flags which the user waited for. Otherwise,
/// None.
///
/// Note: Don't call while holding any locks or allocated data, this
/// will switch contexts and may in fact just never terminate.
/// A syscall stop of the current thread (PTRACE_STOP_PRE_SYSCALL or
/// PTRACE_STOP_POST_SYSCALL in `event.cause`): when its tracer asked for
/// this kind of stop, queue the event for the tracer and sleep until the
/// tracer resumes the thread (by writing new flags to its trace handle) or
/// closes the session. A signal ends the stop as well, so that a killed
/// thread still exits.
pub fn syscall_stop(event: PtraceEvent, token: &mut CleanLockToken) -> Option<PtraceFlags> {
    stop(event, token)
}

/// The trace session of the current thread, if it has one.
fn current_session(token: &mut CleanLockToken) -> Option<Arc<Session>> {
    if SESSIONS.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let context = crate::context::current();
    let context = context.read(token.token());
    context.ptrace.as_ref().map(Arc::clone)
}

/// A stop of the current thread (the kind in `event.cause`): when its
/// tracer asked for this kind, queue the event, sleep until the tracer
/// resumes the thread, and return the flags it resumed with
/// (PTRACE_STOP_SINGLESTEP: step one instruction; PTRACE_FLAG_IGNORE: drop
/// the fault or signal that stopped it). An empty set when the tracer went
/// away or a signal ended the stop; `None` when there was no stop.
pub fn stop(event: PtraceEvent, token: &mut CleanLockToken) -> Option<PtraceFlags> {
    let session = current_session(token)?;
    {
        let mut data = session.data.lock();
        match data.breakpoint.as_mut() {
            Some(bp) if bp.flags.contains(event.cause & PTRACE_STOP_MASK) => bp.reached = true,
            _ => return None,
        }
        data.add_event(event, token);
    }
    session.tracer.notify(token);
    loop {
        let data = session.data.lock();
        if !data.is_reached() {
            return Some(data.breakpoint.map_or(PtraceFlags::empty(), |bp| bp.flags));
        }
        let mut token = token.downgrade();
        if !session.tracee.wait(data, "ptrace::stop", &mut token) {
            return Some(PtraceFlags::empty());
        }
    }
}

/// The traced thread exits: tell the tracer (a PTRACE_STOP_EXIT event when
/// it asked for it) and let its reads end.
pub fn tracee_exited(session: &Session, token: &mut CleanLockToken) {
    {
        let mut data = session.data.lock();
        data.tracee_gone = true;
        if data
            .breakpoint
            .as_ref()
            .is_some_and(|bp| bp.flags.contains(PTRACE_STOP_EXIT))
        {
            data.add_event(ptrace_event!(PTRACE_STOP_EXIT), token);
        }
    }
    close_tracee(session, token);
}

pub fn breakpoint_callback(
    match_flags: PtraceFlags,
    event: Option<PtraceEvent>,
    token: &mut CleanLockToken,
) -> Option<PtraceFlags> {
    loop {
        let percpu = PercpuBlock::current();

        // TODO: Some or all flags?
        // Only stop if the tracer have asked for this breakpoint
        if percpu.ptrace_flags.get().contains(match_flags) {
            return None;
        }

        let session = percpu.ptrace_session.borrow().as_ref()?.upgrade()?;

        let mut data = session.data.lock();
        let breakpoint = data.breakpoint?; // only go to sleep if there's a breakpoint

        // In case no tracer is waiting, make sure the next one gets the memo
        data.breakpoint
            .as_mut()
            .expect("already checked that breakpoint isn't None")
            .reached = true;

        // Add event to queue
        data.add_event(event.unwrap_or(ptrace_event!(match_flags)), token);

        // Wake up sleeping tracer
        session.tracer.notify(token);
        let mut token = token.downgrade();

        if session
            .tracee
            .wait(data, "ptrace::breakpoint_callback", &mut token)
        {
            // We successfully waited, wake up!
            break Some(breakpoint.flags);
        }
    }
}

/// Obtain the next breakpoint flags for the current process. This is used for
/// detecting whether or not the tracer decided to use sysemu mode.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn next_breakpoint() -> Option<PtraceFlags> {
    let session = Session::current()?;
    let data = session.data.lock();
    let breakpoint = data.breakpoint?;

    Some(breakpoint.flags)
}
