use alloc::vec::Vec;
use core::slice;
use redoxfs::{BLOCK_SIZE, Disk, RECORD_SIZE};
use std::proto::Protocol;
use syscall::{EINVAL, EIO, Error, Result};
use uefi::block_io::BlockIo as UefiBlockIo;
use uefi::guid::Guid;

pub enum DiskOrFileEfi {
    Disk(DiskEfi),
    File(Vec<u8>),
}

impl redoxfs::Disk for DiskOrFileEfi {
    unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        unsafe {
            match self {
                DiskOrFileEfi::Disk(disk_efi) => disk_efi.read_at(block, buffer),
                DiskOrFileEfi::File(data) => {
                    buffer.copy_from_slice(
                        &data[(block * redoxfs::BLOCK_SIZE) as usize
                            ..(block * redoxfs::BLOCK_SIZE) as usize + buffer.len()],
                    );
                    Ok(buffer.len())
                }
            }
        }
    }

    unsafe fn write_at(&mut self, _block: u64, _buffer: &[u8]) -> syscall::Result<usize> {
        unreachable!()
    }

    fn size(&mut self) -> syscall::Result<u64> {
        unreachable!()
    }
}

/// Bytes read at once when single blocks are read one after another (the
/// header ring): each firmware read costs milliseconds, whatever its size.
const READ_AHEAD: usize = 256 * 1024;

pub struct DiskEfi(
    pub &'static mut UefiBlockIo,
    &'static mut [u8],
    ReadAhead,
);

#[derive(Default)]
struct ReadAhead {
    buf: Option<&'static mut [u8]>,
    /// First block in buf and number of valid blocks.
    start: u64,
    blocks: u64,
    /// Block after the last single-block read.
    next: u64,
}

impl Protocol<UefiBlockIo> for DiskEfi {
    fn guid() -> Guid {
        UefiBlockIo::GUID
    }

    fn new(inner: &'static mut UefiBlockIo) -> Self {
        // Hack to get aligned buffer
        let block = unsafe {
            let ptr = super::alloc_zeroed_page_aligned(RECORD_SIZE as usize);
            slice::from_raw_parts_mut(ptr, RECORD_SIZE as usize)
        };

        Self(inner, block, ReadAhead::default())
    }
}

impl DiskEfi {
    /// Read `len` bytes at `block` into `ptr` (aligned as the device needs).
    unsafe fn read_raw(&mut self, block: u64, len: usize, ptr: *mut u8) -> uefi::status::Status {
        let block_size = self.0.Media.BlockSize as u64;
        let lba = block * BLOCK_SIZE / block_size;
        let t0 = crate::timer_ticks().0;
        let status = (self.0.ReadBlocks)(self.0, self.0.Media.MediaId, lba, len, ptr);
        let reads = unsafe { &mut *(&raw mut crate::DISK_READS) };
        reads[0] += 1;
        reads[1] += len as u64;
        reads[2] += crate::timer_ticks().0 - t0;
        status
    }

    /// Serve a single-block read from the read-ahead buffer, filling it when
    /// this read follows the previous one. False: read it directly.
    unsafe fn read_ahead(&mut self, block: u64, buffer: &mut [u8]) -> bool {
        let bs = BLOCK_SIZE as usize;
        let ra = &self.2;
        let hit = ra.buf.is_some() && block >= ra.start && block < ra.start + ra.blocks;
        if !hit {
            if block != self.2.next {
                self.2.next = block + 1;
                return false;
            }
            if self.2.buf.is_none() {
                let ptr = super::alloc_zeroed_page_aligned(READ_AHEAD);
                self.2.buf = Some(unsafe { slice::from_raw_parts_mut(ptr, READ_AHEAD) });
            }
            let ptr = self.2.buf.as_mut().unwrap().as_mut_ptr();
            // Past the end of the device the read fails: read directly.
            if !unsafe { self.read_raw(block, READ_AHEAD, ptr) }.is_success() {
                self.2.blocks = 0;
                self.2.next = block + 1;
                return false;
            }
            self.2.start = block;
            self.2.blocks = (READ_AHEAD / bs) as u64;
        }
        let off = (block - self.2.start) as usize * bs;
        buffer.copy_from_slice(&self.2.buf.as_ref().unwrap()[off..off + buffer.len()]);
        self.2.next = block + 1;
        true
    }
}

impl Disk for DiskEfi {
    unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize> {
        unsafe {
            // Optimization for live disks
            if let Some(live) = crate::LIVE_OPT {
                if block >= live.0 {
                    let start = ((block - live.0) * BLOCK_SIZE) as usize;
                    let end = start + buffer.len();
                    if end <= live.1.len() {
                        buffer.copy_from_slice(&live.1[start..end]);
                        return Ok(buffer.len());
                    }
                }
            }

            if buffer.len() <= BLOCK_SIZE as usize && self.read_ahead(block, buffer) {
                return Ok(buffer.len());
            }

            // Use aligned buffer if necessary
            let mut ptr = buffer.as_mut_ptr();
            if self.0.Media.IoAlign != 0 {
                if (ptr as usize) % (self.0.Media.IoAlign as usize) != 0 {
                    if buffer.len() <= self.1.len() {
                        ptr = self.1.as_mut_ptr();
                    } else {
                        println!(
                            "DiskEfi::read_at 0x{:X} requires alignment, ptr = 0x{:p}, len = 0x{:x}",
                            block,
                            ptr,
                            buffer.len()
                        );
                        return Err(Error::new(EINVAL));
                    }
                }
            }

            match self.read_raw(block, buffer.len(), ptr) {
                status if status.is_success() => {
                    // Copy to original buffer if using aligned buffer
                    if ptr != buffer.as_mut_ptr() {
                        let (left, _) = self.1.split_at(buffer.len());
                        buffer.copy_from_slice(left);
                    }
                    Ok(buffer.len())
                }
                err => {
                    println!("DiskEfi::read_at 0x{:X} failed: {:?}", block, err);
                    Err(Error::new(EIO))
                }
            }
        }
    }

    unsafe fn write_at(&mut self, block: u64, _buffer: &[u8]) -> Result<usize> {
        println!("DiskEfi::write_at 0x{:X} not implemented", block);
        Err(Error::new(EIO))
    }

    fn size(&mut self) -> Result<u64> {
        println!("DiskEfi::size not implemented");
        Err(Error::new(EIO))
    }
}
