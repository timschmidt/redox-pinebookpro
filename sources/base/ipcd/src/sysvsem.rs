//! System V semaphores, for relibc's semget, semop and semctl.
//!
//! - `get/KEY/NSEMS/SEMFLG` looks up or creates a set (as semget); a read of
//!   the handle gives its identifier (i32, native endian).
//! - `ID`: a read gives, for each semaphore, semval, sempid, semncnt and
//!   semzcnt (4 i32: GETVAL, GETALL, GETPID, GETNCNT, GETZCNT); a write of
//!   (u32 index, i32 value) pairs sets values (SETVAL, SETALL).
//! - `ID/op`: a write of struct sembuf entries (u16 num, i16 op, i16 flg)
//!   performs them all at once (as semop); it waits until they can be,
//!   unless one that would wait has IPC_NOWAIT.
//! - `undo`: a process holds one open while it has SEM_UNDO adjustments;
//!   when the process's last one is closed (it exited), they are applied.
//! - `ctl/ID`: a read gives the state (IPC_STAT, 9 u64 words: key uid gid
//!   cuid cgid mode nsems otime ctime); a write of 3 words (uid gid mode)
//!   changes it (IPC_SET).
//! - unlink of `ID` removes the set (IPC_RMID); waiters get EIDRM.

use std::collections::BTreeMap;

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Error, Result};

use crate::sysvipc::*;

/// The most semaphores in a set (Linux's SEMMSL).
const SEMMSL: usize = 32000;
/// The most operations in one semop (Linux's SEMOPM).
const SEMOPM: usize = 500;
/// The largest semaphore value (Linux's SEMVMX).
const SEMVMX: i32 = 32767;
const SEM_UNDO: u16 = 0x1000;

#[derive(Clone, Copy, Default)]
struct Sem {
    val: i32,
    pid: usize,
}

struct Set {
    perm: Perm,
    sems: Vec<Sem>,
    otime: u64,
    ctime: u64,
}

enum Handle {
    SchemeRoot,
    Get(i32),
    Values(i32),
    /// A semop; while it waits, the semaphore it waits on and whether it
    /// waits for zero (semzcnt) rather than an increase (semncnt).
    Op { id: i32, waiting: Option<(u16, bool)> },
    Undo { pid: usize },
    Ctl(i32),
}

pub struct SysvSemScheme {
    sets: BTreeMap<i32, Set>,
    ids: Ids,
    /// SEM_UNDO adjustments by process: (set, semaphore) -> amount.
    undo: BTreeMap<usize, BTreeMap<(i32, u16), i32>>,
    handles: HandleMap<Handle>,
}

impl SysvSemScheme {
    pub fn new() -> Self {
        Self {
            sets: BTreeMap::new(),
            ids: Ids::new(),
            undo: BTreeMap::new(),
            handles: HandleMap::new(),
        }
    }

    fn set(&mut self, id: i32) -> Result<&mut Set> {
        self.sets.get_mut(&id).ok_or(Error::new(EINVAL))
    }

    fn semget(&mut self, key: i32, nsems: usize, flags: usize, ctx: &CallerCtx) -> Result<i32> {
        match self.ids.lookup(key, flags)? {
            Lookup::Existing(id) => {
                let set = &self.sets[&id];
                if nsems > set.sems.len() {
                    return Err(Error::new(EINVAL));
                }
                if !set.perm.permits(ctx, (flags & 0o777) as u32) {
                    return Err(Error::new(EACCES));
                }
                Ok(id)
            }
            Lookup::Create => {
                if nsems == 0 || nsems > SEMMSL {
                    return Err(Error::new(EINVAL));
                }
                let id = self.ids.create(key);
                self.sets.insert(
                    id,
                    Set {
                        perm: Perm::new(key, flags, ctx),
                        sems: vec![Sem::default(); nsems],
                        otime: 0,
                        ctime: now(),
                    },
                );
                Ok(id)
            }
        }
    }

    /// semncnt and semzcnt of semaphore `num` of set `id`.
    fn waiters(&self, id: i32, num: u16) -> (i32, i32) {
        let (mut ncnt, mut zcnt) = (0, 0);
        for (_, handle) in self.handles.iter() {
            if let Handle::Op {
                id: op_id,
                waiting: Some((n, zero)),
            } = *handle
            {
                if op_id == id && n == num {
                    if zero {
                        zcnt += 1;
                    } else {
                        ncnt += 1;
                    }
                }
            }
        }
        (ncnt, zcnt)
    }

    /// Performs the operations of `buf` on set `id` all at once, or none:
    /// Ok(Err(wait)) when one must wait (on that semaphore, for zero?).
    fn semop(&mut self, id: i32, buf: &[u8], ctx: &CallerCtx) -> Result<Result<(), (u16, bool)>> {
        if buf.len() % 6 != 0 {
            return Err(Error::new(EINVAL));
        }
        let ops: Vec<(u16, i16, u16)> = buf
            .chunks_exact(6)
            .map(|c| {
                (
                    u16::from_ne_bytes([c[0], c[1]]),
                    i16::from_ne_bytes([c[2], c[3]]),
                    u16::from_ne_bytes([c[4], c[5]]),
                )
            })
            .collect();
        if ops.len() > SEMOPM {
            return Err(Error::new(E2BIG));
        }
        let set = self.sets.get_mut(&id).ok_or(Error::new(EIDRM))?;
        if ops.iter().any(|&(num, _, _)| usize::from(num) >= set.sems.len()) {
            return Err(Error::new(EFBIG));
        }
        let alter = ops.iter().any(|&(_, op, _)| op != 0);
        if !set.perm.permits(ctx, if alter { 0o200 } else { 0o400 }) {
            return Err(Error::new(EACCES));
        }
        let mut vals: Vec<i32> = set.sems.iter().map(|s| s.val).collect();
        for &(num, op, flg) in &ops {
            let val = &mut vals[usize::from(num)];
            let op = i32::from(op);
            let wait = if op > 0 {
                if *val + op > SEMVMX {
                    return Err(Error::new(ERANGE));
                }
                *val += op;
                None
            } else if op < 0 {
                if *val >= -op {
                    *val += op;
                    None
                } else {
                    Some(false)
                }
            } else if *val != 0 {
                Some(true)
            } else {
                None
            };
            if let Some(zero) = wait {
                if usize::from(flg) & IPC_NOWAIT != 0 {
                    return Err(Error::new(EAGAIN));
                }
                return Ok(Err((num, zero)));
            }
        }
        // All can be done.
        for (sem, val) in set.sems.iter_mut().zip(vals) {
            sem.val = val;
        }
        for &(num, op, flg) in &ops {
            set.sems[usize::from(num)].pid = ctx.pid;
            if flg & SEM_UNDO != 0 && op != 0 {
                *self
                    .undo
                    .entry(ctx.pid)
                    .or_default()
                    .entry((id, num))
                    .or_default() -= i32::from(op);
            }
        }
        set.otime = now();
        Ok(Ok(()))
    }

    /// Applies and forgets the SEM_UNDO adjustments of process `pid`.
    fn apply_undo(&mut self, pid: usize) {
        for ((id, num), adjust) in self.undo.remove(&pid).unwrap_or_default() {
            if let Some(sem) = self
                .sets
                .get_mut(&id)
                .and_then(|set| set.sems.get_mut(usize::from(num)))
            {
                // As Linux: clamped to the range, rather than waiting.
                sem.val = (sem.val + adjust).clamp(0, SEMVMX);
                sem.pid = pid;
            }
        }
    }
}

impl SchemeSync for SysvSemScheme {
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
                let nsems = parse(parts.next())?;
                let flags = parse(parts.next())?;
                Handle::Get(self.semget(key, nsems, flags, ctx)?)
            }
            Some("ctl") => {
                let id = parse(parts.next())?;
                self.set(id)?;
                Handle::Ctl(id)
            }
            Some("undo") => Handle::Undo { pid: ctx.pid },
            id => {
                let id = parse(id)?;
                self.set(id)?;
                match parts.next() {
                    None => Handle::Values(id),
                    Some("op") => Handle::Op { id, waiting: None },
                    Some(_) => return Err(Error::new(EINVAL)),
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
        FpathWriter::with(buf, "sysvsem", |w| {
            match *self.handles.get(id)? {
                Handle::SchemeRoot => {}
                Handle::Get(id) | Handle::Values(id) => w.push_str(&id.to_string()),
                Handle::Op { id, .. } => w.push_str(&format!("{id}/op")),
                Handle::Undo { .. } => w.push_str("undo"),
                Handle::Ctl(id) => w.push_str(&format!("ctl/{id}")),
            }
            Ok(())
        })
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Undo { pid }) = self.handles.remove(id) {
            let others = self
                .handles
                .iter()
                .any(|(_, h)| matches!(*h, Handle::Undo { pid: p } if p == pid));
            if !others {
                self.apply_undo(pid);
            }
        }
    }

    fn unlinkat(&mut self, dirfd: usize, path: &str, flags: usize, ctx: &CallerCtx) -> Result<()> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }
        if flags & AT_REMOVEDIR == AT_REMOVEDIR {
            return Err(Error::new(ENOTDIR));
        }
        let id = parse(Some(path.trim_matches('/')))?;
        let set = self.set(id)?;
        if !set.perm.owned_by(ctx) {
            return Err(Error::new(EPERM));
        }
        let key = set.perm.key;
        if key != IPC_PRIVATE {
            self.ids.keys.remove(&key);
        }
        self.sets.remove(&id);
        for adjustments in self.undo.values_mut() {
            adjustments.retain(|&(set, _), _| set != id);
        }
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
        let bytes = match *self.handles.get(id)? {
            Handle::Get(id) => id.to_ne_bytes().to_vec(),
            Handle::Ctl(id) => {
                let s = self.set(id)?;
                if !s.perm.permits(ctx, 0o400) {
                    return Err(Error::new(EACCES));
                }
                let mut words = s.perm.words().to_vec();
                words.extend([s.sems.len() as u64, s.otime, s.ctime]);
                words_to_bytes(&words)
            }
            Handle::Values(id) => {
                let set = self.set(id)?;
                if !set.perm.permits(ctx, 0o400) {
                    return Err(Error::new(EACCES));
                }
                let sems = set.sems.clone();
                let mut bytes = Vec::with_capacity(sems.len() * 16);
                for (num, sem) in sems.iter().enumerate() {
                    let (ncnt, zcnt) = self.waiters(id, num as u16);
                    for v in [sem.val, sem.pid as i32, ncnt, zcnt] {
                        bytes.extend(v.to_ne_bytes());
                    }
                }
                bytes
            }
            _ => return Err(Error::new(EBADF)),
        };
        Ok(read_out(&bytes, buf, offset))
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let handle_id = id;
        match *self.handles.get(handle_id)? {
            Handle::Ctl(id) => {
                let (uid, gid, mode) = (word(buf, 0)?, word(buf, 1)?, word(buf, 2)?);
                let set = self.set(id)?;
                if !set.perm.owned_by(ctx) {
                    return Err(Error::new(EPERM));
                }
                set.perm.set(uid, gid, mode);
                set.ctime = now();
                Ok(24)
            }
            Handle::Values(id) => {
                let set = self.set(id)?;
                if !set.perm.permits(ctx, 0o200) {
                    return Err(Error::new(EACCES));
                }
                if buf.len() % 8 != 0 {
                    return Err(Error::new(EINVAL));
                }
                let values: Vec<(usize, i32)> = buf
                    .chunks_exact(8)
                    .map(|c| {
                        (
                            u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) as usize,
                            i32::from_ne_bytes([c[4], c[5], c[6], c[7]]),
                        )
                    })
                    .collect();
                if values.iter().any(|&(num, _)| num >= set.sems.len()) {
                    return Err(Error::new(EINVAL));
                }
                if values.iter().any(|&(_, val)| !(0..=SEMVMX).contains(&val)) {
                    return Err(Error::new(ERANGE));
                }
                for &(num, val) in &values {
                    set.sems[num] = Sem { val, pid: ctx.pid };
                }
                set.ctime = now();
                // Setting a value clears its adjustments in every process.
                for adjustments in self.undo.values_mut() {
                    adjustments
                        .retain(|&(s, n), _| s != id || !values.iter().any(|&(v, _)| v == n.into()));
                }
                Ok(buf.len())
            }
            Handle::Op { id, .. } => {
                let result = self.semop(id, buf, ctx);
                let waiting = match result {
                    Ok(Err(wait)) => Some(wait),
                    _ => None,
                };
                if let Ok(Handle::Op { waiting: w, .. }) = self.handles.get_mut(handle_id) {
                    *w = waiting;
                }
                match result? {
                    Ok(()) => Ok(buf.len()),
                    Err(_) => Err(Error::new(EWOULDBLOCK)),
                }
            }
            _ => Err(Error::new(EBADF)),
        }
    }
}
