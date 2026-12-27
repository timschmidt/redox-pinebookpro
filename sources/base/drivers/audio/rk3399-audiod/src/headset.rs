//! Bluetooth hands-free headsets. While something records and a headset is
//! connected for hands-free (`/scheme/bluetooth/voice` opens), its
//! microphone replaces the built-in one and playback goes to its speaker,
//! as a laptop switches to a headset for a call.
//!
//! Voice is 16-bit mono at 8 kHz; the system's audio is 16-bit stereo at
//! 44.1 kHz, so the microphone is upsampled (linear interpolation) and
//! playback is mixed down and decimated (averaging).

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VOICE: &str = "/scheme/bluetooth/voice";
const VOICE_RATE: f64 = 8_000.0;
const RATE: f64 = 44_100.0;
const FRAME: usize = 4;

/// Recorded audio (16-bit stereo at 44.1 kHz) waiting for readers.
pub struct Ring {
    buf: Vec<u8>,
    /// Bytes added since the ring was created.
    pub total: u64,
}

impl Ring {
    fn new(len: usize) -> Self {
        Self { buf: vec![0; len], total: 0 }
    }

    fn push(&mut self, bytes: &[u8]) {
        let len = self.buf.len();
        for (i, &b) in bytes.iter().enumerate() {
            self.buf[(self.total as usize + i) % len] = b;
        }
        self.total += bytes.len() as u64;
    }

    /// Like the codec's capture ring: whole frames after `pos`, 0 until at
    /// least `min` bytes (or `buf`, if smaller) are there; a reader more than
    /// half a ring behind skips ahead.
    pub fn read(&self, pos: &mut u64, buf: &mut [u8], min: usize) -> usize {
        let len = self.buf.len();
        if self.total - *pos > (len / 2) as u64 {
            *pos = self.total - (len / 4) as u64;
        }
        let available = (self.total - *pos) as usize;
        if available < buf.len().min(min) {
            return 0;
        }
        let n = available.min(buf.len()) & !(FRAME - 1);
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            *byte = self.buf[(*pos as usize + i) % len];
        }
        *pos += n as u64;
        n
    }
}

/// 8 kHz mono to 44.1 kHz stereo.
#[derive(Default)]
struct Upsampler {
    prev: i16,
    /// Position of the next output sample between `prev` (0) and the next
    /// input sample (1).
    frac: f64,
}

impl Upsampler {
    fn push(&mut self, sample: i16, out: &mut Vec<u8>) {
        while self.frac < 1.0 {
            let s = f64::from(self.prev) + (f64::from(sample) - f64::from(self.prev)) * self.frac;
            let s = (s.round() as i16).to_le_bytes();
            out.extend_from_slice(&[s[0], s[1], s[0], s[1]]);
            self.frac += VOICE_RATE / RATE;
        }
        self.frac -= 1.0;
        self.prev = sample;
    }
}

/// 44.1 kHz stereo to 8 kHz mono.
#[derive(Default)]
struct Downsampler {
    sum: i64,
    count: i64,
    phase: f64,
}

impl Downsampler {
    fn feed(&mut self, stereo: &[u8], out: &mut Vec<u8>) {
        for frame in stereo.chunks_exact(FRAME) {
            let l = i16::from_le_bytes([frame[0], frame[1]]);
            let r = i16::from_le_bytes([frame[2], frame[3]]);
            self.sum += i64::from(l) + i64::from(r);
            self.count += 2;
            self.phase += VOICE_RATE / RATE;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
                out.extend_from_slice(&((self.sum / self.count) as i16).to_le_bytes());
                self.sum = 0;
                self.count = 0;
            }
        }
    }
}

pub struct Headset {
    speaker: File,
    pub mic: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    down: Downsampler,
}

impl Headset {
    /// Opens the voice link, if a hands-free headset is connected.
    pub fn open(ring_len: usize) -> Option<Self> {
        let speaker = OpenOptions::new().write(true).open(VOICE).ok()?;
        let mic_file = File::open(VOICE).ok()?;
        let mic = Arc::new(Mutex::new(Ring::new(ring_len)));
        let stop = Arc::new(AtomicBool::new(false));
        let (ring, done) = (Arc::clone(&mic), Arc::clone(&stop));
        std::thread::Builder::new()
            .name("headset-mic".into())
            .spawn(move || read_mic(mic_file, &ring, &done))
            .ok()?;
        Some(Self { speaker, mic, stop, down: Downsampler::default() })
    }

    /// Sends a block of playback to the headset's speaker. Before the voice
    /// link is up (and after it went down) the driver refuses it; that is
    /// fine, the headset then hears nothing.
    pub fn play(&mut self, stereo: &[u8]) {
        let mut voice = Vec::with_capacity(stereo.len() / 20 + 2);
        self.down.feed(stereo, &mut voice);
        let _ = self.speaker.write_all(&voice);
    }
}

impl Drop for Headset {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Fills `ring` from the headset's microphone, padding with silence so the
/// recording keeps real time while the link is set up or the headset sends
/// nothing.
fn read_mic(mut file: File, ring: &Mutex<Ring>, stop: &AtomicBool) {
    let start = Instant::now();
    let mut up = Upsampler::default();
    let mut buf = [0u8; 320];
    let mut out = Vec::new();
    // Silence is added only once the stream is this far behind real time.
    let slack = (RATE as u64 / 10) * FRAME as u64;
    while !stop.load(Ordering::Relaxed) {
        // The driver returns within 200 ms, with nothing if no voice came.
        let n = file.read(&mut buf).unwrap_or(0);
        out.clear();
        for s in buf[..n & !1].chunks_exact(2) {
            up.push(i16::from_le_bytes([s[0], s[1]]), &mut out);
        }
        let mut ring = ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.push(&out);
        let due = (start.elapsed().as_secs_f64() * RATE) as u64 * FRAME as u64;
        if ring.total + slack < due {
            let pad = (due - slack - ring.total) as usize & !(FRAME - 1);
            ring.push(&vec![0; pad]);
        }
        drop(ring);
        if n == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsampling_keeps_the_rate_and_level() {
        let mut up = Upsampler::default();
        let mut out = Vec::new();
        for _ in 0..8000 {
            up.push(1000, &mut out);
        }
        let frames = out.len() / FRAME;
        assert!((44_099..=44_101).contains(&frames), "{frames}");
        let last = i16::from_le_bytes([out[out.len() - 2], out[out.len() - 1]]);
        assert_eq!(last, 1000);
    }

    #[test]
    fn downsampling_keeps_the_rate_and_mixes_channels() {
        let mut down = Downsampler::default();
        let mut out = Vec::new();
        let frame = [1000i16.to_le_bytes(), 3000i16.to_le_bytes()].concat();
        let second: Vec<u8> = frame.iter().copied().cycle().take(44_100 * FRAME).collect();
        down.feed(&second, &mut out);
        let samples = out.len() / 2;
        assert!((7_999..=8_000).contains(&samples), "{samples}");
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), 2000);
    }

    #[test]
    fn ring_reads_whole_frames_and_skips_ahead() {
        let mut ring = Ring::new(64);
        let mut pos = 0;
        let mut buf = [0u8; 16];
        assert_eq!(ring.read(&mut pos, &mut buf, 8), 0);
        ring.push(&[1; 10]);
        assert_eq!(ring.read(&mut pos, &mut buf, 8), 8);
        ring.push(&[2; 60]);
        // 62 bytes behind in a 64-byte ring: skip to a quarter ring back.
        assert_eq!(ring.read(&mut pos, &mut buf, 8), 16);
        assert_eq!(pos, ring.total);
    }
}
