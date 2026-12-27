//! What the scheme needs from a file system. Paths are relative to the root,
//! without leading or trailing slashes and with "." and ".." resolved; the
//! root itself is "".

use syscall::error::{Error, Result, EINVAL, EROFS};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Dir,
    Symlink,
}

#[derive(Clone, Debug)]
pub struct Meta {
    pub kind: Kind,
    pub size: u64,
    /// Permission bits (MODE_PERM).
    pub perm: u16,
    /// Owner as stored on disk; None for file systems without owners.
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub ino: u64,
    pub nlink: u32,
    pub mtime: (i64, u32),
    pub atime: (i64, u32),
    pub ctime: (i64, u32),
}

pub struct Entry {
    pub name: String,
    pub kind: Kind,
}

pub struct VfsStats {
    pub block_size: u32,
    pub blocks: u64,
    pub free: u64,
}

pub trait Backend {
    fn read_only(&self) -> bool;
    fn stat(&mut self, path: &str) -> Result<Meta>;
    fn list(&mut self, path: &str) -> Result<Vec<Entry>>;
    /// Called once per open handle before it is read or written.
    fn open(&mut self, path: &str) -> Result<()>;
    fn close(&mut self, path: &str);
    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize>;
    fn statvfs(&mut self) -> Result<VfsStats>;
    /// The link target, or None if `path` is not a symbolic link.
    fn readlink(&mut self, _path: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn write(&mut self, _path: &str, _offset: u64, _buf: &[u8]) -> Result<usize> {
        Err(Error::new(EROFS))
    }
    fn truncate(&mut self, _path: &str, _len: u64) -> Result<()> {
        Err(Error::new(EROFS))
    }
    fn create(&mut self, _path: &str, _dir: bool) -> Result<()> {
        Err(Error::new(EROFS))
    }
    fn remove(&mut self, _path: &str, _dir: bool) -> Result<()> {
        Err(Error::new(EROFS))
    }
    fn rename(&mut self, _from: &str, _to: &str, _noreplace: bool) -> Result<()> {
        Err(Error::new(EROFS))
    }
    /// Make everything written so far durable.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    /// Flush and leave the file system clean; nothing is called afterwards.
    fn shutdown(&mut self) {}
    /// Inode number reported for `path`, stable while the file exists.
    fn inode(&self, path: &str) -> u64 {
        path_inode(path)
    }
}

/// Joins `rel` onto the directory `base`, resolving "." and "..".
pub fn join(base: &str, rel: &str) -> Result<String> {
    let mut parts: Vec<&str> = Vec::new();
    if !rel.starts_with('/') {
        parts.extend(base.split('/').filter(|s| !s.is_empty()));
    }
    for c in rel.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => {
                if c.contains('\0') {
                    return Err(Error::new(EINVAL));
                }
                parts.push(c)
            }
        }
    }
    Ok(parts.join("/"))
}

/// Splits a path into its parent directory and last component.
pub fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

pub fn path_inode(key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    if key.is_empty() {
        return 1;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish() | 2
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(join("", "a/b").unwrap(), "a/b");
        assert_eq!(join("a/b", "../c/./d/").unwrap(), "a/c/d");
        assert_eq!(join("a", "/x").unwrap(), "x");
        assert_eq!(join("a", "../../..").unwrap(), "");
        assert_eq!(split("a/b/c"), ("a/b", "c"));
        assert_eq!(split("c"), ("", "c"));
    }

    #[test]
    fn dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        for z in [-1000, 0, 11017, 20000, 40000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m as i64, d as i64), z);
        }
    }
}
