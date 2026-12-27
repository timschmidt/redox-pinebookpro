//! The `spinor` scheme:
//!
//! - `/scheme/spinor/info`   JEDEC ID, size, bus clock, write statistics
//! - `/scheme/spinor/flash`  the whole flash; any user may read it, root may
//!   write it at any offset (sectors are erased and verified as needed)

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::data::Stat;
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::error::{Error, Result, EACCES, EBADF, EINVAL, EIO, EISDIR, ENOENT, ENOSPC, ENOTDIR};
use syscall::flag::{MODE_DIR, MODE_FILE, O_ACCMODE, O_DIRECTORY, O_RDONLY, O_STAT};
use syscall::schemev2::NewFdFlags;

use log::{error, info};

use crate::nor::Nor;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Root,
    Info,
    Flash,
}

const FILES: &[(&str, Kind)] = &[("info", Kind::Info), ("flash", Kind::Flash)];

struct Handle {
    kind: Kind,
    stat: bool,
    data: Vec<u8>,
}

pub struct SpiNorScheme {
    nor: Nor,
    handles: HandleMap<Handle>,
    root_id: Option<usize>,
}

impl SpiNorScheme {
    pub fn new(nor: Nor) -> Self {
        Self { nor, handles: HandleMap::new(), root_id: None }
    }
}

impl SchemeSync for SpiNorScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        if let Some(id) = self.root_id {
            return Ok(id);
        }
        let id = self.handles.insert(Handle { kind: Kind::Root, stat: false, data: Vec::new() });
        self.root_id = Some(id);
        Ok(id)
    }

    fn openat(&mut self, dirfd: usize, path: &str, flags: usize, _fcntl_flags: u32, ctx: &CallerCtx) -> Result<OpenResult> {
        if self.handles.get(dirfd)?.kind != Kind::Root {
            return Err(Error::new(EACCES));
        }
        let path = path.trim_matches('/');
        let kind = if path.is_empty() {
            Kind::Root
        } else {
            FILES.iter().find(|(n, _)| *n == path).map(|(_, k)| *k).ok_or(Error::new(ENOENT))?
        };
        let stat = flags & O_STAT == O_STAT;
        if !stat {
            let is_dir = kind == Kind::Root;
            if is_dir && flags & O_DIRECTORY != O_DIRECTORY {
                return Err(Error::new(EISDIR));
            }
            if !is_dir && flags & O_DIRECTORY == O_DIRECTORY {
                return Err(Error::new(ENOTDIR));
            }
            if flags & O_ACCMODE != O_RDONLY && (kind != Kind::Flash || ctx.uid != 0) {
                return Err(Error::new(EACCES));
            }
        }
        let id = self.handles.insert(Handle { kind, stat, data: Vec::new() });
        Ok(OpenResult::ThisScheme { number: id, flags: NewFdFlags::POSITIONED })
    }

    fn read(&mut self, id: usize, buf: &mut [u8], offset: u64, _fcntl_flags: u32, _ctx: &CallerCtx) -> Result<usize> {
        let h = self.handles.get(id)?;
        if h.stat {
            return Err(Error::new(EBADF));
        }
        match h.kind {
            Kind::Root => Err(Error::new(EISDIR)),
            Kind::Info => {
                if offset == 0 {
                    let text = self.nor.describe().into_bytes();
                    self.handles.get_mut(id)?.data = text;
                }
                let data = &self.handles.get(id)?.data;
                let start = usize::try_from(offset).unwrap_or(usize::MAX).min(data.len());
                let n = buf.len().min(data.len() - start);
                buf[..n].copy_from_slice(&data[start..start + n]);
                Ok(n)
            }
            Kind::Flash => {
                let size = self.nor.size;
                let start = usize::try_from(offset).unwrap_or(usize::MAX).min(size);
                let n = buf.len().min(size - start);
                self.nor.read(start, &mut buf[..n]).map_err(|err| {
                    error!("read {start:#x}+{n:#x}: {err}");
                    Error::new(EIO)
                })?;
                Ok(n)
            }
        }
    }

    fn write(&mut self, id: usize, buf: &[u8], offset: u64, _fcntl_flags: u32, ctx: &CallerCtx) -> Result<usize> {
        let h = self.handles.get(id)?;
        if h.stat || h.kind != Kind::Flash {
            return Err(Error::new(EBADF));
        }
        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        let start = usize::try_from(offset).map_err(|_| Error::new(EINVAL))?;
        if start >= self.nor.size && !buf.is_empty() {
            return Err(Error::new(ENOSPC));
        }
        let n = buf.len().min(self.nor.size - start.min(self.nor.size));
        self.nor.write(start, &buf[..n]).map_err(|err| {
            error!("write {start:#x}+{n:#x}: {err}");
            Error::new(EIO)
        })?;
        info!("wrote {n} bytes at {start:#x}");
        Ok(n)
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        let h = self.handles.get(id)?;
        Ok(match h.kind {
            Kind::Flash => self.nor.size as u64,
            _ => h.data.len() as u64,
        })
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let h = self.handles.get(id)?;
        let (mode, size) = match h.kind {
            Kind::Root => (MODE_DIR | 0o555, 0),
            Kind::Info => (MODE_FILE | 0o444, h.data.len() as u64),
            Kind::Flash => (MODE_FILE | 0o644, self.nor.size as u64),
        };
        stat.st_mode = mode;
        stat.st_size = size;
        stat.st_nlink = 1;
        Ok(())
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let kind = self.handles.get(id)?.kind;
        FpathWriter::with(buf, "spinor", |w| {
            if let Some((name, _)) = FILES.iter().find(|(_, k)| *k == kind) {
                w.push_str(name);
            }
            Ok(())
        })
    }

    fn getdents<'buf>(&mut self, id: usize, mut buf: DirentBuf<&'buf mut [u8]>, opaque_offset: u64) -> Result<DirentBuf<&'buf mut [u8]>> {
        if self.handles.get(id)?.kind != Kind::Root {
            return Err(Error::new(ENOTDIR));
        }
        for (idx, (name, _)) in FILES.iter().enumerate().skip(opaque_offset as usize) {
            buf.entry(DirEntry { inode: 0, next_opaque_id: idx as u64 + 1, name, kind: DirentKind::Regular })?;
        }
        Ok(buf)
    }

    fn on_close(&mut self, id: usize) {
        if Some(id) != self.root_id {
            let _ = self.handles.remove(id);
        }
    }
}
