//! SPI NOR flash (`jedec,spi-nor`) with 3-byte addresses: JEDEC ID, read,
//! 4 KiB sector erase and 256-byte page program.
//!
//! Writes go sector by sector: a sector is erased only when the new data
//! needs a bit to go from 0 to 1, only pages that change are programmed,
//! and every written sector is read back.

use std::time::{Duration, Instant};

use crate::spi::Spi;

const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_READ: u8 = 0x03;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_READ_ID: u8 = 0x9f;

const STATUS_BUSY: u8 = 1 << 0;
const STATUS_WEL: u8 = 1 << 1;

pub const SECTOR: usize = 4096;
const PAGE: usize = 256;
/// 3-byte addressing reaches 16 MiB.
const MAX_SIZE: usize = 16 << 20;
/// Bytes per read command (one chip-select assertion).
const READ_CHUNK: usize = 64 << 10;

pub struct Nor {
    spi: Spi,
    cs: u8,
    pub jedec: [u8; 3],
    pub size: usize,
    /// Sectors erased and pages programmed since start.
    pub erased: u64,
    pub programmed: u64,
}

fn manufacturer(id: u8) -> &'static str {
    match id {
        0xc8 => "GigaDevice",
        0xef => "Winbond",
        0xc2 => "Macronix",
        0x20 => "Micron/XMC",
        0x1c => "EON",
        0x9d => "ISSI",
        0x0b => "XTX",
        _ => "unknown",
    }
}

impl Nor {
    pub fn probe(mut spi: Spi, cs: u8) -> Result<Self, String> {
        let mut id = [0u8; 3];
        spi.transfer(cs, &[CMD_READ_ID], &mut id)?;
        if id == [0; 3] || id == [0xff; 3] {
            return Err(format!("no flash answers on chip select {cs} (ID {:02x}{:02x}{:02x})", id[0], id[1], id[2]));
        }
        if !(0x10..=0x1f).contains(&id[2]) {
            return Err(format!("JEDEC ID {:02x}{:02x}{:02x}: unknown capacity code", id[0], id[1], id[2]));
        }
        let size = (1usize << id[2]).min(MAX_SIZE);
        Ok(Self { spi, cs, jedec: id, size, erased: 0, programmed: 0 })
    }

    pub fn describe(&self) -> String {
        format!(
            "jedec={:02x}{:02x}{:02x}\nmanufacturer={}\nsize={}\nsector={SECTOR}\nclock={}\nfifo={}\nerased_sectors={}\nprogrammed_pages={}\n",
            self.jedec[0],
            self.jedec[1],
            self.jedec[2],
            manufacturer(self.jedec[0]),
            self.size,
            self.spi.hz,
            self.spi.fifo_depth(),
            self.erased,
            self.programmed
        )
    }

    fn command(&mut self, cmd: u8, addr: Option<usize>, data: &[u8]) -> Result<(), String> {
        let mut tx = vec![cmd];
        if let Some(a) = addr {
            tx.extend_from_slice(&[(a >> 16) as u8, (a >> 8) as u8, a as u8]);
        }
        tx.extend_from_slice(data);
        self.spi.transfer(self.cs, &tx, &mut [])
    }

    fn status(&mut self) -> Result<u8, String> {
        let mut s = [0u8];
        self.spi.transfer(self.cs, &[CMD_READ_STATUS], &mut s)?;
        Ok(s[0])
    }

    fn wait_ready(&mut self, timeout: Duration, what: &str) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.status()? & STATUS_BUSY == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("flash still busy {} ms after {what}", timeout.as_millis()));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn write_enable(&mut self) -> Result<(), String> {
        self.command(CMD_WRITE_ENABLE, None, &[])?;
        let s = self.status()?;
        if s & STATUS_WEL == 0 {
            return Err(format!("write enable did not latch (status {s:#04x}): write-protected?"));
        }
        Ok(())
    }

    pub fn read(&mut self, addr: usize, buf: &mut [u8]) -> Result<(), String> {
        if addr + buf.len() > self.size {
            return Err("read past the end of the flash".into());
        }
        for (i, chunk) in buf.chunks_mut(READ_CHUNK).enumerate() {
            let a = addr + i * READ_CHUNK;
            let cmd = [CMD_READ, (a >> 16) as u8, (a >> 8) as u8, a as u8];
            self.spi.transfer(self.cs, &cmd, chunk)?;
        }
        Ok(())
    }

    fn erase_sector(&mut self, addr: usize) -> Result<(), String> {
        self.write_enable()?;
        self.command(CMD_SECTOR_ERASE, Some(addr), &[])?;
        self.wait_ready(Duration::from_secs(2), "a sector erase")?;
        self.erased += 1;
        Ok(())
    }

    fn program_page(&mut self, addr: usize, data: &[u8]) -> Result<(), String> {
        self.write_enable()?;
        self.command(CMD_PAGE_PROGRAM, Some(addr), data)?;
        self.wait_ready(Duration::from_millis(50), "a page program")?;
        self.programmed += 1;
        Ok(())
    }

    /// Writes `data` at `addr`, erasing and programming as needed.
    pub fn write(&mut self, addr: usize, data: &[u8]) -> Result<(), String> {
        if addr + data.len() > self.size {
            return Err("write past the end of the flash".into());
        }
        let mut done = 0;
        while done < data.len() {
            let at = addr + done;
            let sector = at - at % SECTOR;
            let start = at - sector;
            let n = (SECTOR - start).min(data.len() - done);
            let mut old = vec![0u8; SECTOR];
            self.read(sector, &mut old)?;
            let mut new = old.clone();
            new[start..start + n].copy_from_slice(&data[done..done + n]);
            if new != old {
                // Programming only clears bits.
                if old.iter().zip(&new).any(|(o, n)| n & !o != 0) {
                    self.erase_sector(sector)?;
                    old.fill(0xff);
                }
                for p in (0..SECTOR).step_by(PAGE) {
                    if new[p..p + PAGE] != old[p..p + PAGE] {
                        self.program_page(sector + p, &new[p..p + PAGE])?;
                    }
                }
                let mut check = vec![0u8; SECTOR];
                self.read(sector, &mut check)?;
                if check != new {
                    let bad = check.iter().zip(&new).position(|(a, b)| a != b).unwrap_or(0);
                    return Err(format!("verify failed at {:#x}", sector + bad));
                }
            }
            done += n;
        }
        Ok(())
    }
}
