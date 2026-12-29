//! A byte range of a disk (a partition), usable as a RedoxFS disk and as a
//! file for the FAT driver.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;

/// Disk sector size assumed for aligning accesses.
const SECTOR: u64 = 512;

/// Partitions of one disk share its file: a disk driver lets the whole
/// disk be opened only once.
pub struct Part {
    file: Arc<File>,
    start: u64,
    len: u64,
    pos: u64,
}

impl Part {
    /// `start..start + len` of the file at `path`; `len` None: to its end.
    pub fn open(path: &Path, start: u64, len: Option<u64>, write: bool) -> io::Result<Self> {
        let mut file = OpenOptions::new().read(true).write(write).open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        let len = match len {
            Some(len) if start.checked_add(len).is_some_and(|end| end <= size) => len,
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{}: range beyond the end ({size} bytes)", path.display()),
                ))
            }
            None => size.saturating_sub(start),
        };
        Ok(Part {
            file: Arc::new(file),
            start,
            len,
            pos: 0,
        })
    }

    /// `start..start + len` of this range, sharing its file.
    pub fn slice(&self, start: u64, len: u64) -> io::Result<Self> {
        if start.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "partition beyond the end of the disk",
            ));
        }
        Ok(Part {
            file: self.file.clone(),
            start: self.start + start,
            len,
            pos: 0,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    fn check(&self, offset: u64, n: usize) -> io::Result<()> {
        if offset.checked_add(n as u64).is_none_or(|end| end > self.len) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "access beyond the partition",
            ));
        }
        Ok(())
    }

    /// The whole sectors around `len` bytes at absolute `pos`.
    fn sectors(pos: u64, len: usize) -> (u64, usize) {
        let first = pos / SECTOR * SECTOR;
        let end = (pos + len as u64).div_ceil(SECTOR) * SECTOR;
        (first, (end - first) as usize)
    }

    // Disk drivers only take whole sectors: unaligned accesses (the FAT
    // driver's) go through a sector buffer.
    pub fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.check(offset, buf.len())?;
        let pos = self.start + offset;
        let (first, len) = Self::sectors(pos, buf.len());
        if first == pos && len == buf.len() {
            return self.file.read_exact_at(buf, pos);
        }
        let mut tmp = vec![0; len];
        self.file.read_exact_at(&mut tmp, first)?;
        let skip = (pos - first) as usize;
        buf.copy_from_slice(&tmp[skip..skip + buf.len()]);
        Ok(())
    }

    pub fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.check(offset, buf.len())?;
        let pos = self.start + offset;
        let (first, len) = Self::sectors(pos, buf.len());
        if first == pos && len == buf.len() {
            return self.file.write_all_at(buf, pos);
        }
        let mut tmp = vec![0; len];
        self.file.read_exact_at(&mut tmp, first)?;
        let skip = (pos - first) as usize;
        tmp[skip..skip + buf.len()].copy_from_slice(buf);
        self.file.write_all_at(&tmp, first)
    }

    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }
}

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.len.saturating_sub(self.pos) as usize);
        self.read_exact_at(&mut buf[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for Part {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(self.len.saturating_sub(self.pos) as usize);
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "partition full"));
        }
        self.write_all_at(&buf[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Part {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        match new {
            Some(p) => {
                self.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "bad seek")),
        }
    }
}

fn eio(err: io::Error) -> syscall::Error {
    eprintln!("redox-slot: I/O error: {err}");
    syscall::Error::new(syscall::EIO)
}

impl redoxfs::Disk for Part {
    async unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        let offset = block.checked_mul(redoxfs::BLOCK_SIZE).ok_or(syscall::Error::new(syscall::EIO))?;
        self.read_exact_at(buffer, offset).map_err(eio)?;
        Ok(buffer.len())
    }

    async unsafe fn write_at(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        let offset = block.checked_mul(redoxfs::BLOCK_SIZE).ok_or(syscall::Error::new(syscall::EIO))?;
        self.write_all_at(buffer, offset).map_err(eio)?;
        Ok(buffer.len())
    }

    fn size(&mut self) -> syscall::Result<u64> {
        Ok(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unaligned_access() {
        let path = std::env::temp_dir().join(format!("redox-slot-part-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 4096]).unwrap();
        let part = Part::open(&path, 1024, Some(2048), true).unwrap();
        part.write_all_at(b"hello", 510).unwrap();
        let mut buf = [0u8; 9];
        part.read_exact_at(&mut buf, 508).unwrap();
        assert_eq!(&buf, b"\x07\x07hello\x07\x07");
        assert!(part.write_all_at(b"x", 2048).is_err());
        assert!(part.slice(u64::MAX, 1).is_err());
        assert!(part.write_all_at(b"x", u64::MAX).is_err());
        let data = std::fs::read(&path).unwrap();
        assert_eq!(&data[1534..1539], b"hello");
        assert_eq!(data.iter().filter(|&&b| b != 7).count(), 5);
        std::fs::remove_file(&path).unwrap();
    }
}
