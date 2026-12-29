//! A handle remains tied to the card seen when its partitions were
//! read. A power cycle invalidates host state, not that association.

use common::resume::ResumeWatch;
use log::{error, warn};
use syscall::{Error, Result, EIO, ENODEV};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Card {
    pub cid: [u32; 4],
    pub blocks: u64,
    pub sectors: bool,
}

#[derive(Default, PartialEq, Eq)]
enum State {
    #[default]
    Ready,
    NeedsReset,
    Replaced,
}

#[derive(Default)]
pub struct Recovery {
    watch: Option<ResumeWatch>,
    state: State,
}

impl Recovery {
    pub fn watch(&mut self, watch: ResumeWatch) {
        self.watch = Some(watch);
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
