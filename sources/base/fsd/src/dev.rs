//! A block device with a write-back cache.
//!
//! The disk schemes only take whole, aligned blocks, while the file system
//! crates read and write single sectors or even single bytes. Everything goes
//! through 32 KiB chunks kept in memory. Large aligned transfers that miss the
//! cache go straight to the disk so that copying big files is not slowed down
//! by the cache. Dirty chunks are only written back by `flush_all`, which the
//! file system calls at points where the on-disk state should be consistent.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

const CHUNK: u64 = 32 * 1024;
const MAX_CHUNKS: usize = 512; // 16 MiB
/// Largest transfer sent to the disk in one request when bypassing the cache.
const MAX_DIRECT: u64 = 1024 * 1024;

struct Chunk {
    data: Box<[u8]>,
    dirty: bool,
    stamp: u64,
}

pub struct BlockDev {
    file: File,
    size: u64,
    chunks: HashMap<u64, Chunk>,
    clock: u64,
    read_only: bool,
}

impl BlockDev {
    pub fn open(path: &str, read_only: bool) -> io::Result<Self> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(!read_only)
            .open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        Ok(Self {
            file,
            size,
            chunks: HashMap::new(),
            clock: 0,
            read_only,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    fn chunk_len(&self, idx: u64) -> usize {
        (self.size - idx * CHUNK).min(CHUNK) as usize
    }

    fn disk_read(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(pos))?;
        self.file.read_exact(buf)
    }

    fn disk_write(&mut self, pos: u64, buf: &[u8]) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::from_raw_os_error(syscall::EROFS));
        }
        self.file.seek(SeekFrom::Start(pos))?;
        self.file.write_all(buf)
    }

    fn evict_one(&mut self) -> io::Result<()> {
        let Some((&idx, _)) = self.chunks.iter().min_by_key(|(_, c)| c.stamp) else {
            return Ok(());
        };
        let chunk = self.chunks.remove(&idx).unwrap();
        if chunk.dirty {
            if let Err(err) = self.disk_write(idx * CHUNK, &chunk.data) {
                // Keep it so that a later flush can retry and report the error.
                self.chunks.insert(idx, chunk);
                return Err(err);
            }
        }
        Ok(())
    }

    fn chunk(&mut self, idx: u64) -> io::Result<&mut Chunk> {
        self.clock += 1;
        let stamp = self.clock;
        if !self.chunks.contains_key(&idx) {
            if self.chunks.len() >= MAX_CHUNKS {
                self.evict_one()?;
            }
            let mut data = vec![0u8; self.chunk_len(idx)].into_boxed_slice();
            self.disk_read(idx * CHUNK, &mut data)?;
            self.chunks.insert(
                idx,
                Chunk {
                    data,
                    dirty: false,
                    stamp,
                },
            );
        }
        let chunk = self.chunks.get_mut(&idx).unwrap();
        chunk.stamp = stamp;
        Ok(chunk)
    }

    /// Number of whole chunks from `idx` on that are not cached, limited by
    /// `max` and the transfer size limit.
    fn uncached_run(&self, idx: u64, max: u64) -> u64 {
        let max = max.min(MAX_DIRECT / CHUNK);
        let mut n = 0;
        while n < max && !self.chunks.contains_key(&(idx + n)) {
            n += 1;
        }
        n
    }

    pub fn read_at(&mut self, mut pos: u64, mut buf: &mut [u8]) -> io::Result<()> {
        if pos.checked_add(buf.len() as u64).map_or(true, |end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "read past end of disk"));
        }
        while !buf.is_empty() {
            let idx = pos / CHUNK;
            let off = (pos % CHUNK) as usize;
            if off == 0 && buf.len() as u64 >= CHUNK && self.chunk_len(idx) == CHUNK as usize {
                let run = self.uncached_run(idx, buf.len() as u64 / CHUNK);
                if run > 0 {
                    let len = (run * CHUNK) as usize;
                    let (now, rest) = buf.split_at_mut(len);
                    self.disk_read(pos, now)?;
                    buf = rest;
                    pos += len as u64;
                    continue;
                }
            }
            let chunk = self.chunk(idx)?;
            let n = (chunk.data.len() - off).min(buf.len());
            buf[..n].copy_from_slice(&chunk.data[off..off + n]);
            buf = &mut buf[n..];
            pos += n as u64;
        }
        Ok(())
    }

    pub fn write_at(&mut self, mut pos: u64, mut buf: &[u8]) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::from_raw_os_error(syscall::EROFS));
        }
        if pos.checked_add(buf.len() as u64).map_or(true, |end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write past end of disk"));
        }
        while !buf.is_empty() {
            let idx = pos / CHUNK;
            let off = (pos % CHUNK) as usize;
            if off == 0 && buf.len() as u64 >= CHUNK && self.chunk_len(idx) == CHUNK as usize {
                let run = self.uncached_run(idx, buf.len() as u64 / CHUNK);
                if run > 0 {
                    let len = (run * CHUNK) as usize;
                    self.disk_write(pos, &buf[..len])?;
                    buf = &buf[len..];
                    pos += len as u64;
                    continue;
                }
            }
            let n = {
                let chunk = self.chunk(idx)?;
                let n = (chunk.data.len() - off).min(buf.len());
                chunk.data[off..off + n].copy_from_slice(&buf[..n]);
                chunk.dirty = true;
                n
            };
            buf = &buf[n..];
            pos += n as u64;
        }
        Ok(())
    }

    /// Writes all dirty chunks back, in disk order.
    pub fn flush_all(&mut self) -> io::Result<()> {
        let mut dirty: Vec<u64> = self
            .chunks
            .iter()
            .filter(|(_, c)| c.dirty)
            .map(|(&i, _)| i)
            .collect();
        dirty.sort_unstable();
        for idx in dirty {
            let data = std::mem::take(&mut self.chunks.get_mut(&idx).unwrap().data);
            let res = self.disk_write(idx * CHUNK, &data);
            let chunk = self.chunks.get_mut(&idx).unwrap();
            chunk.data = data;
            res?;
            chunk.dirty = false;
        }
        Ok(())
    }
}

/// A shared handle with its own position, so the file system crate can own
/// one while the daemon keeps another for flushing.
#[derive(Clone)]
pub struct Dev {
    inner: Rc<RefCell<BlockDev>>,
    pos: u64,
}

impl Dev {
    pub fn new(dev: BlockDev) -> Self {
        Self {
            inner: Rc::new(RefCell::new(dev)),
            pos: 0,
        }
    }

    pub fn flush_all(&self) -> io::Result<()> {
        self.inner.borrow_mut().flush_all()
    }

    pub fn size(&self) -> u64 {
        self.inner.borrow().size()
    }

    pub fn read_at(&self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.borrow_mut().read_at(pos, buf)
    }
}

impl Read for Dev {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = self.size();
        let n = (size.saturating_sub(self.pos)).min(buf.len() as u64) as usize;
        self.inner.borrow_mut().read_at(self.pos, &mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for Dev {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.borrow_mut().write_at(self.pos, buf)?;
        self.pos += buf.len() as u64;
        Ok(buf.len())
    }

    /// Deliberately a no-op: the daemon decides when to write back.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Dev {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.size().checked_add_signed(d),
        };
        self.pos = new.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

impl ext4_view::Ext4Read for Dev {
    fn read(
        &mut self,
        start_byte: u64,
        dst: &mut [u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        Ok(self.read_at(start_byte, dst)?)
    }
}
