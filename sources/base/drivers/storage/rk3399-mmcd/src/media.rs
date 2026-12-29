//! A handle remains tied to the card seen when its partitions were
//! read. A power cycle invalidates host state, not that association.

use common::resume::{ResumeWatch, SuspendGuard, SuspendLock};
use log::{error, warn};
use syscall::{Error, Result, EIO, ENODEV};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Card {
    pub cid: [u32; 4],
    pub blocks: u64,
    pub sectors: bool,
}

impl Card {
    /// These hosts send ordinary 32-bit CMD17/18/24/25 arguments. SDUC
    /// capacities above 2 TiB require address extension commands as well.
    pub fn check_capacity(&self) -> std::result::Result<(), String> {
        if self.blocks == 0 || self.command_arg(self.blocks - 1, 1).is_none() {
            return Err(format!(
                "{} blocks cannot be addressed with 32-bit {} arguments",
                self.blocks,
                if self.sectors { "sector" } else { "byte" }
            ));
        }
        Ok(())
    }

    /// Check the final block too, including a multiblock transfer whose
    /// first address alone would fit.
    pub fn command_arg(&self, block: u64, count: usize) -> Option<u32> {
        let last = block.checked_add(count.checked_sub(1)? as u64)?;
        if last >= self.blocks {
            return None;
        }
        let stride = if self.sectors {
            1
        } else {
            crate::card::BLOCK_SIZE as u64
        };
        if last > u64::from(u32::MAX) / stride {
            return None;
        }
        Some((block * stride) as u32)
    }
}

#[derive(Default, PartialEq, Eq)]
enum State {
    #[default]
    Ready,
    NeedsReset,
    Replaced,
}

pub struct Recovery {
    lock: SuspendLock,
    watch: Option<ResumeWatch>,
    state: State,
}

impl Recovery {
    /// Keep the first hold through controller setup. Future requests
    /// take the hold before checking the counter, closing the race
    /// between identifying the card and starting DMA.
    pub fn open() -> std::result::Result<(Self, SuspendGuard), String> {
        let lock = SuspendLock::open().map_err(|e| format!("suspend inhibitor: {e}"))?;
        let setup = lock.hold().map_err(|e| format!("suspend hold: {e}"))?;
        let watch = match ResumeWatch::open() {
            Ok(watch) => Some(watch),
            Err(e) if !lock.supported() && e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("resume counter: {e}")),
        };
        if !lock.supported() {
            warn!("MMC: kernel has no suspend inhibitor");
        }
        Ok((
            Self {
                lock,
                watch,
                state: State::Ready,
            },
            setup,
        ))
    }

    pub fn hold(&self) -> Result<SuspendGuard> {
        self.lock.hold().map_err(|err| {
            warn!("MMC: cannot inhibit suspend: {err}");
            Error::new(EIO)
        })
    }

    pub fn replaced(&self) -> bool {
        self.state == State::Replaced
    }

    /// Called after the disk scheme has invalidated all old handles.
    pub fn removed(&mut self) {
        self.state = State::Ready;
    }

    /// A failed reset must be retried before the next transfer, even
    /// though the previous check consumed the generation change.
    pub fn needs_reset(&mut self) -> Result<bool> {
        if self.replaced() {
            return Err(Error::new(ENODEV));
        }
        if let Some(watch) = &mut self.watch {
            if watch.try_resumed().map_err(|_| Error::new(EIO))? != 0 {
                self.state = State::NeedsReset;
            }
        }
        Ok(self.state == State::NeedsReset)
    }

    pub fn verify(
        &mut self,
        name: &str,
        current: &mut Card,
        expected: Card,
        init: std::result::Result<(), String>,
    ) -> Result<()> {
        // Keep the original size visible to the scheme even if init failed
        // halfway. No requests may reach the controller until it recovers.
        let found = std::mem::replace(current, expected);
        if let Err(err) = init {
            warn!("{name}: re-initialization after resume failed: {err}");
            return Err(Error::new(EIO));
        }
        if found != expected {
            error!("{name}: card identity, size or addressing changed during suspend");
            self.state = State::Replaced;
            return Err(Error::new(ENODEV));
        }
        self.state = State::Ready;
        // Re-initialization itself can span another suspend.
        if self.needs_reset()? {
            return Err(Error::new(EIO));
        }
        Ok(())
    }
}
