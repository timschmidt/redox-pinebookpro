//! A single RGB8 stream with the same active area and line and frame
//! periods as the eDP scanout. The receiver's detailed timing (or CTA
//! VIC 16) determines sync placement inside the blanking intervals.

use crate::controller::{Bus, Controller, Link, Result};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

#[derive(Clone, Copy, Debug)]
pub struct Raster {
    pub htotal: u32,
    pub vtotal: u32,
    pub pixel_khz: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    raster: Raster,
    h_front: u32,
    h_sync: u32,
    v_front: u32,
    v_sync: u32,
    pub positive: u8,
}

impl Raster {
    fn accepts(self, horizontal: u32, vertical: u32, clock: u32) -> bool {
        (WIDTH + 3..=4095).contains(&horizontal)
            && (HEIGHT + 3..=2047).contains(&vertical)
            && (120_000..=165_000).contains(&clock)
            && self.htotal == horizontal
            && self.vtotal == vertical
            && self.pixel_khz.abs_diff(clock) <= clock / 200
    }

    fn detailed(self, d: &[u8]) -> Option<Mode> {
        // No interlace, stereo, border pixels or composite sync.
        if d[17] & 0xf9 != 0x18 || d[15] != 0 || d[16] != 0 {
            return None;
        }
        let high = |lo: u8, hi: u8| u32::from(lo) | u32::from(hi) << 8;
        let width = high(d[2], d[4] >> 4);
        let height = high(d[5], d[7] >> 4);
        let hblank = high(d[3], d[4] & 15);
        let vblank = high(d[6], d[7] & 15);
        let clock = u32::from(u16::from_le_bytes([d[0], d[1]])) * 10;
        if width != WIDTH
            || height != HEIGHT
            || !self.accepts(width + hblank, height + vblank, clock)
        {
            return None;
        }
        let h_front = high(d[8], d[11] >> 6);
        let h_sync = high(d[9], (d[11] >> 4) & 3);
        let v_front = u32::from((d[10] >> 4) | ((d[11] & 12) << 2));
        let v_sync = u32::from((d[10] & 15) | ((d[11] & 3) << 4));
        if [h_front, h_sync, v_front, v_sync].contains(&0)
            || h_front + h_sync >= hblank
            || v_front + v_sync >= vblank
        {
            return None;
        }
        Some(Mode {
            raster: self,
            h_front,
            h_sync,
            v_front,
            v_sync,
            positive: (d[17] >> 1) & 3,
        })
    }

    fn cta(self, data: &[u8; 128]) -> Result<Option<Mode>> {
        if data[0] != 2 || data[1] < 3 || data[2] == 0 {
            return Ok(None);
        }
        let end = usize::from(data[2]);
        if !(4..=127).contains(&end) {
            return Err("invalid CTA data block boundary".into());
        }
        let mut i = 4;
        let mut vic16 = false;
        while i < end {
            let tag = data[i];
            i += 1;
            let next = i + usize::from(tag & 31);
            if next > end {
                return Err("truncated CTA data block".into());
            }
            if tag >> 5 == 2 {
                vic16 |= data[i..next].iter().any(|v| matches!(v, 16 | 144));
            }
            i = next;
        }
        if let Some(mode) = data[end..127]
            .chunks_exact(18)
            .find_map(|d| self.detailed(d))
        {
            return Ok(Some(mode));
        }
        if vic16 && self.accepts(2200, 1125, 148_500) {
            return Ok(Some(Mode {
                raster: self,
                h_front: 88,
                h_sync: 44,
                v_front: 4,
                v_sync: 5,
                positive: 3,
            }));
        }
        Ok(None)
    }

    pub fn select(
        self,
        base: &[u8; 128],
        mut read: impl FnMut(u8) -> Result<[u8; 128]>,
    ) -> Result<Mode> {
        if base[18] != 1 || base[20] & 0x80 == 0 || (base[19] >= 4 && base[20] & 0x70 == 0x10) {
            return Err("expected a digital RGB8 display".into());
        }
        if let Some(mode) = base[54..126]
            .chunks_exact(18)
            .find_map(|d| self.detailed(d))
        {
            return Ok(mode);
        }
        // Keep a bogus extension count from holding a connector indefinitely.
        for n in 1..=base[126].min(4) {
            if let Some(mode) = self.cta(&read(n)?)? {
                return Ok(mode);
            }
        }
        Err("sink advertises no compatible 1080p timing".into())
    }
}

/// Pick an even transfer unit of 32–64 symbols. Reserve four symbols
/// for stuffing and keep the fractional utilization in [0.1, 0.85].
fn allocation(pixel_khz: u32, link: Link) -> Result<(u32, u32)> {
    if !matches!(link.symbol_khz, 162_000 | 270_000 | 540_000) || !matches!(link.lanes, 1 | 2) {
        return Err("unsupported link configuration".into());
    }
    let capacity = u64::from(link.lanes) * u64::from(link.symbol_khz);
    let clock = u64::from(pixel_khz);
    for unit in (32..=64u64).step_by(2) {
        let scaled = unit * clock * 3 * 1000 / capacity;
        let valid = scaled / 1000;
        if !(2..=unit - 4).contains(&valid) || !(100..=850).contains(&(scaled % 1000)) {
            continue;
        }
        let pipeline = (clock * (valid + 1) + u64::from(link.symbol_khz)) / capacity;
        let fifo = (valid + 1) / 3 + 2;
        if fifo > pipeline {
            return Ok((
                (0x8000 | unit << 8 | valid) as u32,
                (fifo - pipeline) as u32,
            ));
        }
    }
    Err("trained link cannot carry RGB8 at the panel clock".into())
}

impl Mode {
    pub fn configure<B: Bus>(self, tx: &mut Controller<B>, link: Link) -> Result<()> {
        let raster = self.raster;
        let (unit, fifo) = allocation(raster.pixel_khz, link)?;
        let h_start = raster.htotal - WIDTH - self.h_front;
        let v_start = raster.vtotal - HEIGHT - self.v_front;
        let neg_h = u32::from(self.positive & 1 == 0);
        let neg_v = u32::from(self.positive & 2 == 0);
        let pair = |hi: u32, lo: u32| (hi << 16) | lo;
        // MSA: totals, start after sync, active area, pulse and polarity.
        // Use the live pixel clock for TU sizing, not the rounded EDID clock.
        tx.send(12, &[0])?;
        for (reg, value) in [
            (0x0b00, 1 << 13),
            (0x0b10, 0), // progressive VIF
            (0x2208, unit),
            (0x2254, fifo),
            (0x220c, 0x102),
            (0x2210, (neg_h << 1) | neg_v),
            (0x2278, pair(self.h_front, h_start - self.h_sync)),
            (0x227c, WIDTH * 3),
            (0x2280, pair(h_start, raster.htotal)),
            (0x2284, pair(WIDTH, self.h_sync | (neg_h << 15))),
            (0x2288, pair(v_start, raster.vtotal)),
            (0x228c, pair(HEIGHT, self.v_sync | (neg_v << 15))),
            (0x2290, 32),
            (0x2294, 1), // RGB, 8 bpc, single stream
            (0x22b0, pair(WIDTH, self.h_sync)),
            (0x22b4, pair(v_start, HEIGHT)),
            (0x22b8, raster.vtotal),
        ] {
            tx.write_reg(reg, value)?;
        }
        // Clear the interlace indicator in VB-ID without changing the other fields.
        tx.send(8, &[0x22, 0x58, 2, 1, 0, 0, 0, 0])
    }
}
