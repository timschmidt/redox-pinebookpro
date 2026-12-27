use crate::{
    c_str::CStr,
    error::{Errno, ResultExt},
    header::{
        fcntl::O_CREAT,
        stdio::memstream::MemFile,
        sys_stat::stat,
        unistd::{SEEK_CUR, SEEK_END, SEEK_SET},
    },
    io,
    out::Out,
    platform::{
        Pal, Sys,
        types::{c_int, mode_t, off_t, ssize_t},
    },
};
use alloc::boxed::Box;
use core::{ops::Deref, ptr};

/// A memory stream standing in for the descriptor (see `MemFile`).
#[derive(Clone, Copy)]
pub struct MemPtr(*mut MemFile);
// Like the descriptor it replaces, it's up to the user to serialize access.
unsafe impl Send for MemPtr {}
unsafe impl Sync for MemPtr {}

pub struct File {
    pub fd: c_int,
    /// To avoid self referential FILE struct that needs both a reader and a writer,
    /// make "reference" files that share fd but don't close on drop.
    pub reference: bool,
    /// Not null for a memory stream, whose `fd` is -1.
    pub mem: MemPtr,
}

impl File {
    /// Creates a new `File` type.
    pub const fn new(fd: c_int) -> Self {
        Self {
            fd,
            reference: false,
            mem: MemPtr(ptr::null_mut()),
        }
    }

    /// A memory stream; dropping the (non-reference) file drops `mem`.
    pub fn from_mem(mem: Box<MemFile>) -> Self {
        Self {
            fd: -1,
            reference: false,
            mem: MemPtr(Box::into_raw(mem)),
        }
    }

    pub fn is_mem(&self) -> bool {
        !self.mem.0.is_null()
    }

    /// `lseek()`, or its memory stream equivalent.
    pub fn lseek(&self, off: off_t, whence: c_int) -> Result<off_t, Errno> {
        if self.is_mem() {
            return unsafe { (*self.mem.0).seek(off, whence) };
        }
        Sys::lseek(self.fd, off, whence)
    }

    pub fn open(path: CStr, oflag: c_int) -> Result<Self, Errno> {
        Sys::open(path, oflag, 0)
            .map(Self::new)
            .map_err(Errno::sync)
    }

    pub fn openat(dirfd: c_int, path: CStr, oflag: c_int) -> Result<Self, Errno> {
        Sys::openat(dirfd, path, oflag, 0)
            .map(Self::new)
            .map_err(Errno::sync)
    }

    pub fn create(path: CStr, oflag: c_int, mode: mode_t) -> Result<Self, Errno> {
        Sys::open(path, oflag | O_CREAT, mode)
            .map(Self::new)
            .map_err(Errno::sync)
    }

    pub fn createat(dirfd: c_int, path: CStr, oflag: c_int, mode: mode_t) -> Result<Self, Errno> {
        Sys::openat(dirfd, path, oflag | O_CREAT, mode)
            .map(Self::new)
            .map_err(Errno::sync)
    }

    pub fn sync_all(&self) -> Result<(), Errno> {
        Sys::fsync(self.fd).map_err(Errno::sync)
    }

    pub fn set_len(&self, size: u64) -> Result<(), Errno> {
        Sys::ftruncate(self.fd, size as off_t).map_err(Errno::sync)
    }

    pub fn fstat(&self) -> Result<stat, Errno> {
        let mut file_st = stat::default();
        Sys::fstat(self.fd, Out::from_mut(&mut file_st)).map_err(Errno::sync)?;
        Ok(file_st)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self::new(Sys::dup(self.fd)?))
    }

    /// Create a new file pointing to the same underlying descriptor. This file
    /// will know it's a "reference" and won't close the fd. It will, however,
    /// not prevent the original file from closing the fd.
    pub const unsafe fn get_ref(&self) -> Self {
        Self {
            fd: self.fd,
            reference: true,
            mem: self.mem,
        }
    }
}

impl io::Read for &File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.is_mem() {
            return unsafe { (*self.mem.0).read(buf) }
                .map_err(|e| io::Error::from_raw_os_error(e.0));
        }
        match Sys::read(self.fd, buf).map(|read| read as ssize_t).or_minus_one_errno() /* TODO */ {
            -1 => Err(io::last_os_error()),
            ok => Ok(ok.cast_unsigned()),
        }
    }
}

impl io::Write for &File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_mem() {
            return unsafe { (*self.mem.0).write(buf) }
                .map_err(|e| io::Error::from_raw_os_error(e.0));
        }
        match Sys::write(self.fd, buf)
            .map(|read| read as ssize_t)
            .or_minus_one_errno()
        {
            -1 => Err(io::last_os_error()),
            ok => Ok(ok.cast_unsigned()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Seek for &File {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        let (offset, whence) = match pos {
            io::SeekFrom::Start(start) => (start as off_t, SEEK_SET),
            io::SeekFrom::Current(current) => (current as off_t, SEEK_CUR),
            io::SeekFrom::End(end) => (end as off_t, SEEK_END),
        };

        Ok(self.lseek(offset, whence)?.cast_unsigned())
    }
}

impl io::Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&mut &*self).read(buf)
    }
}

impl io::Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&mut &*self).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&mut &*self).flush()
    }
}

impl io::Seek for File {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        (&mut &*self).seek(pos)
    }
}

impl Deref for File {
    type Target = c_int;

    fn deref(&self) -> &Self::Target {
        &self.fd
    }
}

impl Drop for File {
    fn drop(&mut self) {
        if self.is_mem() {
            if !self.reference {
                drop(unsafe { Box::from_raw(self.mem.0) });
            }
            return;
        }
        if !self.reference
            && let Err(e) = Sys::close(self.fd)
        {
            log::warn!("Close {} did not succeed: {e:?}", self.fd);
        }
    }
}
