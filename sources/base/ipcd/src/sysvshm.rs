//! System V shared memory: the segments and their keys, for relibc's shmget,
//! shmat, shmdt and shmctl.
//!
//! - `get/KEY/SIZE/SHMFLG` looks up or creates a segment (as shmget); a read
//!   of the handle gives its identifier (i32, native endian).
//! - `ID` attaches the segment (open read-only or read-write); the handle is
//!   mmap'd and kept until shmdt, so open handles count the attachments.
//! - `ctl/ID`: a read gives the segment's state (IPC_STAT, 13 u64 words:
//!   key uid gid cuid cgid mode segsz cpid lpid nattch atime dtime ctime);
//!   a write of 3 u64 words (uid gid mode) changes them (IPC_SET).
//! - unlink of `ID` removes the segment (IPC_RMID): its key is free at
//!   once, and it goes when the last attachment does.

use std::collections::BTreeMap;
use std::convert::TryFrom;
use std::time::{SystemTime, UNIX_EPOCH};

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::data::Stat;
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Error, MapFlags, Result};

use crate::shm::MmapGuard;

const IPC_PRIVATE: i32 = 0;
const IPC_CREAT: usize = 0o1000;
const IPC_EXCL: usize = 0o2000;
/// The largest segment (Linux allows more, but this is the memory of one
/// daemon).
const SHMMAX: usize = 1 << 30;
// TODO: Move to relibc
const AT_REMOVEDIR: usize = 0x200;

struct Segment {
    key: i32,
    removed: bool,
    buffer: MmapGuard,
    segsz: usize,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
    mode: u32,
    cpid: usize,
    lpid: usize,
    nattch: usize,
    atime: u64,
    dtime: u64,
    ctime: u64,
}

impl Segment {
    /// Whether `ctx` may have the access in `requested` (bits 4 read, 2
    /// write, in any of the three classes), as Linux's ipcperms.
    fn permits(&self, ctx: &CallerCtx, requested: u32) -> bool {
        let requested = (requested >> 6 | requested >> 3 | requested) & 0o7;
        let granted = if ctx.uid == self.uid || ctx.uid == self.cuid {
            self.mode >> 6
        } else if ctx.gid == self.gid || ctx.gid == self.cgid {
            self.mode >> 3
        } else {
            self.mode
        };
        ctx.uid == 0 || requested & !granted & 0o7 == 0
    }

    /// Whether `ctx` may change or remove the segment.
    fn owned_by(&self, ctx: &CallerCtx) -> bool {
        ctx.uid == 0 || ctx.uid == self.uid || ctx.uid == self.cuid
    }
}

enum Handle {
    SchemeRoot,
    /// The answer of a shmget: the identifier.
    Get(i32),
    Attach(i32),
    Ctl(i32),
}

pub struct SysvShmScheme {
    segments: BTreeMap<i32, Segment>,
    keys: BTreeMap<i32, i32>,
    next_id: i32,
    handles: HandleMap<Handle>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn parse<T: std::str::FromStr>(s: Option<&str>) -> Result<T> {
    s.and_then(|s| s.parse().ok()).ok_or(Error::new(EINVAL))
}

impl SysvShmScheme {
    pub fn new() -> Self {
        Self {
            segments: BTreeMap::new(),
            keys: BTreeMap::new(),
            next_id: 1,
            handles: HandleMap::new(),
        }
    }

    fn segment(&mut self, id: i32) -> Result<&mut Segment> {
        self.segments.get_mut(&id).ok_or(Error::new(EINVAL))
    }

    fn shmget(&mut self, key: i32, size: usize, shmflg: usize, ctx: &CallerCtx) -> Result<i32> {
        if key != IPC_PRIVATE {
            if let Some(&id) = self.keys.get(&key) {
                if shmflg & IPC_CREAT != 0 && shmflg & IPC_EXCL != 0 {
                    return Err(Error::new(EEXIST));
                }
                let segment = &self.segments[&id];
                if size > segment.segsz {
                    return Err(Error::new(EINVAL));
                }
                if !segment.permits(ctx, (shmflg & 0o777) as u32) {
                    return Err(Error::new(EACCES));
                }
                return Ok(id);
            }
            if shmflg & IPC_CREAT == 0 {
                return Err(Error::new(ENOENT));
            }
        }
        if size == 0 || size > SHMMAX {
            return Err(Error::new(EINVAL));
        }

        let id = self.next_id;
        // Identifiers are not reused soon: a stale one is EINVAL.
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        let mut buffer = MmapGuard::new();
        buffer.grow_to(size)?;
        let time = now();
        self.segments.insert(
            id,
            Segment {
                key,
                removed: false,
                buffer,
                segsz: size,
                uid: ctx.uid,
                gid: ctx.gid,
                cuid: ctx.uid,
                cgid: ctx.gid,
                mode: (shmflg & 0o777) as u32,
                cpid: ctx.pid,
                lpid: 0,
                nattch: 0,
                atime: 0,
                dtime: 0,
                ctime: time,
            },
        );
        if key != IPC_PRIVATE {
            self.keys.insert(key, id);
        }
        Ok(id)
    }

    fn remove_if_unused(&mut self, id: i32) {
        if self
            .segments
            .get(&id)
            .is_some_and(|segment| segment.removed && segment.nattch == 0)
        {
            self.segments.remove(&id);
        }
    }
}

impl SchemeSync for SysvShmScheme {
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
        let handle = match parts.next() {
            Some("get") => {
                let key = parse(parts.next())?;
                let size = parse(parts.next())?;
                let shmflg = parse(parts.next())?;
                Handle::Get(self.shmget(key, size, shmflg, ctx)?)
            }
            Some("ctl") => {
                let id = parse(parts.next())?;
                self.segment(id)?;
                Handle::Ctl(id)
            }
            id => {
                let id = parse(id)?;
                let write = flags & syscall::O_ACCMODE != syscall::O_RDONLY;
                let segment = self.segment(id)?;
                if segment.removed {
                    return Err(Error::new(EINVAL));
                }
                if !segment.permits(ctx, if write { 0o600 } else { 0o400 }) {
                    return Err(Error::new(EACCES));
                }
                segment.nattch += 1;
                segment.lpid = ctx.pid;
                segment.atime = now();
                Handle::Attach(id)
            }
        };
        if parts.next().is_some() {
            if let Handle::Attach(id) = handle {
                // Not an attachment after all.
                self.segment(id)?.nattch -= 1;
            }
            return Err(Error::new(EINVAL));
        }
        Ok(OpenResult::ThisScheme {
            number: self.handles.insert(handle),
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "sysvshm", |w| {
            match self.handles.get(id)? {
                Handle::SchemeRoot => {}
                Handle::Get(id) | Handle::Attach(id) => w.push_str(&id.to_string()),
                Handle::Ctl(id) => w.push_str(&format!("ctl/{id}")),
            }
            Ok(())
        })
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Attach(id)) = self.handles.remove(id) {
            if let Some(segment) = self.segments.get_mut(&id) {
                segment.nattch -= 1;
                segment.dtime = now();
            }
            self.remove_if_unused(id);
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
        let segment = self.segment(id)?;
        if !segment.owned_by(ctx) {
            return Err(Error::new(EPERM));
        }
        if !segment.removed {
            segment.removed = true;
            let key = segment.key;
            if key != IPC_PRIVATE {
                self.keys.remove(&key);
            }
        }
        self.remove_if_unused(id);
        Ok(())
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let size = match *self.handles.get(id)? {
            Handle::Attach(id) => self.segment(id)?.segsz,
            _ => 0,
        };
        *stat = Stat {
            st_mode: syscall::MODE_FILE,
            st_size: size as _,
            ..Default::default()
        };
        Ok(())
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        match *self.handles.get(id)? {
            Handle::Attach(id) => Ok(self.segment(id)?.segsz as u64),
            _ => Ok(0),
        }
    }

    fn mmap_prep(
        &mut self,
        id: usize,
        offset: u64,
        size: usize,
        _flags: MapFlags,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get(id)? {
            Handle::Attach(id) => self.segment(id)?.buffer.mmap(offset as usize, size),
            _ => Err(Error::new(EBADF)),
        }
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let bytes: Vec<u8> = match *self.handles.get(id)? {
            Handle::Get(id) => id.to_ne_bytes().to_vec(),
            Handle::Ctl(id) => {
                let s = self.segment(id)?;
                // IPC_STAT needs read permission.
                if !s.permits(ctx, 0o400) {
                    return Err(Error::new(EACCES));
                }
                [
                    s.key as u32 as u64,
                    s.uid.into(),
                    s.gid.into(),
                    s.cuid.into(),
                    s.cgid.into(),
                    s.mode.into(),
                    s.segsz as u64,
                    s.cpid as u64,
                    s.lpid as u64,
                    s.nattch as u64,
                    s.atime,
                    s.dtime,
                    s.ctime,
                ]
                .iter()
                .flat_map(|word| word.to_ne_bytes())
                .collect()
            }
            _ => return Err(Error::new(EBADF)),
        };
        let start = (offset as usize).min(bytes.len());
        let count = buf.len().min(bytes.len() - start);
        buf[..count].copy_from_slice(&bytes[start..start + count]);
        Ok(count)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let Handle::Ctl(id) = *self.handles.get(id)? else {
            return Err(Error::new(EBADF));
        };
        let word = |i: usize| -> Result<u64> {
            buf.get(i * 8..i * 8 + 8)
                .and_then(|b| <[u8; 8]>::try_from(b).ok())
                .map(u64::from_ne_bytes)
                .ok_or(Error::new(EINVAL))
        };
        let (uid, gid, mode) = (word(0)?, word(1)?, word(2)?);
        let segment = self.segment(id)?;
        if !segment.owned_by(ctx) {
            return Err(Error::new(EPERM));
        }
        segment.uid = uid as u32;
        segment.gid = gid as u32;
        segment.mode = mode as u32 & 0o777;
        segment.ctime = now();
        Ok(24)
    }
}
