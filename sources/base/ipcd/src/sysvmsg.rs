//! System V message queues, for relibc's msgget, msgsnd, msgrcv and msgctl.
//!
//! - `get/KEY/MSGFLG` looks up or creates a queue (as msgget); a read of the
//!   handle gives its identifier (i32, native endian).
//! - `ID/snd/MSGFLG`: a write of the type (i64) and the text sends a message
//!   (as msgsnd); it waits while the queue is full, unless IPC_NOWAIT.
//! - `ID/rcv/MSGTYP/MSGFLG`: a read into a buffer of 8 + msgsz bytes takes a
//!   message (as msgrcv) and gives its type and text; it waits for one.
//! - `ctl/ID`: a read gives the state (IPC_STAT, 14 u64 words: key uid gid
//!   cuid cgid mode qbytes qnum lspid lrpid stime rtime ctime cbytes); a
//!   write of 4 words (uid gid mode qbytes) changes it (IPC_SET).
//! - unlink of `ID` removes the queue (IPC_RMID); waiters get EIDRM.

use std::collections::{BTreeMap, VecDeque};

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Error, Result};

use crate::sysvipc::*;

/// The longest message (Linux's MSGMAX).
const MSGMAX: usize = 8192;
/// The default byte limit of a queue, and the most an unprivileged
/// IPC_SET may set (Linux's MSGMNB).
const MSGMNB: u64 = 16384;
const MSG_NOERROR: usize = 0o10000;
const MSG_EXCEPT: usize = 0o20000;

struct Queue {
    perm: Perm,
    messages: VecDeque<(i64, Vec<u8>)>,
    cbytes: u64,
    qbytes: u64,
    lspid: usize,
    lrpid: usize,
    stime: u64,
    rtime: u64,
    ctime: u64,
}

enum Handle {
    SchemeRoot,
    Get(i32),
    Send { id: i32, flags: usize },
    Receive { id: i32, msgtyp: i64, flags: usize },
    Ctl(i32),
}

pub struct SysvMsgScheme {
    queues: BTreeMap<i32, Queue>,
    ids: Ids,
    handles: HandleMap<Handle>,
}

impl SysvMsgScheme {
    pub fn new() -> Self {
        Self {
            queues: BTreeMap::new(),
            ids: Ids::new(),
            handles: HandleMap::new(),
        }
    }

    fn queue(&mut self, id: i32) -> Result<&mut Queue> {
        self.queues.get_mut(&id).ok_or(Error::new(EINVAL))
    }

    /// The queue a send or receive handle was opened on: gone means removed.
    fn live_queue(&mut self, id: i32) -> Result<&mut Queue> {
        self.queues.get_mut(&id).ok_or(Error::new(EIDRM))
    }

    fn msgget(&mut self, key: i32, flags: usize, ctx: &CallerCtx) -> Result<i32> {
        match self.ids.lookup(key, flags)? {
            Lookup::Existing(id) => {
                if !self.queues[&id].perm.permits(ctx, (flags & 0o777) as u32) {
                    return Err(Error::new(EACCES));
                }
                Ok(id)
            }
            Lookup::Create => {
                let id = self.ids.create(key);
                self.queues.insert(
                    id,
                    Queue {
                        perm: Perm::new(key, flags, ctx),
                        messages: VecDeque::new(),
                        cbytes: 0,
                        qbytes: MSGMNB,
                        lspid: 0,
                        lrpid: 0,
                        stime: 0,
                        rtime: 0,
                        ctime: now(),
                    },
                );
                Ok(id)
            }
        }
    }
}

/// The index of the message a msgrcv of `msgtyp` takes.
fn select(messages: &VecDeque<(i64, Vec<u8>)>, msgtyp: i64, flags: usize) -> Option<usize> {
    if msgtyp == 0 {
        return (!messages.is_empty()).then_some(0);
    }
    if msgtyp > 0 {
        let except = flags & MSG_EXCEPT != 0;
        return messages.iter().position(|&(t, _)| (t == msgtyp) != except);
    }
    // The first of the lowest type not above |msgtyp|.
    let limit = msgtyp.unsigned_abs();
    messages
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| t.unsigned_abs() <= limit)
        .min_by_key(|&(i, (t, _))| (*t, i))
        .map(|(i, _)| i)
}

impl SchemeSync for SysvMsgScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.handles.insert(Handle::SchemeRoot))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }
        let mut parts = path.trim_matches('/').split('/');
        let handle = match parts.next() {
            Some("get") => {
                let key = parse(parts.next())?;
                let flags = parse(parts.next())?;
                Handle::Get(self.msgget(key, flags, ctx)?)
            }
            Some("ctl") => {
                let id = parse(parts.next())?;
                self.queue(id)?;
                Handle::Ctl(id)
            }
            id => {
                let id = parse(id)?;
                self.queue(id)?;
                match parts.next() {
                    Some("snd") => Handle::Send {
                        id,
                        flags: parse(parts.next())?,
                    },
                    Some("rcv") => Handle::Receive {
                        id,
                        msgtyp: parse(parts.next())?,
                        flags: parse(parts.next())?,
                    },
                    _ => return Err(Error::new(EINVAL)),
                }
            }
        };
        if parts.next().is_some() {
            return Err(Error::new(EINVAL));
        }
        Ok(OpenResult::ThisScheme {
            number: self.handles.insert(handle),
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "sysvmsg", |w| {
            match *self.handles.get(id)? {
                Handle::SchemeRoot => {}
                Handle::Get(id) => w.push_str(&id.to_string()),
                Handle::Send { id, .. } => w.push_str(&format!("{id}/snd")),
                Handle::Receive { id, .. } => w.push_str(&format!("{id}/rcv")),
                Handle::Ctl(id) => w.push_str(&format!("ctl/{id}")),
            }
            Ok(())
        })
    }

    fn on_close(&mut self, id: usize) {
        self.handles.remove(id);
    }

    fn unlinkat(&mut self, dirfd: usize, path: &str, flags: usize, ctx: &CallerCtx) -> Result<()> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }
        if flags & AT_REMOVEDIR == AT_REMOVEDIR {
            return Err(Error::new(ENOTDIR));
        }
        let id = parse(Some(path.trim_matches('/')))?;
        let queue = self.queue(id)?;
        if !queue.perm.owned_by(ctx) {
            return Err(Error::new(EPERM));
        }
        let key = queue.perm.key;
        if key != IPC_PRIVATE {
            self.ids.keys.remove(&key);
        }
        self.queues.remove(&id);
        Ok(())
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get(id)? {
            Handle::Get(id) => Ok(read_out(&id.to_ne_bytes(), buf, offset)),
            Handle::Ctl(id) => {
                let q = self.queue(id)?;
                if !q.perm.permits(ctx, 0o400) {
                    return Err(Error::new(EACCES));
                }
                let mut words = q.perm.words().to_vec();
                words.extend([
                    q.qbytes,
                    q.messages.len() as u64,
                    q.lspid as u64,
                    q.lrpid as u64,
                    q.stime,
                    q.rtime,
                    q.ctime,
                    q.cbytes,
                ]);
                Ok(read_out(&words_to_bytes(&words), buf, offset))
            }
            Handle::Receive { id, msgtyp, flags } => {
                let msgsz = buf.len().checked_sub(8).ok_or(Error::new(EINVAL))?;
                let q = self.live_queue(id)?;
                if !q.perm.permits(ctx, 0o400) {
                    return Err(Error::new(EACCES));
                }
                let Some(index) = select(&q.messages, msgtyp, flags) else {
                    return Err(Error::new(if flags & IPC_NOWAIT != 0 {
                        ENOMSG
                    } else {
                        EWOULDBLOCK
                    }));
                };
                if q.messages[index].1.len() > msgsz && flags & MSG_NOERROR == 0 {
                    return Err(Error::new(E2BIG));
                }
                let (mtype, text) = q.messages.remove(index).expect("selected");
                q.cbytes -= text.len() as u64;
                q.lrpid = ctx.pid;
                q.rtime = now();
                let count = text.len().min(msgsz);
                buf[..8].copy_from_slice(&mtype.to_ne_bytes());
                buf[8..8 + count].copy_from_slice(&text[..count]);
                Ok(8 + count)
            }
            _ => Err(Error::new(EBADF)),
        }
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get(id)? {
            Handle::Ctl(id) => {
                let (uid, gid, mode, qbytes) =
                    (word(buf, 0)?, word(buf, 1)?, word(buf, 2)?, word(buf, 3)?);
                let q = self.queue(id)?;
                if !q.perm.owned_by(ctx) {
                    return Err(Error::new(EPERM));
                }
                if qbytes > q.qbytes && qbytes > MSGMNB && ctx.uid != 0 {
                    return Err(Error::new(EPERM));
                }
                q.perm.set(uid, gid, mode);
                q.qbytes = qbytes;
                q.ctime = now();
                Ok(32)
            }
            Handle::Send { id, flags } => {
                let mtype = word(buf, 0)? as i64;
                let text = &buf[8..];
                if mtype < 1 || text.len() > MSGMAX {
                    return Err(Error::new(EINVAL));
                }
                let q = self.live_queue(id)?;
                if !q.perm.permits(ctx, 0o200) {
                    return Err(Error::new(EACCES));
                }
                // Full: too many bytes, or (as Linux) too many messages.
                let len = text.len() as u64;
                if q.cbytes + len > q.qbytes || q.messages.len() as u64 + 1 > q.qbytes {
                    return Err(Error::new(if flags & IPC_NOWAIT != 0 {
                        EAGAIN
                    } else {
                        EWOULDBLOCK
                    }));
                }
                q.messages.push_back((mtype, text.to_vec()));
                q.cbytes += len;
                q.lspid = ctx.pid;
                q.stime = now();
                Ok(buf.len())
            }
            _ => Err(Error::new(EBADF)),
        }
    }
}
