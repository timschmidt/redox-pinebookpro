//! Noticing a system suspend.
//!
//! On RK3399 the firmware powers most peripheral domains down during
//! suspend-to-RAM, so a driver's hardware comes back at reset defaults. The
//! kernel counts completed suspends in `/scheme/sys/resume_count`; a driver
//! opens a [`ResumeWatch`] before entering the null namespace and asks it
//! whether a suspend happened since the last check (one `pread`).

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

pub struct ResumeWatch {
    file: File,
    last: u64,
}

impl ResumeWatch {
    pub const PATH: &'static str = "/scheme/sys/resume_count";

    pub fn open() -> io::Result<Self> {
        let file = File::open(Self::PATH)?;
        let mut this = Self { file, last: 0 };
        this.last = this.read()?;
        Ok(this)
    }

    fn read(&self) -> io::Result<u64> {
        let mut buf = [0u8; 24];
        let n = self.file.read_at(&mut buf, 0)?;
        std::str::from_utf8(&buf[..n])
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad resume_count"))
    }

    /// The number of suspends since the last call (0 if none, or if the
    /// count cannot be read).
    pub fn resumed(&mut self) -> u64 {
        match self.read() {
            Ok(now) if now != self.last => {
                let n = now.wrapping_sub(self.last);
                self.last = now;
                n
            }
            _ => 0,
        }
    }
}
