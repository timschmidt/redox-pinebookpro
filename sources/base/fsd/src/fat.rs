//! FAT12/16/32 (read-write) on top of the `fatfs` crate.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use fatfs::{Date, DateTime, Dir, File, FileAttributes, FileSystem, FsOptions, Time, TimeProvider};
use syscall::error::*;

use crate::backend::*;
use crate::dev::Dev;

/// Write back after this many bytes even if the file stays open.
const FLUSH_EVERY: u64 = 4 * 1024 * 1024;

#[derive(Debug)]
struct Utc;

impl TimeProvider for Utc {
    fn get_current_date(&self) -> Date {
        self.get_current_date_time().date
    }

    fn get_current_date_time(&self) -> DateTime {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() as i64;
        let (y, m, d) = civil_from_days(secs.div_euclid(86400));
        let sod = secs.rem_euclid(86400);
        DateTime {
            date: Date {
                year: y.clamp(1980, 2107) as u16,
                month: m as u16,
                day: d as u16,
            },
            time: Time {
                hour: (sod / 3600) as u16,
                min: (sod / 60 % 60) as u16,
                sec: (sod % 60) as u16,
                millis: now.subsec_millis() as u16,
            },
        }
    }
}

static UTC: Utc = Utc;

fn unix_time(dt: DateTime) -> (i64, u32) {
    let d = dt.date;
    if d.month == 0 || d.day == 0 {
        return (0, 0);
    }
    let days = days_from_civil(d.year as i64, d.month as i64, d.day as i64);
    let t = dt.time;
    let secs = days * 86400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64;
    (secs, t.millis as u32 * 1_000_000)
}

pub fn ioerr(err: io::Error) -> Error {
    if let Some(code) = err.raw_os_error() {
        return Error::new(code);
    }
    let msg = err.to_string();
    Error::new(match err.kind() {
        io::ErrorKind::NotFound => ENOENT,
        io::ErrorKind::AlreadyExists => EEXIST,
        io::ErrorKind::InvalidInput => EINVAL,
        io::ErrorKind::PermissionDenied => EACCES,
        _ if msg.contains("No space") => ENOSPC,
        _ if msg.contains("not empty") => ENOTEMPTY,
        _ if msg.contains("Is a directory") => EISDIR,
        _ if msg.contains("Not a directory") || msg.contains("Is a file") => ENOTDIR,
        _ => EIO,
    })
}

struct OpenFile {
    file: File<'static, Dev>,
    refs: usize,
    size: u64,
}

pub struct Fat {
    fs: Option<&'static FileSystem<Dev>>,
    dev: Dev,
    open: HashMap<String, OpenFile>,
    unflushed: u64,
    read_only: bool,
}

fn key(path: &str) -> String {
    path.to_lowercase()
}

impl Fat {
    pub fn new(dev: Dev, read_only: bool) -> io::Result<Self> {
        let options = FsOptions::new()
            .time_provider(&UTC)
            .update_accessed_date(false);
        let fs = FileSystem::new(dev.clone(), options)?;
        Ok(Self {
            fs: Some(Box::leak(Box::new(fs))),
            dev,
            open: HashMap::new(),
            unflushed: 0,
            read_only,
        })
    }

    /// Volume label from the boot sector, if it has a real one.
    pub fn label(&self) -> Option<String> {
        let fs = self.fs?;
        let label = fs.volume_label();
        let label = label.trim();
        (!label.is_empty() && label != "NO NAME").then(|| label.to_string())
    }

    fn fs(&self) -> Result<&'static FileSystem<Dev>> {
        self.fs.ok_or(Error::new(EIO))
    }

    fn dir(&self, path: &str) -> Result<Dir<'static, Dev>> {
        let root = self.fs()?.root_dir();
        if path.is_empty() {
            Ok(root)
        } else {
            root.open_dir(path).map_err(ioerr)
        }
    }

    fn busy(&self, path: &str) -> Result<()> {
        let k = key(path);
        let prefix = format!("{k}/");
        if self
            .open
            .keys()
            .any(|o| *o == k || o.starts_with(&prefix) || k.is_empty())
        {
            return Err(Error::new(EBUSY));
        }
        Ok(())
    }

    fn writable(&self) -> Result<()> {
        if self.read_only {
            Err(Error::new(EROFS))
        } else {
            Ok(())
        }
    }

    /// Runs `f` on the open file for `path`, opening it for the duration if
    /// no handle has it open.
    fn with_file<T>(&mut self, path: &str, f: impl FnOnce(&mut OpenFile) -> Result<T>) -> Result<T> {
        let k = key(path);
        if !self.open.contains_key(&k) {
            self.open(path)?;
            let res = f(self.open.get_mut(&k).unwrap());
            self.close(path);
            return res;
        }
        f(self.open.get_mut(&k).unwrap())
    }

    fn maybe_flush(&mut self, n: u64) -> Result<()> {
        self.unflushed += n;
        if self.unflushed >= FLUSH_EVERY {
            self.flush()?;
        }
        Ok(())
    }
}

fn fill_zeros(file: &mut File<'static, Dev>, mut n: u64) -> io::Result<()> {
    let zeros = [0u8; 4096];
    while n > 0 {
        let len = n.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..len])?;
        n -= len as u64;
    }
    Ok(())
}

impl Backend for Fat {
    fn read_only(&self) -> bool {
        self.read_only
    }

    fn stat(&mut self, path: &str) -> Result<Meta> {
        if path.is_empty() {
            return Ok(Meta {
                kind: Kind::Dir,
                size: 0,
                perm: 0o755,
                uid: None,
                gid: None,
                ino: 1,
                nlink: 2,
                mtime: (0, 0),
                atime: (0, 0),
                ctime: (0, 0),
            });
        }
        let (parent, name) = split(path);
        let lname = name.to_lowercase();
        for entry in self.dir(parent)?.iter() {
            let entry = entry.map_err(ioerr)?;
            if entry.file_name().to_lowercase() != lname
                && entry.short_file_name().to_lowercase() != lname
            {
                continue;
            }
            let dir = entry.is_dir();
            let ro = entry.attributes().contains(FileAttributes::READ_ONLY);
            let mut size = if dir { 0 } else { entry.len() };
            if let Some(of) = self.open.get(&key(path)) {
                size = of.size;
            }
            let accessed = DateTime {
                date: entry.accessed(),
                time: Time {
                    hour: 0,
                    min: 0,
                    sec: 0,
                    millis: 0,
                },
            };
            return Ok(Meta {
                kind: if dir { Kind::Dir } else { Kind::File },
                size,
                perm: match (dir, ro) {
                    (true, _) => 0o755,
                    (false, true) => 0o444,
                    (false, false) => 0o644,
                },
                uid: None,
                gid: None,
                ino: self.inode(path),
                nlink: if dir { 2 } else { 1 },
                mtime: unix_time(entry.modified()),
                atime: unix_time(accessed),
                ctime: unix_time(entry.created()),
            });
        }
        Err(Error::new(ENOENT))
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for entry in self.dir(path)?.iter() {
            let entry = entry.map_err(ioerr)?;
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            out.push(Entry {
                name,
                kind: if entry.is_dir() { Kind::Dir } else { Kind::File },
            });
        }
        Ok(out)
    }

    fn open(&mut self, path: &str) -> Result<()> {
        let k = key(path);
        if let Some(of) = self.open.get_mut(&k) {
            of.refs += 1;
            return Ok(());
        }
        let mut file = self.fs()?.root_dir().open_file(path).map_err(ioerr)?;
        let size = file.seek(SeekFrom::End(0)).map_err(ioerr)?;
        file.seek(SeekFrom::Start(0)).map_err(ioerr)?;
        self.open.insert(k, OpenFile { file, refs: 1, size });
        Ok(())
    }

    fn close(&mut self, path: &str) {
        let k = key(path);
        if let Some(of) = self.open.get_mut(&k) {
            of.refs -= 1;
            if of.refs == 0 {
                // Dropping the file writes its directory entry.
                self.open.remove(&k);
            }
        }
    }

    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let of = self.open.get_mut(&key(path)).ok_or(Error::new(EBADF))?;
        if offset >= of.size {
            return Ok(0);
        }
        of.file.seek(SeekFrom::Start(offset)).map_err(ioerr)?;
        let mut n = 0;
        while n < buf.len() {
            let r = of.file.read(&mut buf[n..]).map_err(ioerr)?;
            if r == 0 {
                break;
            }
            n += r;
        }
        Ok(n)
    }

    fn statvfs(&mut self) -> Result<VfsStats> {
        let stats = self.fs()?.stats().map_err(ioerr)?;
        Ok(VfsStats {
            block_size: stats.cluster_size(),
            blocks: stats.total_clusters() as u64,
            free: stats.free_clusters() as u64,
        })
    }

    fn write(&mut self, path: &str, offset: u64, buf: &[u8]) -> Result<usize> {
        self.writable()?;
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|&e| e <= u32::MAX as u64)
            .ok_or(Error::new(EFBIG))?;
        let of = self.open.get_mut(&key(path)).ok_or(Error::new(EBADF))?;
        if offset > of.size {
            of.file.seek(SeekFrom::Start(of.size)).map_err(ioerr)?;
            fill_zeros(&mut of.file, offset - of.size).map_err(ioerr)?;
            of.size = offset;
        }
        of.file.seek(SeekFrom::Start(offset)).map_err(ioerr)?;
        of.file.write_all(buf).map_err(ioerr)?;
        of.size = of.size.max(end);
        self.maybe_flush(buf.len() as u64)?;
        Ok(buf.len())
    }

    fn truncate(&mut self, path: &str, len: u64) -> Result<()> {
        self.writable()?;
        if len > u32::MAX as u64 {
            return Err(Error::new(EFBIG));
        }
        self.with_file(path, |of| {
            if len < of.size {
                of.file.seek(SeekFrom::Start(len)).map_err(ioerr)?;
                of.file.truncate().map_err(ioerr)?;
            } else if len > of.size {
                of.file.seek(SeekFrom::Start(of.size)).map_err(ioerr)?;
                fill_zeros(&mut of.file, len - of.size).map_err(ioerr)?;
            }
            of.size = len;
            of.file.flush().map_err(ioerr)
        })
    }

    fn create(&mut self, path: &str, dir: bool) -> Result<()> {
        self.writable()?;
        let root = self.fs()?.root_dir();
        if dir {
            root.create_dir(path).map(drop).map_err(ioerr)
        } else {
            root.create_file(path).map(drop).map_err(ioerr)
        }
    }

    fn remove(&mut self, path: &str, dir: bool) -> Result<()> {
        self.writable()?;
        self.busy(path)?;
        let meta = self.stat(path)?;
        match (meta.kind, dir) {
            (Kind::Dir, false) => return Err(Error::new(EISDIR)),
            (Kind::File, true) => return Err(Error::new(ENOTDIR)),
            (Kind::Dir, true) if !self.list(path)?.is_empty() => {
                return Err(Error::new(ENOTEMPTY))
            }
            _ => {}
        }
        self.fs()?.root_dir().remove(path).map_err(ioerr)
    }

    fn rename(&mut self, from: &str, to: &str, noreplace: bool) -> Result<()> {
        self.writable()?;
        if from.is_empty() || to.is_empty() {
            return Err(Error::new(EBUSY));
        }
        self.busy(from)?;
        self.busy(to)?;
        let (kf, kt) = (key(from), key(to));
        if kt.starts_with(&format!("{kf}/")) {
            return Err(Error::new(EINVAL));
        }
        let src = self.stat(from)?;
        let root = self.fs()?.root_dir();
        if kf == kt {
            if from == to {
                return Ok(());
            }
            // Only the case changes. FAT sees both names as the same entry,
            // so go through a temporary name.
            let tmp = format!("{from}.fsd-rename");
            root.rename(from, &root, &tmp).map_err(ioerr)?;
            return root.rename(&tmp, &root, to).map_err(ioerr);
        }
        match self.stat(to) {
            Ok(dst) => {
                if noreplace {
                    return Err(Error::new(EEXIST));
                }
                match (src.kind, dst.kind) {
                    (Kind::Dir, Kind::Dir) => {
                        if !self.list(to)?.is_empty() {
                            return Err(Error::new(ENOTEMPTY));
                        }
                    }
                    (Kind::Dir, _) => return Err(Error::new(ENOTDIR)),
                    (_, Kind::Dir) => return Err(Error::new(EISDIR)),
                    _ => {}
                }
                root.remove(to).map_err(ioerr)?;
            }
            Err(err) if err.errno == ENOENT => {}
            Err(err) => return Err(err),
        }
        root.rename(from, &root, to).map_err(ioerr)
    }

    fn flush(&mut self) -> Result<()> {
        for of in self.open.values_mut() {
            of.file.flush().map_err(ioerr)?;
        }
        self.unflushed = 0;
        self.dev.flush_all().map_err(ioerr)
    }

    fn inode(&self, path: &str) -> u64 {
        path_inode(&key(path))
    }

    fn shutdown(&mut self) {
        self.open.clear();
        if let Some(fs) = self.fs.take() {
            // SAFETY: the file system was leaked in `new`, and every `File`
            // and `Dir` borrowing it is gone: open files were dropped above,
            // and the others only live during a single call.
            let fs = unsafe { Box::from_raw(fs as *const FileSystem<Dev> as *mut FileSystem<Dev>) };
            if let Err(err) = fs.unmount() {
                log::error!("fsd: unmount failed: {err}");
            }
        }
        if let Err(err) = self.dev.flush_all() {
            log::error!("fsd: final write-back failed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::BlockDev;

    fn image(path: &std::path::Path, size: u64) {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap();
        file.set_len(size).unwrap();
        let mut file = file;
        fatfs::format_volume(
            &mut file,
            fatfs::FormatVolumeOptions::new()
                .fat_type(fatfs::FatType::Fat32)
                .volume_label(*b"FSDTEST    "),
        )
        .unwrap();
    }

    fn open(path: &std::path::Path) -> Fat {
        let dev = Dev::new(BlockDev::open(path.to_str().unwrap(), false).unwrap());
        Fat::new(dev, false).unwrap()
    }

    /// Runs `fsck.fat -n` on the image if it is installed.
    fn fsck(path: &std::path::Path) {
        let Ok(out) = std::process::Command::new("fsck.fat")
            .arg("-n")
            .arg(path)
            .output()
        else {
            eprintln!("fsck.fat not available, skipping the check");
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "fsck.fat failed:\n{text}");
        let complaints: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with("fsck.fat") && !l.contains(" files, "))
            // fatfs's formatter leaves the FSInfo free count unset.
            .filter(|l| !l.starts_with("Free cluster summary uninitialized"))
            .collect();
        assert!(complaints.is_empty(), "fsck.fat:\n{text}");
    }

    #[test]
    fn operations_leave_a_clean_volume() {
        let dir = std::env::temp_dir().join(format!("fsd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("fat.img");
        image(&img, 64 << 20);

        let mut fs = open(&img);
        assert_eq!(fs.label().as_deref(), Some("FSDTEST"));
        fs.create("a", true).unwrap();
        fs.create("a/b", true).unwrap();
        fs.create("a/b/c", true).unwrap();
        fs.create("other", true).unwrap();
        fs.create("a/b/c/file.txt", false).unwrap();
        fs.open("a/b/c/file.txt").unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        assert_eq!(fs.write("a/b/c/file.txt", 0, &data).unwrap(), data.len());
        // A write past the end leaves a zero-filled gap.
        fs.write("a/b/c/file.txt", 400_000, b"end").unwrap();
        fs.close("a/b/c/file.txt");
        assert_eq!(fs.stat("A/B/C/FILE.TXT").unwrap().size, 400_003);

        // Moving directories to another parent and renames of all kinds.
        fs.rename("a/b", "other/moved", false).unwrap();
        fs.rename("other/moved/c/file.txt", "top.txt", false).unwrap();
        fs.rename("top.txt", "Top.TXT", false).unwrap();
        fs.create("x.txt", false).unwrap();
        assert_eq!(fs.rename("x.txt", "Top.TXT", true).unwrap_err().errno, EEXIST);
        fs.rename("x.txt", "Top.TXT", false).unwrap();
        assert_eq!(fs.stat("top.txt").unwrap().size, 0);
        assert_eq!(fs.remove("other", true).unwrap_err().errno, ENOTEMPTY);
        fs.remove("other/moved/c", true).unwrap();

        fs.create("t.bin", false).unwrap();
        fs.truncate("t.bin", 100_000).unwrap();
        fs.truncate("t.bin", 10).unwrap();
        let names: Vec<String> = fs.list("").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"Top.TXT".to_string()), "{names:?}");
        fs.shutdown();
        fsck(&img);

        // Everything is still there after mounting again.
        let mut fs = open(&img);
        assert_eq!(fs.stat("t.bin").unwrap().size, 10);
        assert_eq!(fs.stat("other/moved").unwrap().kind, Kind::Dir);
        fs.shutdown();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
