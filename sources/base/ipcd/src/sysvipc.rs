//! What the System V IPC schemes (message queues, semaphores) share: the
//! permission structure, keys and identifiers, and path parsing.

use std::collections::BTreeMap;
use std::convert::TryFrom;
use std::time::{SystemTime, UNIX_EPOCH};

use redox_scheme::CallerCtx;
use syscall::error::*;
use syscall::{Error, Result};

pub const IPC_PRIVATE: i32 = 0;
pub const IPC_CREAT: usize = 0o1000;
pub const IPC_EXCL: usize = 0o2000;
pub const IPC_NOWAIT: usize = 0o4000;
// TODO: Move to relibc
pub const AT_REMOVEDIR: usize = 0x200;

/// struct ipc_perm.
pub struct Perm {
    pub key: i32,
    pub uid: u32,
    pub gid: u32,
    pub cuid: u32,
    pub cgid: u32,
    pub mode: u32,
}

impl Perm {
    pub fn new(key: i32, flags: usize, ctx: &CallerCtx) -> Self {
        Self {
            key,
            uid: ctx.uid,
            gid: ctx.gid,
            cuid: ctx.uid,
            cgid: ctx.gid,
            mode: (flags & 0o777) as u32,
        }
    }

    /// Whether `ctx` may have the access in `requested` (bits 4 read, 2
    /// write or alter, in any of the three classes), as Linux's ipcperms.
    pub fn permits(&self, ctx: &CallerCtx, requested: u32) -> bool {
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

    /// Whether `ctx` may change or remove the object.
    pub fn owned_by(&self, ctx: &CallerCtx) -> bool {
        ctx.uid == 0 || ctx.uid == self.uid || ctx.uid == self.cuid
    }

    /// The words of IPC_STAT: key uid gid cuid cgid mode.
    pub fn words(&self) -> [u64; 6] {
        [
            self.key as u32 as u64,
            self.uid.into(),
            self.gid.into(),
            self.cuid.into(),
            self.cgid.into(),
            self.mode.into(),
        ]
    }

    /// IPC_SET of uid, gid and mode.
    pub fn set(&mut self, uid: u64, gid: u64, mode: u64) {
        self.uid = uid as u32;
        self.gid = gid as u32;
        self.mode = mode as u32 & 0o777;
    }
}

/// Identifiers by key, and the next identifier.
pub struct Ids {
    pub keys: BTreeMap<i32, i32>,
    next_id: i32,
}

/// What a get (msgget, semget) finds for a key.
pub enum Lookup {
    Existing(i32),
    Create,
}

impl Ids {
    pub fn new() -> Self {
        Self {
            keys: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// The object of `key`, or whether to create one, as `flags` say.
    pub fn lookup(&self, key: i32, flags: usize) -> Result<Lookup> {
        if key == IPC_PRIVATE {
            return Ok(Lookup::Create);
        }
        match self.keys.get(&key) {
            Some(_) if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 => {
                Err(Error::new(EEXIST))
            }
            Some(&id) => Ok(Lookup::Existing(id)),
            None if flags & IPC_CREAT == 0 => Err(Error::new(ENOENT)),
            None => Ok(Lookup::Create),
        }
    }

    /// A new identifier, for `key`. Identifiers are not reused soon: a
    /// stale one is EINVAL (or EIDRM to a waiter).
    pub fn create(&mut self, key: i32) -> i32 {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        if key != IPC_PRIVATE {
            self.keys.insert(key, id);
        }
        id
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn parse<T: std::str::FromStr>(s: Option<&str>) -> Result<T> {
    s.and_then(|s| s.parse().ok()).ok_or(Error::new(EINVAL))
}

/// The `i`th native-endian u64 of `buf`.
pub fn word(buf: &[u8], i: usize) -> Result<u64> {
    buf.get(i * 8..i * 8 + 8)
        .and_then(|b| <[u8; 8]>::try_from(b).ok())
        .map(u64::from_ne_bytes)
        .ok_or(Error::new(EINVAL))
}

/// Copies what is left of `bytes` from `offset` into `buf`.
pub fn read_out(bytes: &[u8], buf: &mut [u8], offset: u64) -> usize {
    let start = (offset as usize).min(bytes.len());
    let count = buf.len().min(bytes.len() - start);
    buf[..count].copy_from_slice(&bytes[start..start + count]);
    count
}

pub fn words_to_bytes(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_ne_bytes()).collect()
}
