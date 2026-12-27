//! POSIX message queues, for relibc's mq_* functions. A queue descriptor
//! (mqd_t) is a handle on this scheme; O_NONBLOCK is its own file flag.
//!
//! - `NAME` opens a queue (O_CREAT, O_EXCL, access, mode in the low bits);
//!   `NAME/MAXMSG/MSGSIZE` gives the attributes of a queue it creates.
//! - A write of the priority (u32) and the message sends (mq_send); a read
//!   into a buffer of 4 + msg_len bytes receives the oldest message of the
//!   highest priority as its priority and text (mq_receive). Both wait,
//!   unless O_NONBLOCK (EAGAIN).
//! - dup `deadline/SEC/NSEC`: the same queue, its sends and receives ending
//!   with ETIMEDOUT at that CLOCK_REALTIME time (mq_timedsend,
//!   mq_timedreceive).
//! - dup `attr`: a read gives mq_maxmsg, mq_msgsize, mq_curmsgs (3 u64).
//! - dup `notify` registers the caller for notification (EBUSY if a process
//!   is already registered): a read of the handle waits until a message
//!   arrives on the empty queue with no receiver waiting, and gives 1 byte
//!   (or 0 bytes if the registration was removed); closing it unregisters.
//!   dup `unnotify` removes the caller's registration (mq_notify(NULL)).
//! - unlink of `NAME` removes the name; the queue lives while it is open.

use std::collections::{BTreeMap, VecDeque};
use std::convert::TryFrom;
use std::fs::File;
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Error, Result, TimeSpec};

use crate::sysvipc::{parse, read_out, words_to_bytes, Perm, AT_REMOVEDIR};

/// Priorities are below this (Linux's MQ_PRIO_MAX).
const MQ_PRIO_MAX: u32 = 32768;
/// Attributes of a queue created without them (Linux's defaults).
const DEFAULT_MAXMSG: usize = 10;
const DEFAULT_MSGSIZE: usize = 8192;
/// The most messages, and the longest message, a queue may have.
const MAXMSG_MAX: usize = 65536;
const MSGSIZE_MAX: usize = 1 << 20;
/// What a queue may hold in all (its daemon's memory).
const QUEUE_BYTES_MAX: usize = 64 << 20;

struct Queue {
    name: Option<String>,
    perm: Perm,
    maxmsg: usize,
    msgsize: usize,
    /// By priority, each oldest first.
    messages: BTreeMap<u32, VecDeque<Vec<u8>>>,
    count: usize,
    /// The registered notify handle and its process.
    registration: Option<(usize, usize)>,
    /// A message arrived on the empty queue: notify, unless a receiver
    /// that was waiting takes it.
    notify_pending: bool,
}

enum Handle {
    SchemeRoot,
    /// A descriptor (and, with a deadline, one for a timed operation).
    Queue {
        qid: u64,
        read: bool,
        write: bool,
        deadline: Option<(i64, i64)>,
        waiting: bool,
    },
    Attr(u64),
    Notify { qid: u64, fired: bool },
}

impl Handle {
    fn qid(&self) -> Option<u64> {
        match *self {
            Handle::SchemeRoot => None,
            Handle::Queue { qid, .. } | Handle::Attr(qid) | Handle::Notify { qid, .. } => Some(qid),
        }
    }
}

pub struct MqueueScheme {
    queues: BTreeMap<u64, Queue>,
    names: BTreeMap<String, u64>,
    next_qid: u64,
    handles: HandleMap<Handle>,
    timer: File,
    armed: Option<(i64, i64)>,
}

fn realtime() -> (i64, i64) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64, i64::from(d.subsec_nanos()))
}

impl MqueueScheme {
    /// `timer` is a CLOCK_MONOTONIC handle of the time scheme, armed for
    /// the earliest deadline of a waiting timed operation.
    pub fn new(timer: File) -> Self {
        Self {
            queues: BTreeMap::new(),
            names: BTreeMap::new(),
            next_qid: 1,
            handles: HandleMap::new(),
            timer,
            armed: None,
        }
    }

    fn queue(&mut self, qid: u64) -> Result<&mut Queue> {
        self.queues.get_mut(&qid).ok_or(Error::new(EBADF))
    }

    fn queue_handle(&self, id: usize) -> Result<u64> {
        match *self.handles.get(id)? {
            Handle::Queue { qid, .. } => Ok(qid),
            _ => Err(Error::new(EBADF)),
        }
    }

    /// What must wait does, for handle `id`: EAGAIN without blocking,
    /// ETIMEDOUT past its deadline, else EWOULDBLOCK (to wait).
    fn wait(&mut self, id: usize, fcntl_flags: u32) -> Error {
        if fcntl_flags as usize & syscall::O_NONBLOCK != 0 {
            return Error::new(EAGAIN);
        }
        if let Ok(Handle::Queue {
            deadline, waiting, ..
        }) = self.handles.get_mut(id)
        {
            if deadline.is_some_and(|d| realtime() >= d) {
                *waiting = false;
                return Error::new(ETIMEDOUT);
            }
            *waiting = true;
        }
        Error::new(EWOULDBLOCK)
    }

    fn done_waiting(&mut self, id: usize) {
        if let Ok(Handle::Queue { waiting, .. }) = self.handles.get_mut(id) {
            *waiting = false;
        }
    }

    fn drop_if_unused(&mut self, qid: u64) {
        let unused = self.queues.get(&qid).is_some_and(|q| q.name.is_none())
            && !self.handles.iter().any(|(_, h)| h.qid() == Some(qid));
        if unused {
            self.queues.remove(&qid);
        }
    }

    /// The timer went off: it is armed again by the next settle.
    pub fn timer_fired(&mut self) {
        let mut now = TimeSpec::default();
        let _ = self.timer.read(&mut now);
        self.armed = None;
    }

    /// After waiting requests were tried again: sends notifications that
    /// no receiver took the message of, and arms the timer for the next
    /// deadline. True if a notify handle can now be read.
    pub fn settle(&mut self) -> bool {
        let mut fired = Vec::new();
        for q in self.queues.values_mut() {
            if std::mem::take(&mut q.notify_pending) && q.count > 0 {
                if let Some((handle, _)) = q.registration.take() {
                    fired.push(handle);
                }
            }
        }
        for handle in &fired {
            if let Ok(Handle::Notify { fired, .. }) = self.handles.get_mut(*handle) {
                *fired = true;
            }
        }

        let next = self
            .handles
            .iter()
            .filter_map(|(_, h)| match *h {
                Handle::Queue {
                    deadline: Some(d),
                    waiting: true,
                    ..
                } => Some(d),
                _ => None,
            })
            .min();
        if next.is_some() && next != self.armed {
            let (sec, nsec) = next.unwrap();
            // The time scheme's timer is monotonic: the same distance away.
            let (now_sec, now_nsec) = realtime();
            let left = (sec - now_sec) as i128 * 1_000_000_000 + (nsec - now_nsec) as i128;
            let mut now = TimeSpec::default();
            let _ = self.timer.read(&mut now);
            let mono = now.tv_sec as i128 * 1_000_000_000
                + now.tv_nsec as i128
                + left.max(0)
                + 1;
            let time = TimeSpec {
                tv_sec: (mono / 1_000_000_000) as i64,
                tv_nsec: (mono % 1_000_000_000) as i32,
            };
            let _ = self.timer.write(&time);
            self.armed = next;
        } else if next.is_none() {
            self.armed = None;
        }
        !fired.is_empty()
    }
}

impl SchemeSync for MqueueScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.handles.insert(Handle::SchemeRoot))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }
        let mut parts = path.trim_matches('/').split('/');
        let name = parts.next().filter(|n| !n.is_empty()).ok_or(Error::new(EINVAL))?;
        if name.len() > 255 {
            return Err(Error::new(ENAMETOOLONG));
        }
        let attrs = match parts.next() {
            None => None,
            Some(maxmsg) => Some((parse::<usize>(Some(maxmsg))?, parse::<usize>(parts.next())?)),
        };
        if parts.next().is_some() {
            return Err(Error::new(EINVAL));
        }
        let access = flags & syscall::O_ACCMODE;
        let read = access == syscall::O_RDONLY || access == syscall::O_RDWR;
        let write = access == syscall::O_WRONLY || access == syscall::O_RDWR;

        let qid = match self.names.get(name) {
            Some(_) if flags & syscall::O_CREAT != 0 && flags & syscall::O_EXCL != 0 => {
                return Err(Error::new(EEXIST));
            }
            Some(&qid) => {
                let requested = if read { 0o400 } else { 0 } | if write { 0o200 } else { 0 };
                if !self.queues[&qid].perm.permits(ctx, requested) {
                    return Err(Error::new(EACCES));
                }
                qid
            }
            None if flags & syscall::O_CREAT == 0 => return Err(Error::new(ENOENT)),
            None => {
                let (maxmsg, msgsize) = attrs.unwrap_or((DEFAULT_MAXMSG, DEFAULT_MSGSIZE));
                if maxmsg == 0
                    || msgsize == 0
                    || maxmsg > MAXMSG_MAX
                    || msgsize > MSGSIZE_MAX
                    || maxmsg.saturating_mul(msgsize) > QUEUE_BYTES_MAX
                {
                    return Err(Error::new(EINVAL));
                }
                let qid = self.next_qid;
                self.next_qid += 1;
                self.queues.insert(
                    qid,
                    Queue {
                        name: Some(name.to_string()),
                        perm: Perm::new(0, flags & 0o777, ctx),
                        maxmsg,
                        msgsize,
                        messages: BTreeMap::new(),
                        count: 0,
                        registration: None,
                        notify_pending: false,
                    },
                );
                self.names.insert(name.to_string(), qid);
                qid
            }
        };
        Ok(OpenResult::ThisScheme {
            number: self.handles.insert(Handle::Queue {
                qid,
                read,
                write,
                deadline: None,
                waiting: false,
            }),
            flags: NewFdFlags::empty(),
        })
    }

    fn dup(&mut self, old_id: usize, buf: &[u8], ctx: &CallerCtx) -> Result<OpenResult> {
        let Handle::Queue {
            qid, read, write, ..
        } = *self.handles.get(old_id)?
        else {
            return Err(Error::new(EBADF));
        };
        let what = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
        let mut parts = what.split('/');
        let handle = match parts.next() {
            Some("deadline") => {
                let sec = parse(parts.next())?;
                let nsec: i64 = parse(parts.next())?;
                if !(0..1_000_000_000).contains(&nsec) {
                    return Err(Error::new(EINVAL));
                }
                Handle::Queue {
                    qid,
                    read,
                    write,
                    deadline: Some((sec, nsec)),
                    waiting: false,
                }
            }
            Some("attr") => Handle::Attr(qid),
            Some("notify") => {
                if self.queue(qid)?.registration.is_some() {
                    return Err(Error::new(EBUSY));
                }
                let number = self.handles.insert(Handle::Notify { qid, fired: false });
                self.queue(qid)?.registration = Some((number, ctx.pid));
                return Ok(OpenResult::ThisScheme {
                    number,
                    flags: NewFdFlags::empty(),
                });
            }
            Some("unnotify") => {
                let q = self.queue(qid)?;
                if q.registration.is_some_and(|(_, pid)| pid == ctx.pid) {
                    q.registration = None;
                }
                Handle::Attr(qid)
            }
            _ => return Err(Error::new(EINVAL)),
        };
        if parts.next().is_some() {
            return Err(Error::new(EINVAL));
        }
        Ok(OpenResult::ThisScheme {
            number: self.handles.insert(handle),
            flags: NewFdFlags::empty(),
        })
    }

    fn fcntl(&mut self, id: usize, cmd: usize, _arg: usize, _ctx: &CallerCtx) -> Result<usize> {
        // The kernel keeps the flags (O_NONBLOCK): nothing to do here.
        self.handles.get(id)?;
        match cmd {
            syscall::F_GETFL | syscall::F_SETFL | syscall::F_GETFD | syscall::F_SETFD => Ok(0),
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let name = self
            .handles
            .get(id)?
            .qid()
            .and_then(|qid| self.queues.get(&qid))
            .and_then(|q| q.name.clone());
        FpathWriter::with(buf, "mqueue", |w| {
            if let Some(name) = name {
                w.push_str(&name);
            }
            Ok(())
        })
    }

    fn on_close(&mut self, id: usize) {
        let Some(handle) = self.handles.remove(id) else {
            return;
        };
        if let Some(qid) = handle.qid() {
            if let Some(q) = self.queues.get_mut(&qid) {
                if q.registration.is_some_and(|(h, _)| h == id) {
                    q.registration = None;
                }
            }
            self.drop_if_unused(qid);
        }
    }

    fn unlinkat(&mut self, dirfd: usize, path: &str, flags: usize, ctx: &CallerCtx) -> Result<()> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }
        if flags & AT_REMOVEDIR == AT_REMOVEDIR {
            return Err(Error::new(ENOTDIR));
        }
        let name = path.trim_matches('/');
        let qid = *self.names.get(name).ok_or(Error::new(ENOENT))?;
        let q = self.queue(qid)?;
        if !q.perm.owned_by(ctx) {
            return Err(Error::new(EACCES));
        }
        q.name = None;
        self.names.remove(name);
        self.drop_if_unused(qid);
        Ok(())
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        _offset: u64,
        fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get(id)? {
            Handle::Attr(qid) => {
                let q = self.queue(qid)?;
                let words = [q.maxmsg as u64, q.msgsize as u64, q.count as u64];
                // Each read gives all of it (the handle has no position).
                return Ok(read_out(&words_to_bytes(&words), buf, 0));
            }
            Handle::Notify { qid, fired } => {
                if fired {
                    buf.first_mut().map(|b| *b = 1);
                    return Ok(buf.len().min(1));
                }
                let registered = self
                    .queues
                    .get(&qid)
                    .and_then(|q| q.registration)
                    .is_some_and(|(h, _)| h == id);
                return if registered {
                    Err(Error::new(EWOULDBLOCK))
                } else {
                    Ok(0)
                };
            }
            Handle::Queue { read: false, .. } => return Err(Error::new(EBADF)),
            _ => {}
        }
        let qid = self.queue_handle(id)?;
        let q = self.queue(qid)?;
        if buf.len() < 4 || buf.len() - 4 < q.msgsize {
            self.done_waiting(id);
            return Err(Error::new(EMSGSIZE));
        }
        let Some((&prio, list)) = q.messages.iter_mut().next_back() else {
            return Err(self.wait(id, fcntl_flags));
        };
        let message = list.pop_front().expect("no empty lists");
        if list.is_empty() {
            q.messages.remove(&prio);
        }
        q.count -= 1;
        buf[..4].copy_from_slice(&prio.to_ne_bytes());
        buf[4..4 + message.len()].copy_from_slice(&message);
        self.done_waiting(id);
        Ok(4 + message.len())
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        if let Handle::Queue { write: false, .. } = *self.handles.get(id)? {
            return Err(Error::new(EBADF));
        }
        let qid = self.queue_handle(id)?;
        let prio = buf
            .get(..4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_ne_bytes)
            .ok_or(Error::new(EINVAL))?;
        let message = &buf[4..];
        let q = self.queue(qid)?;
        if message.len() > q.msgsize {
            return Err(Error::new(EMSGSIZE));
        }
        if prio >= MQ_PRIO_MAX {
            return Err(Error::new(EINVAL));
        }
        if q.count >= q.maxmsg {
            return Err(self.wait(id, fcntl_flags));
        }
        if q.count == 0 && q.registration.is_some() {
            q.notify_pending = true;
        }
        q.messages.entry(prio).or_default().push_back(message.to_vec());
        q.count += 1;
        self.done_waiting(id);
        Ok(buf.len())
    }
}
