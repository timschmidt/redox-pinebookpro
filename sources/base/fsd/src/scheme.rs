//! The scheme served for a mounted volume, on top of any `Backend`.
//!
//! Files on FAT have no owner. They are shown as belonging to the user who
//! asked for the mount, who (with root) may change them; other users can read.

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::dirent::{DirEntry, DirentBuf, DirentKind};
use syscall::error::*;
use syscall::flag::*;
use syscall::schemev2::NewFdFlags;
use syscall::{Stat, StatVfs, TimeSpec};

use crate::backend::*;

enum Handle {
    Dir {
        path: String,
        entries: Option<Vec<Entry>>,
    },
    File {
        path: String,
        flags: usize,
        opened: bool,
    },
    Link {
        path: String,
        data: Vec<u8>,
    },
}

impl Handle {
    fn path(&self) -> &str {
        match self {
            Handle::Dir { path, .. } | Handle::File { path, .. } | Handle::Link { path, .. } => path,
        }
    }
}

pub struct FsScheme {
    name: String,
    backend: Box<dyn Backend>,
    handles: HandleMap<Handle>,
    uid: u32,
    gid: u32,
    proc_creds: Option<libredox::Fd>,
}

const RENAME_NOREPLACE: u32 = 1;

impl FsScheme {
    pub fn new(name: String, backend: Box<dyn Backend>, uid: u32, gid: u32) -> Self {
        let proc_creds = libredox::Fd::open(
            "/scheme/proc/proc-creds-capability",
            libredox::flag::O_RDONLY | libredox::flag::O_CLOEXEC,
            0,
        )
        .ok();
        Self {
            name,
            backend,
            handles: HandleMap::new(),
            uid,
            gid,
            proc_creds,
        }
    }

    pub fn shutdown(&mut self) {
        // Drop every handle first so that open files are written back.
        let ids: Vec<usize> = self.handles.keys().copied().collect();
        for id in ids {
            self.on_close(id);
        }
        self.backend.shutdown();
    }

    /// The caller's real credentials. `CallerCtx` only carries them
    /// reliably for open, so the path operations ask the process manager.
    fn creds(&self, ctx: &CallerCtx) -> (u32, u32) {
        let Some(cap) = &self.proc_creds else {
            return (ctx.uid, ctx.gid);
        };
        let mut buf = [0u8; size_of::<libredox::protocol::ProcMeta>()];
        if libredox::call::get_proc_credentials(cap.raw(), ctx.pid, &mut buf).is_err() {
            return (ctx.uid, ctx.gid);
        }
        let rd = |o: usize| u32::from_ne_bytes(buf[o..o + 4].try_into().unwrap());
        (rd(12), rd(24))
    }

    fn may_write(&self, uid: u32) -> Result<()> {
        if self.backend.read_only() {
            return Err(Error::new(EROFS));
        }
        if uid == 0 || uid == self.uid {
            Ok(())
        } else {
            Err(Error::new(EACCES))
        }
    }

    fn dir_path(&self, fd: usize) -> Result<String> {
        match self.handles.get(fd)? {
            Handle::Dir { path, .. } => Ok(path.clone()),
            _ => Err(Error::new(ENOTDIR)),
        }
    }

    fn resolve(&self, dirfd: usize, path: &str) -> Result<String> {
        let base = if path.starts_with('/') {
            String::new()
        } else {
            self.dir_path(dirfd)?
        };
        join(&base, path)
    }

    fn file_mut(&mut self, id: usize) -> Result<(String, usize)> {
        match self.handles.get_mut(id)? {
            Handle::File {
                path,
                flags,
                opened,
            } => {
                if !*opened {
                    self.backend.open(path)?;
                    *opened = true;
                }
                Ok((path.clone(), *flags))
            }
            Handle::Dir { .. } => Err(Error::new(EISDIR)),
            Handle::Link { .. } => Err(Error::new(EBADF)),
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.backend.flush()
    }
}

fn mode_type(kind: Kind) -> u16 {
    match kind {
        Kind::File => MODE_FILE,
        Kind::Dir => MODE_DIR,
        Kind::Symlink => MODE_SYMLINK,
    }
}

impl SchemeSync for FsScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.handles.insert(Handle::Dir {
            path: String::new(),
            entries: None,
        }))
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        let full = self.resolve(dirfd, path)?;
        let flags = flags | fcntl_flags as usize;
        let acc = flags & O_ACCMODE;
        let wants_write = acc == O_WRONLY || acc == O_RDWR;
        let stat_only = flags & O_STAT != 0;

        if flags & O_SYMLINK != 0 && !full.is_empty() {
            if let Some(data) = self.backend.readlink(&full)? {
                let id = self.handles.insert(Handle::Link { path: full, data });
                return Ok(OpenResult::ThisScheme {
                    number: id,
                    flags: NewFdFlags::POSITIONED,
                });
            }
        }

        let handle = match self.backend.stat(&full) {
            Ok(meta) => {
                if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                    return Err(Error::new(EEXIST));
                }
                match meta.kind {
                    Kind::Dir => {
                        if wants_write && !stat_only {
                            return Err(Error::new(EISDIR));
                        }
                        Handle::Dir {
                            path: full,
                            entries: None,
                        }
                    }
                    _ => {
                        if flags & O_DIRECTORY != 0 && !stat_only {
                            return Err(Error::new(ENOTDIR));
                        }
                        if wants_write && !stat_only {
                            self.may_write(ctx.uid)?;
                            if meta.perm & 0o222 == 0 && ctx.uid != 0 {
                                return Err(Error::new(EACCES));
                            }
                        }
                        let mut opened = false;
                        if flags & O_TRUNC != 0 && wants_write && meta.size != 0 {
                            self.backend.open(&full)?;
                            opened = true;
                            if let Err(err) = self.backend.truncate(&full, 0) {
                                self.backend.close(&full);
                                return Err(err);
                            }
                        }
                        Handle::File {
                            path: full,
                            flags,
                            opened,
                        }
                    }
                }
            }
            Err(err) if err.errno == ENOENT && flags & O_CREAT != 0 => {
                if full.is_empty() {
                    return Err(Error::new(EEXIST));
                }
                self.may_write(ctx.uid)?;
                let dir = flags & O_DIRECTORY != 0;
                self.backend.create(&full, dir)?;
                self.flush()?;
                if dir {
                    Handle::Dir {
                        path: full,
                        entries: None,
                    }
                } else {
                    Handle::File {
                        path: full,
                        flags,
                        opened: false,
                    }
                }
            }
            Err(err) => return Err(err),
        };
        let id = self.handles.insert(handle);
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn unlinkat(&mut self, dirfd: usize, path: &str, flags: usize, ctx: &CallerCtx) -> Result<()> {
        let full = self.resolve(dirfd, path)?;
        let (uid, _) = self.creds(ctx);
        self.may_write(uid)?;
        self.backend.remove(&full, flags & AT_REMOVEDIR != 0)?;
        self.flush()
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        if let Handle::Link { data, .. } = self.handles.get(id)? {
            let start = (offset as usize).min(data.len());
            let n = (data.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&data[start..start + n]);
            return Ok(n);
        }
        let (path, flags) = self.file_mut(id)?;
        if flags & O_ACCMODE == O_WRONLY {
            return Err(Error::new(EBADF));
        }
        self.backend.read(&path, offset, buf)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let (path, flags) = self.file_mut(id)?;
        let acc = flags & O_ACCMODE;
        if acc != O_WRONLY && acc != O_RDWR {
            return Err(Error::new(EBADF));
        }
        let offset = if flags & O_APPEND != 0 {
            self.backend.stat(&path)?.size
        } else {
            offset
        };
        self.backend.write(&path, offset, buf)
    }

    fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        let path = self.handles.get(id)?.path().to_string();
        Ok(self.backend.stat(&path)?.size)
    }

    fn fchmod(&mut self, _id: usize, _mode: u16, _ctx: &CallerCtx) -> Result<()> {
        Ok(())
    }

    fn fchown(&mut self, _id: usize, _uid: u32, _gid: u32, _ctx: &CallerCtx) -> Result<()> {
        Ok(())
    }

    fn fcntl(&mut self, _id: usize, _cmd: usize, _arg: usize, _ctx: &CallerCtx) -> Result<usize> {
        Ok(0)
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let path = self.handles.get(id)?.path().to_string();
        FpathWriter::with(buf, &self.name, |w| {
            w.push_str(&path);
            Ok(())
        })
    }

    fn frename(&mut self, id: usize, path: &str, ctx: &CallerCtx) -> Result<usize> {
        let from = self.handles.get(id)?.path().to_string();
        let to = join("", path)?;
        let (uid, _) = self.creds(ctx);
        self.may_write(uid)?;
        self.backend.rename(&from, &to, false)?;
        self.flush()?;
        Ok(0)
    }

    fn frenameat(
        &mut self,
        old_dir: usize,
        old_path: &str,
        new_dir: usize,
        new_path: &str,
        flags: u32,
        ctx: &CallerCtx,
    ) -> Result<usize> {
        let from = self.resolve(old_dir, old_path)?;
        let to = self.resolve(new_dir, new_path)?;
        let (uid, _) = self.creds(ctx);
        self.may_write(uid)?;
        self.backend
            .rename(&from, &to, flags & RENAME_NOREPLACE != 0)?;
        self.flush()?;
        Ok(0)
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let handle = self.handles.get(id)?;
        let path = handle.path().to_string();
        let mut meta = self.backend.stat(&path)?;
        if let Handle::Link { data, .. } = handle {
            meta.kind = Kind::Symlink;
            meta.size = data.len() as u64;
        }
        *stat = Stat {
            st_dev: 0,
            st_ino: meta.ino,
            st_mode: mode_type(meta.kind) | (meta.perm & MODE_PERM),
            st_nlink: meta.nlink,
            st_uid: meta.uid.unwrap_or(self.uid),
            st_gid: meta.gid.unwrap_or(self.gid),
            st_size: meta.size,
            st_blksize: 4096,
            st_blocks: meta.size.div_ceil(512),
            st_mtime: meta.mtime.0 as u64,
            st_mtime_nsec: meta.mtime.1,
            st_atime: meta.atime.0 as u64,
            st_atime_nsec: meta.atime.1,
            st_ctime: meta.ctime.0 as u64,
            st_ctime_nsec: meta.ctime.1,
        };
        Ok(())
    }

    fn fstatvfs(&mut self, _id: usize, stat: &mut StatVfs, _ctx: &CallerCtx) -> Result<()> {
        let s = self.backend.statvfs()?;
        *stat = StatVfs {
            f_bsize: s.block_size,
            f_blocks: s.blocks,
            f_bfree: s.free,
            f_bavail: s.free,
        };
        Ok(())
    }

    fn fsync(&mut self, _id: usize, _ctx: &CallerCtx) -> Result<()> {
        self.flush()
    }

    fn ftruncate(&mut self, id: usize, len: u64, _ctx: &CallerCtx) -> Result<()> {
        let (path, flags) = self.file_mut(id)?;
        let acc = flags & O_ACCMODE;
        if acc != O_WRONLY && acc != O_RDWR {
            return Err(Error::new(EBADF));
        }
        self.backend.truncate(&path, len)?;
        self.flush()
    }

    fn futimens(&mut self, _id: usize, _times: &[TimeSpec], _ctx: &CallerCtx) -> Result<()> {
        Ok(())
    }

    fn getdents<'buf>(
        &mut self,
        id: usize,
        mut buf: DirentBuf<&'buf mut [u8]>,
        opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        let (path, refresh) = match self.handles.get(id)? {
            Handle::Dir { path, entries } => (path.clone(), opaque_offset == 0 || entries.is_none()),
            _ => return Err(Error::new(ENOTDIR)),
        };
        if refresh {
            let list = self.backend.list(&path)?;
            if let Handle::Dir { entries, .. } = self.handles.get_mut(id)? {
                *entries = Some(list);
            }
        }
        let Handle::Dir {
            entries: Some(entries),
            path,
        } = self.handles.get(id)?
        else {
            return Err(Error::new(EBADF));
        };
        let start = opaque_offset as usize;
        for (i, entry) in entries.iter().enumerate().skip(start) {
            let res = buf.entry(DirEntry {
                inode: self.backend.inode(&join(path, &entry.name)?),
                next_opaque_id: i as u64 + 1,
                name: &entry.name,
                kind: match entry.kind {
                    Kind::File => DirentKind::Regular,
                    Kind::Dir => DirentKind::Directory,
                    Kind::Symlink => DirentKind::Symlink,
                },
            });
            if let Err(err) = res {
                if err.errno == EINVAL && i > start {
                    break;
                }
                return Err(err);
            }
        }
        Ok(buf)
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::File {
            path, opened: true, ..
        }) = self.handles.remove(id)
        {
            self.backend.close(&path);
            if let Err(err) = self.flush() {
                log::error!("fsd: write-back after close failed: {err}");
            }
        }
    }
}
