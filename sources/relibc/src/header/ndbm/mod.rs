//! `ndbm.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/ndbm.h.html>.
//!
//! A database is the file `NAME.db`: a log of stores and deletions,
//! replayed into memory when it is opened, appended to as it changes and
//! rewritten without the overwritten records when it is closed (if they are
//! more than the live ones). The format: "RXDBM1\n\0", then records of a
//! byte (1 store, 2 delete), the key length and the content length (u32,
//! little endian), the key and the content.

use alloc::{boxed::Box, collections::BTreeMap, vec::Vec};
use core::{ops::Bound, ptr, slice};

use crate::{
    c_str::CStr,
    fs::File,
    header::{
        errno::{EINVAL, EPERM},
        fcntl::{O_ACCMODE, O_CLOEXEC, O_CREAT, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY},
        stdio::rename,
    },
    io::{Read, Write},
    platform::{
        self, Pal, Sys,
        types::{c_char, c_int, c_void, mode_t, size_t},
    },
};

/// dbm_store: do not replace an existing entry.
pub const DBM_INSERT: c_int = 0;
/// dbm_store: replace an existing entry.
pub const DBM_REPLACE: c_int = 1;

const MAGIC: &[u8; 8] = b"RXDBM1\n\0";
const STORE: u8 = 1;
const DELETE: u8 = 2;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/ndbm.h.html>.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct datum {
    pub dptr: *mut c_void,
    pub dsize: size_t,
}

const NONE: datum = datum {
    dptr: ptr::null_mut(),
    dsize: 0,
};

/// An open database.
pub struct DBM {
    file: File,
    path: Vec<u8>,
    writable: bool,
    entries: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Records in the file that no longer count.
    dead: usize,
    /// The key dbm_firstkey or dbm_nextkey gave last.
    cursor: Option<Vec<u8>>,
    /// What the last dbm_fetch, dbm_firstkey or dbm_nextkey gave (valid
    /// until the next call, as POSIX allows).
    returned: Vec<u8>,
    error: bool,
}

fn as_bytes<'a>(d: datum) -> &'a [u8] {
    if d.dptr.is_null() || d.dsize == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(d.dptr.cast::<u8>(), d.dsize) }
    }
}

fn record(op: u8, key: &[u8], content: &[u8]) -> Option<Vec<u8>> {
    let mut r = Vec::with_capacity(9 + key.len() + content.len());
    r.push(op);
    r.extend_from_slice(&u32::try_from(key.len()).ok()?.to_le_bytes());
    r.extend_from_slice(&u32::try_from(content.len()).ok()?.to_le_bytes());
    r.extend_from_slice(key);
    r.extend_from_slice(content);
    Some(r)
}

/// The entries of a database file, and how many records were overwritten.
fn replay(data: &[u8]) -> Option<(BTreeMap<Vec<u8>, Vec<u8>>, usize)> {
    let mut entries = BTreeMap::new();
    let mut dead = 0;
    let mut at = MAGIC.len();
    if data.get(..at)? != MAGIC {
        return None;
    }
    while at < data.len() {
        let op = data[at];
        let klen = u32::from_le_bytes(data.get(at + 1..at + 5)?.try_into().ok()?) as usize;
        let vlen = u32::from_le_bytes(data.get(at + 5..at + 9)?.try_into().ok()?) as usize;
        let key = data.get(at + 9..at + 9 + klen)?;
        let content = data.get(at + 9 + klen..at + 9 + klen + vlen)?;
        at += 9 + klen + vlen;
        match op {
            STORE => {
                if entries.insert(key.to_vec(), content.to_vec()).is_some() {
                    dead += 1;
                }
            }
            DELETE => {
                entries.remove(key);
                // The delete and the store it undoes.
                dead += 2;
            }
            _ => return None,
        }
    }
    Some((entries, dead))
}

impl DBM {
    fn append(&mut self, op: u8, key: &[u8], content: &[u8]) -> Result<(), ()> {
        let r = record(op, key, content).ok_or(())?;
        self.file.write_all(&r).map_err(|_| ())
    }

    /// Rewrites the file with the live entries only.
    fn compact(&mut self) {
        let mut tmp_path = self.path.clone();
        tmp_path.extend_from_slice(b".tmp\0");
        let Ok(tmp_c) = CStr::from_bytes_with_nul(&tmp_path) else {
            return;
        };
        let Ok(fd) = Sys::open(tmp_c, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o600) else {
            return;
        };
        let mut tmp = File::new(fd);
        // The new file keeps the old one's mode.
        if let Ok(st) = self.file.fstat() {
            let _ = Sys::fchmod(fd, st.st_mode & 0o7777);
        }
        let mut data = Vec::from(&MAGIC[..]);
        for (key, content) in &self.entries {
            let Some(r) = record(STORE, key, content) else {
                return;
            };
            data.extend_from_slice(&r);
        }
        if tmp.write_all(&data).is_err() {
            return;
        }
        drop(tmp);
        let mut path = self.path.clone();
        path.push(0);
        unsafe { rename(tmp_path.as_ptr().cast(), path.as_ptr().cast()) };
    }

    fn give(&mut self, bytes: Vec<u8>) -> datum {
        self.returned = bytes;
        datum {
            // A non-null pointer even for an empty entry.
            dptr: self.returned.as_mut_ptr().cast(),
            dsize: self.returned.len(),
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_open.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_open(file: *const c_char, open_flags: c_int, file_mode: mode_t) -> *mut DBM {
    if file.is_null() {
        platform::ERRNO.set(EINVAL);
        return ptr::null_mut();
    }
    let mut path = unsafe { CStr::from_ptr(file) }.to_bytes().to_vec();
    path.extend_from_slice(b".db");
    let mut c_path = path.clone();
    c_path.push(0);
    let Ok(c_path_ref) = CStr::from_bytes_with_nul(&c_path) else {
        platform::ERRNO.set(EINVAL);
        return ptr::null_mut();
    };
    // A database written to is read too.
    let writable = open_flags & O_ACCMODE != O_RDONLY;
    let flags = (open_flags & !O_ACCMODE) | if writable { O_RDWR } else { O_RDONLY } | O_CLOEXEC;
    let fd = match Sys::open(c_path_ref, flags, file_mode) {
        Ok(fd) => fd,
        Err(e) => {
            platform::ERRNO.set(e.0);
            return ptr::null_mut();
        }
    };
    let mut file = File::new(fd);
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return ptr::null_mut();
    }
    let (entries, dead) = if data.is_empty() {
        if writable && file.write_all(MAGIC).is_err() {
            return ptr::null_mut();
        }
        (BTreeMap::new(), 0)
    } else {
        match replay(&data) {
            Some(r) => r,
            None => {
                platform::ERRNO.set(EINVAL);
                return ptr::null_mut();
            }
        }
    };
    Box::into_raw(Box::new(DBM {
        file,
        path,
        writable,
        entries,
        dead,
        cursor: None,
        returned: Vec::new(),
        error: false,
    }))
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_close.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_close(db: *mut DBM) {
    if db.is_null() {
        return;
    }
    let mut db = unsafe { Box::from_raw(db) };
    if db.writable && db.dead > db.entries.len() {
        db.compact();
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_fetch.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_fetch(db: *mut DBM, key: datum) -> datum {
    let Some(db) = (unsafe { db.as_mut() }) else {
        return NONE;
    };
    match db.entries.get(as_bytes(key)) {
        Some(content) => {
            let content = content.clone();
            db.give(content)
        }
        None => NONE,
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_store.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_store(db: *mut DBM, key: datum, content: datum, store_mode: c_int) -> c_int {
    let Some(db) = (unsafe { db.as_mut() }) else {
        platform::ERRNO.set(EINVAL);
        return -1;
    };
    if !db.writable {
        db.error = true;
        platform::ERRNO.set(EPERM);
        return -1;
    }
    let (key, content) = (as_bytes(key), as_bytes(content));
    let exists = db.entries.contains_key(key);
    if exists && store_mode == DBM_INSERT {
        return 1;
    }
    if db.append(STORE, key, content).is_err() {
        db.error = true;
        return -1;
    }
    if exists {
        db.dead += 1;
    }
    db.entries.insert(key.to_vec(), content.to_vec());
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_delete.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_delete(db: *mut DBM, key: datum) -> c_int {
    let Some(db) = (unsafe { db.as_mut() }) else {
        platform::ERRNO.set(EINVAL);
        return -1;
    };
    if !db.writable {
        db.error = true;
        platform::ERRNO.set(EPERM);
        return -1;
    }
    let key = as_bytes(key);
    if !db.entries.contains_key(key) {
        return -1;
    }
    if db.append(DELETE, key, &[]).is_err() {
        db.error = true;
        return -1;
    }
    db.entries.remove(key);
    db.dead += 2;
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_firstkey.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_firstkey(db: *mut DBM) -> datum {
    let Some(db) = (unsafe { db.as_mut() }) else {
        return NONE;
    };
    match db.entries.keys().next().cloned() {
        Some(key) => {
            db.cursor = Some(key.clone());
            db.give(key)
        }
        None => {
            db.cursor = None;
            NONE
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_nextkey.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_nextkey(db: *mut DBM) -> datum {
    let Some(db) = (unsafe { db.as_mut() }) else {
        return NONE;
    };
    let Some(cursor) = db.cursor.take() else {
        return NONE;
    };
    let next = db
        .entries
        .range::<[u8], _>((Bound::Excluded(&cursor[..]), Bound::Unbounded))
        .next()
        .map(|(k, _)| k.clone());
    match next {
        Some(key) => {
            db.cursor = Some(key.clone());
            db.give(key)
        }
        None => NONE,
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_clearerr.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_error(db: *mut DBM) -> c_int {
    match unsafe { db.as_ref() } {
        Some(db) => c_int::from(db.error),
        None => 1,
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dbm_clearerr.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dbm_clearerr(db: *mut DBM) -> c_int {
    if let Some(db) = unsafe { db.as_mut() } {
        db.error = false;
    }
    0
}
