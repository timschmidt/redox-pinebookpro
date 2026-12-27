use alloc::{sync::Arc, vec::Vec};
use core::{
    hash::{Hash, Hasher},
    sync::atomic::{AtomicUsize, Ordering},
};
use hashbrown::{hash_map::DefaultHashBuilder, HashMap};
use smallvec::SmallVec;
use syscall::{data::GlobalSchemes, EAGAIN, EINTR};

use crate::{
    context,
    scheme::{self, FileHandle, SchemeExt, SchemeId},
    sync::{
        CleanLockToken, LockToken, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, WaitQueue, L0,
        L1, L2,
    },
    syscall::{
        data::Event,
        error::{Error, Result, EBADF},
        flag::EventFlags,
        usercopy::UserSliceWo,
    },
};

int_like!(EventQueueId, AtomicEventQueueId, usize, AtomicUsize);

pub struct EventQueue {
    id: EventQueueId,
    queue: WaitQueue<Event>,
    /// Timeouts set by writing an `EVENT_TIMEOUT_ID` event, by the debug id
    /// of the context that set each: it applies to that context's next
    /// blocking read. (A single slot for the queue let threads waiting on
    /// one epoll file take each other's timeouts; one was then left blocked
    /// with none, for good. Go's runtime has several threads poll at once.)
    timeouts: Mutex<L1, Vec<(u32, usize)>>,
}

impl EventQueue {
    pub fn new(id: EventQueueId) -> EventQueue {
        EventQueue {
            id,
            queue: WaitQueue::new(),
            timeouts: Mutex::new(Vec::new()),
        }
    }

    pub fn is_currently_empty(&self, token: &mut CleanLockToken) -> bool {
        self.queue.is_currently_empty(token)
    }

    pub fn read(&self, buf: UserSliceWo, block: bool, token: &mut CleanLockToken) -> Result<usize> {
        if block {
            // timeout is one-time hit
            let me = context::current().read(token.token()).debug_id;
            let timeout = {
                let mut timeouts = self.timeouts.lock(token.token());
                timeouts
                    .iter()
                    .position(|&(id, _)| id == me)
                    .map(|i| timeouts.swap_remove(i).1)
            };
            if let Some(timeout) = timeout {
                return self.read_with_timeout(buf, timeout, token);
            }
        }

        self.queue
            .receive_into_user(buf, block, "EventQueue::read", token)
    }

    pub fn read_with_timeout(
        &self,
        buf: UserSliceWo,
        timeout: usize,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        // if zero, instant timeout
        let block = timeout > 0;
        if block {
            let mut time = crate::time::monotonic(token);
            time += timeout as u128 * 1_000_000;
            context::current().write(token.token()).wake = Some(time);
        }
        let r = self
            .queue
            .receive_into_user(buf, block, "EventQueue::read_with_timeout", token);
        match (r, block) {
            (Ok(r), _) => {
                if block {
                    context::current().write(token.token()).wake = None;
                }
                return Ok(r);
            }
            (err @ Err(Error { errno: EINTR }), true) => {
                let old_wake = context::current().write(token.token()).wake.take();
                // The scheduler clears `wake` on timeout
                if !old_wake.is_none() {
                    return err;
                }
                // proceed writing timeout
            }
            (Err(Error { errno: EAGAIN }), false) => {
                // proceed writing timeout
            }
            (err, block) => {
                // Do not leave the deadline behind: it would interrupt
                // whatever this context blocks in next.
                if block {
                    context::current().write(token.token()).wake = None;
                }
                return err;
            }
        };

        // TODO: let the scheduler write this for us?
        let event = Event {
            id: syscall::EVENT_TIMEOUT_ID,
            // TODO: it's undefined when flags is written to EVENT_TIMEOUT_ID
            flags: EventFlags::EVENT_READ,
            data: timeout,
        };

        let bytes_copied = buf.copy_common_bytes_from_slice(&event)?;
        Ok(bytes_copied)
    }

    pub fn write(&self, events: &[Event], token: &mut CleanLockToken) -> Result<usize> {
        for event in events {
            if event.id == syscall::EVENT_TIMEOUT_ID {
                let me = context::current().read(token.token()).debug_id;
                let mut timeouts = self.timeouts.lock(token.token());
                timeouts.retain(|&(id, _)| id != me);
                if !event.flags.is_empty() {
                    timeouts.push((me, event.data));
                }

                continue;
            }
            let file = {
                let context_ref = context::current();
                let mut context = context_ref.read(token.token());
                let (context, mut token) = context.token_split();
                context
                    .get_file(FileHandle::new(event.id), &mut token)
                    .ok_or(Error::new(EBADF))?
            };

            let (scheme, number) = {
                let description = file.description.read(token.token());
                // TODO: possibly slower than needed
                (
                    description.scheme_ref.upgrade()?.scheme_id(),
                    description.number,
                )
            };

            if scheme == GlobalSchemes::Event.scheme_id() && number == self.id.into() {
                // Do not allow recursively registering the same event queue
                //TODO: should we also disallow event queues that contain this event queue?
                return Err(Error::new(EBADF));
            }

            register(
                RegKey { scheme, number },
                QueueKey {
                    queue: self.id,
                    id: event.id,
                    data: event.data,
                },
                event.flags,
                token,
            );

            // Unregistered: what was queued for it is no longer wanted.
            // Registering a pipe again (relibc does it to emulate
            // level-triggered epoll) reports its current state below, so an
            // event still queued from before is stale: a pipe written twice,
            // then drained by one read, would otherwise be reported readable
            // while empty (CPython's forkserver read its SIGCHLD pipe on that
            // and died of EAGAIN). Drop it before asking, so that an event
            // raised meanwhile is not lost. Other schemes' fevent may report
            // less than their true state, so their events are kept.
            if event.flags.is_empty() || scheme == GlobalSchemes::Pipe.scheme_id() {
                self.queue.retain(|queued| queued.id != event.id, token);
            }

            // Tell the scheme the flags it now has to report, and report the
            // current state to this registration only: other queues watching
            // the same file already have their own.
            let flags = sync(RegKey { scheme, number }, token)?;
            let always_deliver = EventFlags::EVENT_HUP | EventFlags::EVENT_ERR;
            let common_flags = flags & (event.flags | always_deliver);
            if !event.flags.is_empty() && !common_flags.is_empty() {
                self.queue.send_or_merge_locked(
                    Event {
                        id: event.id,
                        flags: common_flags,
                        data: event.data,
                    },
                    merge_event,
                    token.token().downgrade(),
                );
                // Queues that watch this queue.
                trigger(
                    GlobalSchemes::Event.scheme_id(),
                    self.id.into(),
                    EventFlags::EVENT_READ,
                    token,
                );
            }
        }

        Ok(events.len())
    }

    pub fn into_drop(self, token: LockToken<'_, L1>) {
        self.queue.condition.into_drop_locked(token);
    }
}

pub type EventQueueList = HashMap<EventQueueId, Arc<EventQueue>>;

// Next queue id
static NEXT_QUEUE_ID: AtomicUsize = AtomicUsize::new(0);

/// Get next queue id
pub fn next_queue_id() -> EventQueueId {
    EventQueueId::from(NEXT_QUEUE_ID.fetch_add(1, Ordering::SeqCst))
}

// Current event queues
static QUEUES: RwLock<L2, EventQueueList> =
    RwLock::new(EventQueueList::with_hasher(DefaultHashBuilder::new()));

/// Get the event queues list, const
pub fn queues(token: LockToken<'_, L0>) -> RwLockReadGuard<'_, L2, EventQueueList> {
    QUEUES.read(token)
}

/// Get the event queues list, mutable
pub fn queues_mut(token: LockToken<'_, L0>) -> RwLockWriteGuard<'_, L2, EventQueueList> {
    QUEUES.write(token)
}

#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegKey {
    pub scheme: SchemeId,
    pub number: usize,
}

#[derive(Clone, Debug, PartialOrd, Ord)]
pub struct QueueKey {
    pub queue: EventQueueId,
    pub id: usize,
    pub data: usize,
}

impl PartialEq for QueueKey {
    fn eq(&self, other: &Self) -> bool {
        self.queue == other.queue && self.id == other.id
    }
}

impl Eq for QueueKey {}

impl Hash for QueueKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.queue.hash(state);
        self.id.hash(state);
    }
}

type Registry = HashMap<RegKey, HashMap<QueueKey, EventFlags>>;

static REGISTRY: RwLock<L2, Registry> =
    RwLock::new(HashMap::with_hasher(DefaultHashBuilder::new()));

pub fn register(
    reg_key: RegKey,
    queue_key: QueueKey,
    flags: EventFlags,
    token: &mut CleanLockToken,
) {
    let mut registry = REGISTRY.write(token.token());

    let entry = registry.entry(reg_key).or_default();

    // QueueKey equality ignores `data`, and HashMap::insert keeps the key
    // it already has: remove first, so that registering again also
    // replaces the data the events carry (as epoll_ctl MOD does).
    entry.remove(&queue_key);
    if !flags.is_empty() {
        entry.insert(queue_key, flags);
    }
}

pub fn sync(reg_key: RegKey, token: &mut CleanLockToken) -> Result<EventFlags> {
    let mut flags = EventFlags::empty();

    {
        let registry = REGISTRY.read(token.token());
        if let Some(queue_list) = registry.get(&reg_key) {
            for (_queue_key, &queue_flags) in queue_list.iter() {
                flags |= queue_flags;
            }
        }
    }

    let scheme = scheme::get_scheme(token.token(), reg_key.scheme)?;

    scheme.fevent(reg_key.number, flags, token)
}

pub fn unregister_file(scheme: SchemeId, number: usize, token: &mut CleanLockToken) {
    let mut registry = REGISTRY.write(token.token());
    registry.remove(&RegKey { scheme, number });
}

pub fn get_event_stat(token: &mut CleanLockToken) -> (usize, usize) {
    let mut regc = 0;
    let mut regl = 0;
    let registry = REGISTRY.read(token.token());
    for (_, v) in registry.iter() {
        regl += v.len();
        regc += 1;
    }
    (regc, regl)
}

pub fn unregister_queue(queue: EventQueueId, token: &mut CleanLockToken) {
    let mut registry = REGISTRY.write(token.token());

    for (_, queue_list) in registry.iter_mut() {
        queue_list.retain(|queue_key, _| queue_key.queue != queue);
    }

    registry.retain(|_, queue_list| !queue_list.is_empty());
}

const MAX_EVENT: usize = 8;

/// One queued event per registration: a new event for a registration that
/// still has one queued adds its flags to it (and takes its data).
fn merge_event(queued: &mut Event, new: &Event) -> bool {
    if queued.id != new.id || queued.id == syscall::EVENT_TIMEOUT_ID {
        return false;
    }
    queued.flags |= new.flags;
    queued.data = new.data;
    true
}

#[must_use]
fn trigger_inner(
    scheme: SchemeId,
    number: usize,
    flags: EventFlags,
    todo: &mut SmallVec<[EventQueueId; MAX_EVENT]>,
    offset: &mut usize,
    mut token: LockToken<'_, L1>,
) -> bool {
    let mut matching_keys: SmallVec<[(QueueKey, EventFlags); MAX_EVENT]> = SmallVec::new();
    let mut full = false;

    {
        let registry = REGISTRY.read(token.token());
        if let Some(queue_list) = registry.get(&RegKey { scheme, number }) {
            for (queue_key, &queue_flags) in queue_list.iter().skip(*offset) {
                let always_deliver = EventFlags::EVENT_HUP | EventFlags::EVENT_ERR;
                let common_flags = flags & (queue_flags | always_deliver);
                if !common_flags.is_empty() {
                    if matching_keys.len() == matching_keys.inline_size() {
                        full = true;
                        break;
                    }
                    matching_keys.push((queue_key.clone(), common_flags));
                }
                *offset += 1;
            }
        }
    }

    while let Some((queue_key, common_flags)) = matching_keys.pop() {
        let Some(queue) = QUEUES.read(token.token()).get(&queue_key.queue).cloned() else {
            continue;
        };

        let event = Event {
            id: queue_key.id,
            flags: common_flags,
            data: queue_key.data,
        };

        todo.push(queue_key.queue);
        queue
            .queue
            .send_or_merge_locked(event, merge_event, token.token());
        if let Some(queue) = Arc::into_inner(queue) {
            queue.into_drop(token.token());
        }
    }

    full
}

pub fn trigger(scheme: SchemeId, number: usize, flags: EventFlags, token: &mut CleanLockToken) {
    trigger_locked(scheme, number, flags, token.token().downgrade());
}

pub fn trigger_locked(
    scheme: SchemeId,
    number: usize,
    flags: EventFlags,
    mut token: LockToken<'_, L1>,
) {
    let mut todo = SmallVec::<[EventQueueId; MAX_EVENT]>::new();
    let mut done = SmallVec::<[EventQueueId; MAX_EVENT]>::new();

    // First trigger with the original file
    let mut offset = 0;
    while trigger_inner(scheme, number, flags, &mut todo, &mut offset, token.token()) {}

    // Handle triggers on queues
    while let Some(queue_id) = todo.pop() {
        if let Err(insert_idx) = done.binary_search(&queue_id) {
            done.insert(insert_idx, queue_id);
            let mut offset = 0;
            while trigger_inner(
                GlobalSchemes::Event.scheme_id(),
                queue_id.into(),
                EventFlags::EVENT_READ,
                &mut todo,
                &mut offset,
                token.token(),
            ) {}
        }
    }
}
