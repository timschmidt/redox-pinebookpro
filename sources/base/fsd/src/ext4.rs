//! ext2/3/4, read-only, on top of the `ext4-view` crate.

use std::collections::HashMap;

use ext4_view::{Ext4, Ext4Error, File, FileType};
use syscall::error::*;

use crate::backend::*;
use crate::dev::Dev;

fn err(e: Ext4Error) -> Error {
    Error::new(match e {
        Ext4Error::NotFound => ENOENT,
        Ext4Error::NotADirectory => ENOTDIR,
        Ext4Error::IsADirectory => EISDIR,
        Ext4Error::IsASpecialFile => EPERM,
        Ext4Error::NotASymlink => EINVAL,
        Ext4Error::TooManySymlinks => ELOOP,
        Ext4Error::PathTooLong => ENAMETOOLONG,
        Ext4Error::MalformedPath | Ext4Error::NotAbsolute | Ext4Error::NotUtf8 => EINVAL,
        Ext4Error::Encrypted => EACCES,
        Ext4Error::FileTooLarge => EFBIG,
        _ => EIO,
    })
}

fn kind(t: FileType) -> Kind {
    match t {
        FileType::Directory => Kind::Dir,
        FileType::Symlink => Kind::Symlink,
        _ => Kind::File,
    }
}

pub struct Ext4Fs {
    fs: Ext4,
    dev: Dev,
    open: HashMap<String, (File, usize)>,
}

fn abs(path: &str) -> String {
    format!("/{path}")
}

impl Ext4Fs {
    pub fn new(dev: Dev) -> std::result::Result<Self, Ext4Error> {
        let fs = Ext4::load(Box::new(dev.clone()))?;
        Ok(Self {
            fs,
            dev,
            open: HashMap::new(),
        })
    }

    pub fn label(&self) -> Option<String> {
        let label = self.fs.label().to_str().ok()?.trim().to_string();
        (!label.is_empty()).then_some(label)
    }
}

impl Backend for Ext4Fs {
    fn read_only(&self) -> bool {
        true
    }

    fn stat(&mut self, path: &str) -> Result<Meta> {
        let md = self.fs.metadata(abs(path).as_str()).map_err(err)?;
        let ts = |t: ext4_view::Timestamp| (t.seconds(), t.nanoseconds());
        let is_dir = md.is_dir();
        Ok(Meta {
            kind: kind(md.file_type()),
            size: md.len(),
            perm: md.mode() & 0o7777,
            uid: Some(md.uid()),
            gid: Some(md.gid()),
            ino: self.inode(path),
            nlink: if is_dir { 2 } else { 1 },
            mtime: ts(md.modified()),
            atime: ts(md.accessed()),
            ctime: md.created().map(ts).unwrap_or(ts(md.modified())),
        })
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for entry in self.fs.read_dir(abs(path).as_str()).map_err(err)? {
            let entry = entry.map_err(err)?;
            let name = String::from_utf8_lossy(entry.file_name().as_ref()).into_owned();
            if name == "." || name == ".." {
                continue;
            }
            out.push(Entry {
                name,
                kind: entry.file_type().map(kind).unwrap_or(Kind::File),
            });
        }
        Ok(out)
    }

    fn readlink(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        let md = self.fs.symlink_metadata(abs(path).as_str()).map_err(err)?;
        if !md.is_symlink() {
            return Ok(None);
        }
        let target = self.fs.read_link(abs(path).as_str()).map_err(err)?;
        Ok(Some(target.as_ref().to_vec()))
    }

    fn open(&mut self, path: &str) -> Result<()> {
        if let Some((_, refs)) = self.open.get_mut(path) {
            *refs += 1;
            return Ok(());
        }
        let file = self.fs.open(abs(path).as_str()).map_err(err)?;
        self.open.insert(path.to_string(), (file, 1));
        Ok(())
    }

    fn close(&mut self, path: &str) {
        if let Some((_, refs)) = self.open.get_mut(path) {
            *refs -= 1;
            if *refs == 0 {
                self.open.remove(path);
            }
        }
    }

    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let (file, _) = self.open.get_mut(path).ok_or(Error::new(EBADF))?;
        if offset >= file.metadata().len() {
            return Ok(0);
        }
        // Seeking restarts from the beginning of the file, so avoid it for
        // sequential reads.
        if file.position() != offset {
            file.seek_to(offset).map_err(err)?;
        }
        let mut n = 0;
        while n < buf.len() {
            let r = file.read_bytes(&mut buf[n..]).map_err(err)?;
            if r == 0 {
                break;
            }
            n += r;
        }
        Ok(n)
    }

    fn statvfs(&mut self) -> Result<VfsStats> {
        let mut sb = [0u8; 1024];
        self.dev.read_at(1024, &mut sb).map_err(crate::fat::ioerr)?;
        let u32le = |o: usize| u32::from_le_bytes(sb[o..o + 4].try_into().unwrap()) as u64;
        let incompat = u32le(0x60);
        let wide = incompat & 0x80 != 0; // INCOMPAT_64BIT
        let hi = |o: usize| if wide { u32le(o) << 32 } else { 0 };
        Ok(VfsStats {
            block_size: 1024 << u32le(0x18).min(6),
            blocks: u32le(0x4) | hi(0x150),
            free: u32le(0xc) | hi(0x158),
        })
    }
}
