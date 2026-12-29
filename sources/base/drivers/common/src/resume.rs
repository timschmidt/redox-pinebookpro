//! Noticing a system suspend.
//!
//! On RK3399 the firmware powers most peripheral domains down during
//! suspend-to-RAM, so a driver's hardware comes back at reset defaults. The
//! kernel counts completed suspends in `/scheme/sys/resume_count`; a driver
//! opens a [`ResumeWatch`] before entering the null namespace and asks it
//! whether a suspend happened since the last check (one `pread`).

use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::sync::Arc;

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

    /// Count new suspend cycles without losing read errors. Drivers
    /// which cannot safely touch a device of unknown state can stop
    /// the request and check again later. An error leaves the previous
    /// count intact.
    pub fn try_resumed(&mut self) -> io::Result<u64> {
        let now = self.read()?;
        let n = now.wrapping_sub(self.last);
        self.last = now;
        Ok(n)
    }

    /// The number of suspends since the last call (0 if none, or if the
    /// count cannot be read).
    pub fn resumed(&mut self) -> u64 {
        self.try_resumed().unwrap_or(0)
    }
}

/// Open before entering the null namespace. Use a separate file for
/// each independently active driver or queue. Older kernels have no
/// inhibitor file, so retain generation checks on every kernel.
pub struct SuspendLock(Option<Arc<File>>);

#[must_use = "dropping the guard permits suspend again"]
pub struct SuspendGuard(Option<Arc<File>>);

fn command(mut file: &File, bytes: &[u8]) -> io::Result<()> {
    loop {
        match file.write(bytes) {
            Ok(n) if n == bytes.len() => return Ok(()),
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

impl SuspendLock {
    pub fn open() -> io::Result<Self> {
        Self::open_path("/scheme/sys/suspend_inhibit")
    }

    fn open_path(path: &str) -> io::Result<Self> {
        match File::options().write(true).open(path) {
            Ok(file) => Ok(Self(Some(Arc::new(file)))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self(None)),
            Err(e) => Err(e),
        }
    }

    pub fn supported(&self) -> bool {
        self.0.is_some()
    }

    /// Acquire before reading resume_count, and retain through the last
    /// device access. The kernel never waits for drivers. If parking is
    /// already underway, allow its caller to finish and release the gate.
    pub fn hold(&self) -> io::Result<SuspendGuard> {
        if let Some(file) = &self.0 {
            let mut attempts = 0;
            loop {
                match command(file, b"hold") {
                    Err(e) if e.kind() == io::ErrorKind::ResourceBusy && attempts < 1000 => {
                        attempts += 1;
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    result => {
                        result?;
                        break;
                    }
                }
            }
        }
        Ok(SuspendGuard(self.0.clone()))
    }
}

impl Drop for SuspendGuard {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            if let Err(e) = command(file, b"release") {
                // Do not panic on an error path. Last close also releases.
                let _ = writeln!(io::stderr(), "failed to release suspend inhibitor: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_control_means_a_legacy_kernel() {
        let lock = SuspendLock::open_path("/dev/null/missing").err().unwrap();
        assert_ne!(lock.kind(), io::ErrorKind::NotFound);
        let lock = SuspendLock::open_path("/scheme/sys/nonexistent-inhibitor-test").unwrap();
        assert!(!lock.supported());
        drop(lock.hold().unwrap());
    }

    #[test]
    fn an_unreadable_count_does_not_acknowledge_a_resume() {
        let path = std::env::temp_dir().join(format!("resume-watch-{}", std::process::id()));
        let file = File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut watch = ResumeWatch { file, last: 10 };
        assert!(watch.try_resumed().is_err());
        watch.file.write_all_at(b"?\n", 0).unwrap();
        assert_eq!(watch.resumed(), 0);
        watch.file.write_all_at(b"12\n", 0).unwrap();
        assert_eq!(watch.try_resumed().unwrap(), 2);
        assert_eq!(watch.try_resumed().unwrap(), 0);
        watch.last = u64::MAX;
        assert_eq!(watch.try_resumed().unwrap(), 13);
    }
}
