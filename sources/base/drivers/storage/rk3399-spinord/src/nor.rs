//! SPI NOR flash (`jedec,spi-nor`) with 3-byte addresses: JEDEC ID, read,
//! 4 KiB sector erase and 256-byte page program.
//!
//! Writes go sector by sector: a sector is erased only when the new data
//! needs a bit to go from 0 to 1, only pages that change are programmed,
//! and every written sector is read back.

use std::time::{Duration, Instant};

use common::resume::{ResumeWatch, SuspendGuard, SuspendLock};

use crate::spi::Spi;

const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_READ: u8 = 0x03;
const CMD_WRITE_DISABLE: u8 = 0x04;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_READ_ID: u8 = 0x9f;

const STATUS_BUSY: u8 = 1 << 0;
const STATUS_WEL: u8 = 1 << 1;

pub const SECTOR: usize = 4096;
const PAGE: usize = 256;
const ERASE_TIMEOUT: Duration = Duration::from_secs(2);
const PROGRAM_TIMEOUT: Duration = Duration::from_millis(50);
/// 3-byte addressing reaches 16 MiB.
const MAX_SIZE: usize = 16 << 20;
/// Bytes per read command (one chip-select assertion).
const READ_CHUNK: usize = 64 << 10;

pub struct Nor {
    lock: SuspendLock,
    watch: Option<ResumeWatch>,
    needs_reset: bool,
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
    pub fn probe(cs: u8, open: impl FnOnce() -> Result<Spi, String>) -> Result<Self, String> {
        let lock = SuspendLock::open().map_err(|e| format!("suspend inhibitor: {e}"))?;
        let _guard = lock.hold().map_err(|e| format!("suspend hold: {e}"))?;
        let watch = match ResumeWatch::open() {
            Ok(watch) => Some(watch),
            Err(e) if !lock.supported() && e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("resume counter: {e}")),
        };
        let mut nor = Self {
            lock,
            watch,
            needs_reset: false,
            spi: open()?,
            cs,
            jedec: [0; 3],
            size: 0,
            erased: 0,
            programmed: 0,
        };
        let id = nor.identify()?;
        if id == [0; 3] || id == [0xff; 3] {
            return Err(format!(
                "no flash answers on chip select {cs} (ID {:02x}{:02x}{:02x})",
                id[0], id[1], id[2]
            ));
        }
        if !(0x10..=0x1f).contains(&id[2]) {
            return Err(format!(
                "JEDEC ID {:02x}{:02x}{:02x}: unknown capacity code",
                id[0], id[1], id[2]
            ));
        }
        nor.jedec = id;
        nor.size = (1usize << id[2]).min(MAX_SIZE);
        Ok(nor)
    }

    fn identify(&mut self) -> Result<[u8; 3], String> {
        self.wait_ready(ERASE_TIMEOUT, "controller setup")?;
        let mut id = [0; 3];
        self.spi.transfer(self.cs, &[CMD_READ_ID], &mut id)?;
        Ok(id)
    }

    pub fn contains(&self, addr: usize, len: usize) -> bool {
        addr.checked_add(len).is_some_and(|end| end <= self.size)
    }

    // Acquire before checking the generation. Keep the guard through
    // every command, including WIP polling and sector verification.
    fn begin(&mut self) -> Result<SuspendGuard, String> {
        let guard = self.lock.hold().map_err(|e| format!("suspend hold: {e}"))?;
        if let Some(watch) = &mut self.watch {
            if watch
                .try_resumed()
                .map_err(|e| format!("resume counter: {e}"))?
                != 0
            {
                self.needs_reset = true;
            }
        }
        if self.needs_reset {
            self.spi.restore()?;
            let id = self.identify()?;
            if id != self.jedec {
                return Err(format!(
                    "SPI flash ID changed from {:02x?} to {id:02x?}",
                    self.jedec
                ));
            }
            self.disarm()?;
            self.needs_reset = false;
        }
        Ok(guard)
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

    fn wait_ready(&mut self, timeout: Duration, what: &str) -> Result<u8, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.status()?;
            if status & STATUS_BUSY == 0 {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "flash still busy {} ms after {what}",
                    timeout.as_millis()
                ));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// A lost response to WREN may leave the latch set. An interrupted
    /// program or erase may already have started. Never retry it here.
    fn disarm(&mut self) -> Result<(), String> {
        let status = self.wait_ready(ERASE_TIMEOUT, "an interrupted operation")?;
        if status & STATUS_WEL != 0 {
            self.command(CMD_WRITE_DISABLE, None, &[])?;
            if self.status()? & (STATUS_BUSY | STATUS_WEL) != 0 {
                return Err("write disable did not latch".into());
            }
        }
        Ok(())
    }

    fn write_enable(&mut self) -> Result<(), String> {
        self.command(CMD_WRITE_ENABLE, None, &[])?;
        let s = self.status()?;
        if s & (STATUS_BUSY | STATUS_WEL) != STATUS_WEL {
            return Err(format!(
                "write enable did not latch (status {s:#04x}): write-protected?"
            ));
        }
        Ok(())
    }

    pub fn read(&mut self, addr: usize, buf: &mut [u8]) -> Result<(), String> {
        if !self.contains(addr, buf.len()) {
            return Err("read past the end of the flash".into());
        }
        if buf.is_empty() {
            return Ok(());
        }
        let _guard = self.begin()?;
        let result = self.read_bytes(addr, buf);
        self.needs_reset = result.is_err();
        result
    }

    fn read_bytes(&mut self, addr: usize, buf: &mut [u8]) -> Result<(), String> {
        for (i, chunk) in buf.chunks_mut(READ_CHUNK).enumerate() {
            let a = addr + i * READ_CHUNK;
            let cmd = [CMD_READ, (a >> 16) as u8, (a >> 8) as u8, a as u8];
            self.spi.transfer(self.cs, &cmd, chunk)?;
        }
        Ok(())
    }

    fn modify(
        &mut self,
        cmd: u8,
        addr: usize,
        data: &[u8],
        timeout: Duration,
        what: &str,
    ) -> Result<(), String> {
        let result = (|| {
            self.write_enable()?;
            self.command(cmd, Some(addr), data)?;
            let status = self.wait_ready(timeout, what)?;
            if status & STATUS_WEL != 0 {
                return Err(format!("write enable still latched after {what}"));
            }
            Ok(())
        })();
        if let Err(err) = result {
            let deadline = Instant::now() + timeout;
            if let Err(cleanup) = self.disarm() {
                // If even status reads have failed, keep the suspend hold
                // for a full operation window from the last possible CS edge.
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                return Err(format!("{err}; cannot confirm flash idle: {cleanup}"));
            }
            return Err(err);
        }
        Ok(())
    }

    fn erase_sector(&mut self, addr: usize) -> Result<(), String> {
        self.modify(CMD_SECTOR_ERASE, addr, &[], ERASE_TIMEOUT, "a sector erase")?;
        self.erased += 1;
        Ok(())
    }

    fn program_page(&mut self, addr: usize, data: &[u8]) -> Result<(), String> {
        self.modify(
            CMD_PAGE_PROGRAM,
            addr,
            data,
            PROGRAM_TIMEOUT,
            "a page program",
        )?;
        self.programmed += 1;
        Ok(())
    }

    /// Writes `data` at `addr`, erasing and programming as needed.
    pub fn write(&mut self, addr: usize, data: &[u8]) -> Result<(), String> {
        if !self.contains(addr, data.len()) {
            return Err("write past the end of the flash".into());
        }
        if data.is_empty() {
            return Ok(());
        }
        if self.watch.is_some() && !self.lock.supported() {
            return Err("flash writes need a kernel with suspend inhibition".into());
        }
        let _guard = self.begin()?;
        let result = self.write_sectors(addr, data);
        self.needs_reset = result.is_err();
        result
    }

    fn write_sectors(&mut self, addr: usize, data: &[u8]) -> Result<(), String> {
        let mut done = 0;
        while done < data.len() {
            let at = addr + done;
            let sector = at - at % SECTOR;
            let start = at - sector;
            let n = (SECTOR - start).min(data.len() - done);
            let mut old = vec![0u8; SECTOR];
            self.read_bytes(sector, &mut old)?;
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
                self.read_bytes(sector, &mut check)?;
                if check != new {
                    let bad = check
                        .iter()
                        .zip(&new)
                        .position(|(a, b)| a != b)
                        .unwrap_or(0);
                    return Err(format!("verify failed at {:#x}", sector + bad));
                }
            }
            done += n;
        }
        Ok(())
    }
}
