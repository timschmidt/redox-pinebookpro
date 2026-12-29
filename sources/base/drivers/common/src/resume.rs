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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// A device with overlapping requests can hold the system awake once
/// per busy interval. Snapshot the absolute resume count under the hold.
/// Compare it with the generation that last finished initialization.
/// A failed attempt to restore a device must not acknowledge the count.
pub struct DevicePower {
    lock: SuspendLock,
    watch: Option<ResumeWatch>,
    state: Arc<Mutex<Activity>>,
}

#[derive(Default)]
struct Activity {
    users: usize,
    guard: Option<SuspendGuard>,
    generation: u64,
}

#[must_use = "retain access until the last device operation is complete"]
pub struct DeviceAccess {
    state: Arc<Mutex<Activity>>,
    generation: u64,
}

impl DevicePower {
    /// Open while the sys scheme is visible. No descriptors are opened
    /// when servicing requests in the null namespace.
    pub fn open() -> io::Result<Self> {
        let lock = SuspendLock::open()?;
        let watch = match ResumeWatch::open() {
            Ok(watch) => Some(watch),
            Err(e) if !lock.supported() && e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self {
            lock,
            watch,
            state: Arc::default(),
        })
    }

    pub fn acquire(&self) -> io::Result<DeviceAccess> {
        let mut state = self.state.lock().unwrap();
        if state.users == 0 {
            let guard = self.lock.hold()?;
            state.generation = match &self.watch {
                Some(watch) => watch.read()?,
                None => 0,
            };
            state.guard = Some(guard);
        } else if !self.lock.supported() {
            // On a kernel with a counter alone, a transition can still
            // happen in the middle of an operation. Do not let a new
            // request reset queues that are in use.
            if let Some(watch) = &self.watch {
                if watch.read()? != state.generation {
                    return Err(io::ErrorKind::ResourceBusy.into());
                }
            }
        }
        state.users = state.users.checked_add(1).ok_or(io::ErrorKind::ResourceBusy)?;
        Ok(DeviceAccess {
            state: self.state.clone(),
            generation: state.generation,
        })
    }
}

impl DeviceAccess {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for DeviceAccess {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.users -= 1;
        if state.users == 0 {
            // Release while serialized with the next acquisition. Otherwise
            // a new user could try to hold an already held descriptor.
            state.guard = None;
        }
    }
}

/// Recovery for a serialized event loop. Every entry point (including a
/// control request or an interrupt that beats the timer) takes access
/// before touching the device. The recovery callback runs with suspend
/// inhibited. On failure the device stays offline until a retry succeeds.
pub struct ResumeGate {
    device: DevicePower,
    ready: u64,
    failed: Option<(u64, Instant)>,
}

impl ResumeGate {
    /// Keep the returned access through initial hardware setup. Drivers
    /// must leave the event loop if initial setup fails.
    pub fn open() -> io::Result<(Self, DeviceAccess)> {
        Self::start(DevicePower::open()?)
    }

    fn start(device: DevicePower) -> io::Result<(Self, DeviceAccess)> {
        let access = device.acquire()?;
        let ready = access.generation();
        Ok((
            Self {
                device,
                ready,
                failed: None,
            },
            access,
        ))
    }

    /// Suppress repeated resets for one second after a failure in this
    /// generation. A later suspend starts a fresh attempt immediately.
    pub fn acquire(
        &mut self,
        restore: impl FnOnce(u64) -> io::Result<()>,
    ) -> io::Result<DeviceAccess> {
        let access = self.device.acquire()?;
        let generation = access.generation();
        if generation != self.ready {
            if self.failed.is_some_and(|(last, when)| {
                generation == last && when.elapsed() < Duration::from_secs(1)
            }) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if let Err(err) = restore(generation) {
                self.failed = Some((generation, Instant::now()));
                return Err(err);
            }
            self.ready = generation;
            self.failed = None;
        }
        Ok(access)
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

    fn scratch(name: &str) -> File {
        let path = std::env::temp_dir().join(format!("power-{name}-{}", std::process::id()));
        let file = File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        file
    }

    fn watched(lock: SuspendLock, file: &File) -> DevicePower {
        DevicePower {
            lock,
            watch: Some(ResumeWatch { file: file.try_clone().unwrap(), last: 0 }),
            state: Arc::default(),
        }
    }

    #[test]
    fn first_event_restores_under_hold_and_retry_keeps_the_generation() {
        let commands = Arc::new(scratch("gate-commands"));
        let count = scratch("gate-count");
        count.write_all_at(b"4\n", 0).unwrap();
        let device = watched(SuspendLock(Some(commands.clone())), &count);
        let (mut gate, initial) = ResumeGate::start(device).unwrap();
        let len = || commands.metadata().unwrap().len();
        assert_eq!(len(), 4);
        assert_eq!(initial.generation(), 4);
        drop(initial);
        drop(gate.acquire(|_| panic!("no suspend")).unwrap());
        assert_eq!(len(), 22);

        count.write_all_at(b"6\n", 0).unwrap();
        let result = gate.acquire(|generation| {
            assert_eq!(len(), 26);
            assert_eq!(generation, 6);
            Err(io::ErrorKind::InvalidData.into())
        });
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert_eq!(len(), 33);
        assert_eq!(gate.ready, 4);
        let result = gate.acquire(|_| panic!("tight retry"));
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(len(), 44);

        gate.failed.as_mut().unwrap().1 -= Duration::from_secs(2);
        let mut restored = false;
        let access = gate
            .acquire(|generation| {
                assert_eq!(generation, 6);
                assert_eq!(len(), 48);
                restored = true;
                Ok(())
            })
            .unwrap();
        assert!(restored);
        assert_eq!(len(), 48);
        drop(access);
        drop(gate.acquire(|_| panic!("already restored")).unwrap());
        assert_eq!(len(), 66);
    }

    #[test]
    fn new_generation_bypasses_backoff_but_unreadable_count_never_grants_access() {
        let count = scratch("gate-new");
        let device = watched(SuspendLock(None), &count);
        count.write_all_at(b"1\n", 0).unwrap();
        let (mut gate, initial) = ResumeGate::start(device).unwrap();
        drop(initial);
        count.write_all_at(b"2\n", 0).unwrap();
        assert!(gate.acquire(|_| Err(io::Error::other("reset"))).is_err());
        count.set_len(0).unwrap();
        assert!(gate.acquire(|_| panic!("unknown generation")).is_err());
        assert_eq!(gate.ready, 1);
        count.write_all_at(b"3\n", 0).unwrap();
        let access = gate
            .acquire(|generation| {
                assert_eq!(generation, 3);
                Ok(())
            })
            .unwrap();
        assert_eq!(access.generation(), 3);
        assert_eq!(gate.ready, 3);
        assert!(gate.failed.is_none());
    }

    #[test]
    fn overlapping_requests_hold_once_and_release_after_the_last_user() {
        let commands = Arc::new(scratch("commands"));
        let count = scratch("count");
        count.write_all_at(b"3\n", 0).unwrap();
        let device = watched(SuspendLock(Some(commands.clone())), &count);
        let first = device.acquire().unwrap();
        let next = device.acquire().unwrap();
        assert_eq!(first.generation(), 3);
        assert_eq!(next.generation(), 3);
        drop(first);
        assert_eq!(commands.metadata().unwrap().len(), 4);
        drop(next);
        count.write_all_at(b"5\n", 0).unwrap();
        let next = device.acquire().unwrap();
        assert_eq!(next.generation(), 5);
        drop(device);
        assert_eq!(commands.metadata().unwrap().len(), 15);
        drop(next);
        let mut bytes = [0; 22];
        commands.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"holdreleaseholdrelease");
    }

    #[test]
    fn counter_error_releases_first_hold_and_next_access_retries() {
        let commands = Arc::new(scratch("retries"));
        let count = scratch("bad-count");
        let device = watched(SuspendLock(Some(commands.clone())), &count);
        assert!(device.acquire().is_err());
        assert_eq!(commands.metadata().unwrap().len(), 11);
        count.write_all_at(b"7\n", 0).unwrap();
        assert_eq!(device.acquire().unwrap().generation(), 7);
        assert_eq!(commands.metadata().unwrap().len(), 22);
    }

    #[test]
    fn concurrent_users_share_the_first_hold() {
        let commands = Arc::new(scratch("threads"));
        let count = scratch("threads-count");
        count.write_all_at(b"8\n", 0).unwrap();
        let device = watched(SuspendLock(Some(commands.clone())), &count);
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let access = device.acquire().unwrap();
                    barrier.wait();
                    assert_eq!(access.generation(), 8);
                });
            }
        });
        assert_eq!(commands.metadata().unwrap().len(), 11);
    }

    #[test]
    fn legacy_generation_change_waits_for_outstanding_users() {
        let count = scratch("legacy");
        count.write_all_at(b"0\n", 0).unwrap();
        let device = watched(SuspendLock(None), &count);
        let active = device.acquire().unwrap();
        count.write_all_at(b"1\n", 0).unwrap();
        assert_eq!(device.acquire().err().unwrap().kind(), io::ErrorKind::ResourceBusy);
        drop(active);
        assert_eq!(device.acquire().unwrap().generation(), 1);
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
