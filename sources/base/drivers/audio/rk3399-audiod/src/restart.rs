//! Restore both streams without releasing memory still owned by DMA.

use crate::hw::Hw;
use crate::pl330::Pl330;

pub struct Channel<'a> {
    pub dma: &'a Pl330,
    pub program: u32,
    pub ring: &'a mut [u8],
}

fn stop(tx: &Channel, rx: Option<&Channel>) -> Result<(), String> {
    // Attempt both even if the first channel is stuck.
    let playback = tx.dma.stop();
    if let Some(rx) = rx {
        rx.dma.stop()?;
    }
    playback
}

/// The caller keeps both mappings and both programs on any error.
/// Only publish the new stream positions after this function succeeds.
pub fn restart(
    hw: &Hw,
    tx: Channel,
    mut rx: Option<Channel>,
    recording: bool,
) -> Result<(), String> {
    hw.i2s_stop();
    stop(&tx, rx.as_ref())?;
    hw.codec_init()?;
    hw.i2s_init()?;

    // Flush stale samples before the first DMAGO. Keep the microphone
    // disabled until the capture program is running.
    tx.ring.fill(0);
    if let Some(rx) = rx.as_mut() {
        rx.ring.fill(0);
    }
    let start = || {
        tx.dma.start(tx.program)?;
        if let Some(rx) = &rx {
            rx.dma.start(rx.program)?;
            if recording {
                hw.set_capture_enabled(true)?;
            }
        }
        Ok(())
    };
    if let Err(err) = start() {
        if recording {
            let _ = hw.set_capture_enabled(false);
        }
        stop(&tx, rx.as_ref())?;
        return Err(err);
    }
    hw.i2s_start();
    Ok(())
}
