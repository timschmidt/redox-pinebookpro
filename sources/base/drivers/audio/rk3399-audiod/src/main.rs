//! Pinebook Pro audio driver: ES8316 codec on I2C1, fed by the RK3399 I2S1
//! controller through a cyclic PL330 DMA program.
//!
//! Serves `/scheme/audiohw` like ihdad: audiod writes blocks of
//! `audiod::SUB_BUFF_SIZE` bytes (512 frames of 16-bit stereo at 44.1 kHz).
//! The DMA loops over a ring of `BLOCKS` such blocks; a write blocks while
//! the ring is full. Played blocks are zeroed, so an underrun is silence.
//! There is no interrupt: a 5 ms timer polls the DMA position while audio
//! is active; when idle the timer slows to 1 s (headphone detection).
//!
//! Capture: a second PL330 channel loops the I2S1 receive FIFO into
//! another ring. Each handle opened on `capture` reads the microphone as
//! 16-bit stereo at 44.1 kHz from the moment it was opened (the ES8316 ADC
//! is mono; both channels carry it); a reader that falls more than half a
//! ring behind skips ahead. The codec's capture path is powered while any
//! capture handle is open. While a Bluetooth hands-free headset is
//! connected, recording uses its microphone and playback its speaker
//! instead ([`headset`]).

use std::process;
use std::time::Duration;

use event::{EventFlags, RawEventQueue};
use log::{error, info, warn};
use redox_scheme::scheme::{register_sync_scheme, SchemeSync};
use redox_scheme::{CallerCtx, OpenResult, Socket};
use scheme_utils::{FpathWriter, ReadinessBased};
use syscall::error::{Error, Result, EACCES, EBADF, EINVAL, EIO, ENODEV, ENOENT, EWOULDBLOCK};
use syscall::schemev2::NewFdFlags;

#[path = "../../../power/rk3399-powerd/src/i2c.rs"]
#[allow(dead_code)]
mod i2c;
#[path = "../../../power/rk3399-powerd/src/mmio.rs"]
#[allow(dead_code)]
mod mmio;

mod headset;
mod hw;
mod pl330;
mod restart;

const DMAC_BUS: usize = 0xff6d_0000;
/// I2S1 TX and RX request lines on dmac_bus (rk3399.dtsi:
/// dmas = <&dmac_bus 2>, <&dmac_bus 3>).
const I2S1_TX_PERIPH: u8 = 2;
const I2S1_RX_PERIPH: u8 = 3;
const DMA_CHANNEL: u8 = 0;
const CAPTURE_DMA_CHANNEL: u8 = 1;
/// About 370 ms at 176.4 kB/s.
const CAPTURE_RING: usize = 64 * 1024;

const BLOCK: usize = audiod::SUB_BUFF_SIZE;
const BLOCKS: usize = 8;
const RING: usize = BLOCK * BLOCKS;

/// Poll period while playing or capturing.
const POLL_ACTIVE: Duration = Duration::from_millis(5);
/// Poll period when idle: only the headphone jack and resume are watched.
const POLL_IDLE: Duration = Duration::from_secs(1);

struct Audio {
    online: bool,
    disable_mic: bool,
    hw: hw::Hw,
    dma: pl330::Pl330,
    ring: common::dma::Dma<[u8; RING]>,
    _prog: common::dma::Dma<[u8; 256]>,
    /// Block the DMA was in at the last poll.
    last_play: usize,
    /// Next block to fill.
    write: usize,
    /// Filled blocks after the playing one.
    queued: usize,
    underruns: u64,
    dma_fault_reported: bool,
    /// Analog outputs powered; polls since the last queued block.
    outputs_on: bool,
    idle_polls: u32,
    /// Handles open on "codec" (register debug interface).
    codec_handles: std::collections::BTreeSet<usize>,
    next_handle: usize,
    capture: Option<Capture>,
    /// Open capture handles and the absolute stream position each has
    /// read up to.
    capture_handles: std::collections::BTreeMap<usize, u64>,
    /// Bluetooth headphones streaming (`/scheme/bluetooth/audio`): blocks go
    /// there and the speakers get silence; the DMA still paces them.
    bt: Option<std::fs::File>,
    bt_tried: Option<std::time::Instant>,
    /// A hands-free headset, while recording (see [`headset`]).
    headset: Option<headset::Headset>,
}

const BT_AUDIO: &str = "/scheme/bluetooth/audio";

struct Capture {
    dma: pl330::Pl330,
    ring: common::dma::Dma<[u8; CAPTURE_RING]>,
    _prog: common::dma::Dma<[u8; 256]>,
    /// Ring offset the DMA had written up to at the last poll.
    last_off: usize,
    /// Bytes written since the DMA started.
    total: u64,
    fault_reported: bool,
}

impl Capture {
    fn poll(&mut self) {
        if self.dma.channel_state() == 0xf && !self.fault_reported {
            error!("capture DMA channel faulted: {}", self.dma.status());
            self.fault_reported = true;
        }
        let Some(off) = (self.dma.dest_addr() as usize)
            .checked_sub(self.ring.physical())
            .filter(|off| *off < CAPTURE_RING)
        else {
            return;
        };
        let advanced = (off + CAPTURE_RING - self.last_off) % CAPTURE_RING;
        self.total += advanced as u64;
        self.last_off = off;
    }

    /// Copy what was captured after `pos` into `buf` (whole frames),
    /// advancing `pos`. Returns 0 until at least a block (or `buf`, if
    /// smaller) is available, so readers are not woken for every 32-byte
    /// DMA burst.
    fn read(&mut self, pos: &mut u64, buf: &mut [u8]) -> usize {
        self.poll();
        if self.total - *pos > (CAPTURE_RING / 2) as u64 {
            *pos = self.total - (CAPTURE_RING / 4) as u64;
        }
        let available = (self.total - *pos) as usize;
        if available < buf.len().min(BLOCK) {
            return 0;
        }
        let n = available.min(buf.len()) & !3;
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            *byte = self.ring[(*pos as usize + i) % CAPTURE_RING];
        }
        *pos += n as u64;
        n
    }
}

fn capture_setup() -> std::result::Result<Capture, String> {
    let ring = common::dma::Dma::<[u8; CAPTURE_RING]>::zeroed()
        .map_err(|err| format!("capture ring: {err}"))?;
    let ring = unsafe { ring.assume_init() };
    let prog = common::dma::Dma::<[u8; 256]>::zeroed()
        .map_err(|err| format!("capture DMA program: {err}"))?;
    let mut prog = unsafe { prog.assume_init() };
    if ring.physical() + CAPTURE_RING > 1 << 32 || prog.physical() + 256 > 1 << 32 {
        return Err("capture DMA memory above 4 GiB".into());
    }
    let dma = pl330::Pl330::new(DMAC_BUS, CAPTURE_DMA_CHANNEL)?;
    let code = dma.cyclic_program(
        ring.physical() as u32,
        CAPTURE_RING,
        (hw::I2S1 + hw::I2S_RXDR) as u32,
        I2S1_RX_PERIPH,
        false,
    );
    prog[..code.len()].copy_from_slice(&code);
    dma.start(prog.physical() as u32)?;
    let mut capture = Capture {
        dma,
        ring,
        _prog: prog,
        last_off: 0,
        total: 0,
        fault_reported: false,
    };
    capture.last_off = (capture.dma.dest_addr() as usize)
        .checked_sub(capture.ring.physical())
        .unwrap_or(0);
    Ok(capture)
}

impl Audio {
    /// The I2S controller (SDIOAUDIO power domain) lost its registers while
    /// the system was suspended, and the codec may have lost power: set
    /// both up again and restart the DMA channels, keeping the buffers.
    fn restart_after_resume(&mut self) -> std::io::Result<()> {
        info!("system resumed: restarting codec, I2S and DMA");
        // Reapply the SDIOAUDIO domain, pins, clocks and I2C timings.
        let hw = hw::Hw::new().map_err(std::io::Error::other)?;
        let tx = restart::Channel {
            dma: &self.dma,
            program: self._prog.physical() as u32,
            ring: &mut self.ring[..],
        };
        let rx = self.capture.as_mut().map(|c| restart::Channel {
            dma: &c.dma,
            program: c._prog.physical() as u32,
            ring: &mut c.ring[..],
        });
        let recording = !self.capture_handles.is_empty() && self.headset.is_none();
        restart::restart(&hw, tx, rx, recording).map_err(std::io::Error::other)?;
        self.hw = hw;
        if let Some(c) = self.capture.as_mut() {
            c.total = 0;
            c.last_off = 0;
            c.fault_reported = false;
        }
        if recording {
            for pos in self.capture_handles.values_mut() {
                *pos = 0;
            }
        }
        self.queued = 0;
        self.dma_fault_reported = false;
        self.last_play = self.play_block();
        self.write = (self.last_play + 1) % BLOCKS;
        self.outputs_on = false;
        self.hw.update_outputs();
        Ok(())
    }

    fn play_block(&self) -> usize {
        let sa = self.dma.source_addr() as usize;
        let base = self.ring.physical();
        sa.checked_sub(base)
            .filter(|off| *off < RING)
            .map_or(self.last_play, |off| off / BLOCK)
    }

    /// Account for blocks the DMA finished since the last call, silencing
    /// them so that an underrun plays zeros.
    fn poll(&mut self) {
        if self.dma.channel_state() == 0xf && !self.dma_fault_reported {
            error!("DMA channel faulted: {}", self.dma.status());
            self.dma_fault_reported = true;
        }
        let play = self.play_block();
        let advanced = (play + BLOCKS - self.last_play) % BLOCKS;
        for i in 0..advanced {
            let b = (self.last_play + i) % BLOCKS;
            self.ring[b * BLOCK..(b + 1) * BLOCK].fill(0);
        }
        if advanced > self.queued {
            if self.queued > 0 {
                self.underruns += 1;
                if self.underruns.is_power_of_two() {
                    warn!("underrun ({} so far)", self.underruns);
                }
            }
            self.queued = 0;
            self.write = (play + 1) % BLOCKS;
        } else {
            self.queued -= advanced;
        }
        self.last_play = play;
    }

    /// Whether the DMA position must be followed closely: something is
    /// queued or audible, or a Bluetooth or capture stream is open.
    // A close must release its handle even while the device is offline.
    // Defer the associated register write until access is available.
    fn mute_if_idle(&mut self) {
        if self.online && self.disable_mic && self.capture_handles.is_empty() {
            match self.hw.set_capture_enabled(false) {
                Ok(()) => self.disable_mic = false,
                Err(err) => warn!("cannot power down the microphone: {err}"),
            }
        }
    }

    fn active(&self) -> bool {
        self.outputs_on
            || self.queued > 0
            || self.bt.is_some()
            || self.headset.is_some()
            || !self.capture_handles.is_empty()
    }

    fn write_block(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.len() > BLOCK {
            return Err(Error::new(EINVAL));
        }
        self.poll();
        // Keep the playing block and the one after it untouched.
        if self.queued >= BLOCKS - 2 {
            return Err(Error::new(EWOULDBLOCK));
        }
        let b = self.write;
        // A hands-free headset in use takes the output; the DMA still paces it.
        if let Some(headset) = self.headset.as_mut() {
            headset.play(buf);
            self.ring[b * BLOCK..(b + 1) * BLOCK].fill(0);
            self.write = (b + 1) % BLOCKS;
            self.queued += 1;
            return Ok(buf.len());
        }
        // Look for a Bluetooth stream about once a second.
        if self.bt.is_none() && self.bt_tried.is_none_or(|t| t.elapsed().as_secs() >= 1) {
            self.bt_tried = Some(std::time::Instant::now());
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(BT_AUDIO) {
                info!("audio output: Bluetooth");
                self.bt = Some(f);
            }
        }
        if let Some(f) = self.bt.as_mut() {
            use std::io::Write;
            if f.write_all(buf).is_ok() {
                self.ring[b * BLOCK..(b + 1) * BLOCK].fill(0);
                self.write = (b + 1) % BLOCKS;
                self.queued += 1;
                return Ok(buf.len());
            }
            info!("audio output: speakers (Bluetooth stream ended)");
            self.bt = None;
        }
        if buf.iter().any(|&x| x != 0) {
            if !self.outputs_on {
                self.hw.set_outputs_enabled(true);
                self.outputs_on = true;
            }
            self.idle_polls = 0;
        }
        self.ring[b * BLOCK..b * BLOCK + buf.len()].copy_from_slice(buf);
        self.ring[b * BLOCK + buf.len()..(b + 1) * BLOCK].fill(0);
        self.write = (b + 1) % BLOCKS;
        self.queued += 1;
        Ok(buf.len())
    }
}

impl Audio {
    /// Debug interface (root only): each line "REG VAL" (hex) written to
    /// /scheme/audiohw/codec writes a codec register; "dump" logs them all.
    fn codec_command(&mut self, buf: &[u8]) -> Result<usize> {
        let text = std::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line == "dump" {
                for (i, row) in self.hw.codec_dump().chunks(16).enumerate() {
                    info!("es8316: {:02x}: {:02x?}", i * 16, row);
                }
                continue;
            }
            let mut parts = line.split_whitespace();
            let mut hex = || {
                parts
                    .next()
                    .and_then(|p| u8::from_str_radix(p.trim_start_matches("0x"), 16).ok())
                    .ok_or(Error::new(EINVAL))
            };
            let (reg, val) = (hex()?, hex()?);
            self.hw.codec_write(reg, val).map_err(|err| {
                log::warn!("{err}");
                Error::new(EIO)
            })?;
            info!("es8316: reg {reg:#04x} <- {val:#04x}");
        }
        Ok(buf.len())
    }
}

impl SchemeSync for Audio {
    fn scheme_root(&mut self) -> Result<usize> {
        self.next_handle += 1;
        Ok(self.next_handle)
    }

    fn openat(
        &mut self,
        _dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        if !self.online && path.trim_matches('/') == "capture" {
            return Err(Error::new(EWOULDBLOCK));
        }
        self.next_handle += 1;
        match path.trim_matches('/') {
            "" => {}
            // Opens only to tell audiod that an underrun plays silence
            // (played blocks are zeroed), so it may stop writing while
            // nothing plays instead of feeding silence nonstop.
            "underrun-silent" => {}
            "codec" => {
                self.codec_handles.insert(self.next_handle);
            }
            "capture" => {
                if self.capture_handles.is_empty() {
                    self.headset = headset::Headset::open(CAPTURE_RING);
                    if self.headset.is_some() {
                        info!("recording and playback: Bluetooth headset");
                    }
                }
                if let Some(headset) = &self.headset {
                    let total = headset.mic.lock().unwrap_or_else(|e| e.into_inner()).total;
                    self.capture_handles.insert(self.next_handle, total);
                    return Ok(OpenResult::ThisScheme {
                        number: self.next_handle,
                        flags: NewFdFlags::empty(),
                    });
                }
                let Some(capture) = self.capture.as_mut() else {
                    return Err(Error::new(ENODEV));
                };
                if self.capture_handles.is_empty() {
                    self.hw.set_capture_enabled(true).map_err(|err| {
                        error!("{err}");
                        Error::new(EIO)
                    })?;
                }
                capture.poll();
                self.capture_handles.insert(self.next_handle, capture.total);
            }
            _ => return Err(Error::new(ENOENT)),
        }
        Ok(OpenResult::ThisScheme {
            number: self.next_handle,
            flags: NewFdFlags::empty(),
        })
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        // audiod uses a blocking stream. Keep pending PCM writes for
        // readiness polling while recovery is retried.
        if !self.online {
            return Err(Error::new(EWOULDBLOCK));
        }
        if self.codec_handles.contains(&id) {
            return self.codec_command(buf);
        }
        self.write_block(buf)
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        _offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let Some(pos) = self.capture_handles.get_mut(&id) else {
            return Err(Error::new(EBADF));
        };
        if buf.len() < 4 {
            return Err(Error::new(EINVAL));
        }
        if !self.online {
            return Err(Error::new(EWOULDBLOCK));
        }
        let n = if let Some(headset) = &self.headset {
            headset.mic.lock().unwrap_or_else(|e| e.into_inner()).read(pos, buf, BLOCK)
        } else if let Some(capture) = self.capture.as_mut() {
            capture.read(pos, buf)
        } else {
            return Err(Error::new(EBADF));
        };
        match n {
            0 => Err(Error::new(EWOULDBLOCK)),
            n => Ok(n),
        }
    }

    fn fstat(&mut self, id: usize, stat: &mut syscall::Stat, _ctx: &CallerCtx) -> Result<()> {
        stat.st_mode = if self.codec_handles.contains(&id) {
            syscall::MODE_FILE | 0o600
        } else if self.capture_handles.contains_key(&id) {
            syscall::MODE_CHR | 0o400
        } else {
            syscall::MODE_CHR | 0o200
        };
        Ok(())
    }

    fn fpath(&mut self, _id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "audiohw", |_| Ok(()))
    }

    fn on_close(&mut self, id: usize) {
        self.codec_handles.remove(&id);
        if self.capture_handles.remove(&id).is_some() && self.capture_handles.is_empty() {
            if self.headset.take().is_some() {
                info!("recording and playback: built-in");
            } else {
                self.disable_mic = true;
                self.mute_if_idle();
            }
        }
    }
}

fn is_pinebook_pro() -> bool {
    let Ok(dtb) = std::fs::read("/scheme/kernel.dtb") else {
        return false;
    };
    let has = |s: &[u8]| dtb.windows(s.len()).any(|w| w == s);
    has(b"pine64,pinebook-pro\0") && has(b"everest,es8316\0")
}

fn setup() -> std::result::Result<Audio, String> {
    let hw = hw::Hw::new()?;
    if !hw.warn_if_codec_missing() {
        return Err("ES8316 does not answer on i2c1".into());
    }
    hw.codec_init()?;
    hw.i2s_init()?;

    let ring = common::dma::Dma::<[u8; RING]>::zeroed()
        .map_err(|err| format!("ring buffer: {err}"))?;
    let ring = unsafe { ring.assume_init() };
    let prog = common::dma::Dma::<[u8; 256]>::zeroed()
        .map_err(|err| format!("DMA program: {err}"))?;
    let mut prog = unsafe { prog.assume_init() };
    if ring.physical() + RING > 1 << 32 || prog.physical() + 256 > 1 << 32 {
        return Err("DMA memory above 4 GiB".into());
    }

    let dma = pl330::Pl330::new(DMAC_BUS, DMA_CHANNEL)?;
    let code = dma.cyclic_program(
        ring.physical() as u32,
        RING,
        (hw::I2S1 + hw::I2S_TXDR) as u32,
        I2S1_TX_PERIPH,
        true,
    );
    prog[..code.len()].copy_from_slice(&code);
    info!("pl330 program ({} bytes): {:02x?}", code.len(), code);
    dma.start(prog.physical() as u32)?;
    let capture = capture_setup()
        .map_err(|err| warn!("capture unavailable: {err}"))
        .ok();
    hw.i2s_start();
    std::thread::sleep(std::time::Duration::from_millis(20));
    info!(
        "playing: pl330 {}; I2S FIFO level {}",
        dma.status(),
        hw.i2s_fifo_level()
    );
    if let Some(capture) = &capture {
        info!(
            "capturing: pl330 {}; I2S RX FIFO level {}",
            capture.dma.status(),
            hw.i2s_rx_fifo_level()
        );
    }

    let mut audio = Audio {
        online: true,
        disable_mic: false,
        hw,
        dma,
        ring,
        _prog: prog,
        last_play: 0,
        write: 1,
        queued: 0,
        underruns: 0,
        dma_fault_reported: false,
        outputs_on: false,
        idle_polls: 0,
        bt: None,
        bt_tried: None,
        headset: None,
        codec_handles: Default::default(),
        next_handle: 0,
        capture,
        capture_handles: Default::default(),
    };
    audio.last_play = audio.play_block();
    audio.write = (audio.last_play + 1) % BLOCKS;
    audio.hw.update_outputs();
    Ok(audio)
}

fn daemon(daemon: daemon::Daemon) -> ! {
    common::setup_logging(
        "audio",
        "dt",
        "rk3399-audiod",
        common::output_level(),
        common::file_level(),
    );
    if common::driver_disabled("rk3399-audiod") {
        info!("rk3399-audiod: disabled by DRIVER_DISABLE");
        daemon.ready();
        process::exit(0);
    }
    if !is_pinebook_pro() {
        info!("rk3399-audiod: not a Pinebook Pro, exiting");
        daemon.ready();
        process::exit(0);
    }
    let (mut power, initial) = match common::resume::ResumeGate::open() {
        Ok(power) => power,
        Err(err) => {
            error!("rk3399-audiod: cannot monitor device power: {err}");
            daemon.ready();
            process::exit(1);
        }
    };
    let mut audio = match setup() {
        Ok(a) => a,
        Err(err) => {
            error!("rk3399-audiod: {err}");
            daemon.ready();
            process::exit(0);
        }
    };

    let socket = Socket::nonblock().expect("rk3399-audiod: failed to create socket");
    let mut readiness = ReadinessBased::new(Box::new(socket), 16);
    register_sync_scheme(readiness.socket(), "audiohw", &mut audio)
        .expect("rk3399-audiod: failed to register audiohw");

    let timer = libredox::Fd::open(
        &format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC),
        libredox::flag::O_CLOEXEC | libredox::flag::O_RDWR | libredox::flag::O_NONBLOCK,
        0,
    )
    .expect("rk3399-audiod: no timer");
    let event_queue = RawEventQueue::new().expect("rk3399-audiod: event queue");
    event_queue
        .subscribe(readiness.socket().inner().raw(), 0, EventFlags::READ)
        .expect("rk3399-audiod: subscribe socket");
    event_queue
        .subscribe(timer.raw(), 1, EventFlags::READ)
        .expect("rk3399-audiod: subscribe timer");
    let mut ticker = Ticker::default();
    ticker.arm(&timer, POLL_ACTIVE);

    daemon.ready();
    info!("rk3399-audiod: serving /scheme/audiohw");
    drop(initial);

    let mut ticks: u64 = 0;
    for event in event_queue {
        let event = match event {
            Ok(e) => e,
            Err(err) => {
                error!("rk3399-audiod: event queue: {err}");
                process::exit(1);
            }
        };
        let access = power.acquire(|_| audio.restart_after_resume());
        audio.online = access.is_ok();
        if let Err(err) = &access {
            if err.kind() != std::io::ErrorKind::WouldBlock {
                error!("rk3399-audiod: hardware unavailable: {err}");
            }
        }
        audio.mute_if_idle();
        if event.user_data == 1 {
            ticker.fired(&timer);
        }
        if event.user_data == 1 && audio.online {
            audio.poll();
            if let Some(capture) = audio.capture.as_mut() {
                capture.poll();
            }
            // Power the outputs down after a second without audio.
            audio.idle_polls = audio.idle_polls.saturating_add(1);
            if audio.outputs_on && audio.idle_polls > 200 {
                audio.hw.set_outputs_enabled(false);
                audio.outputs_on = false;
            }
            ticks += 1;
            if ticks % 200 == 0 || !audio.active() {
                audio.hw.update_outputs();
            }
        } else if event.user_data != 1 {
            if let Err(err) = readiness.read_and_process_requests(&mut audio) {
                error!("rk3399-audiod: scheme: {err}");
                process::exit(1);
            }
        }
        if let Err(err) = readiness.poll_all_requests(&mut audio) {
            error!("rk3399-audiod: scheme: {err}");
            process::exit(1);
        }
        if let Err(err) = readiness.write_responses() {
            error!("rk3399-audiod: scheme: {err}");
            process::exit(1);
        }
        ticker.arm(
            &timer,
            if audio.online && audio.active() {
                POLL_ACTIVE
            } else {
                POLL_IDLE
            },
        );
    }
    process::exit(0)
}

/// The poll timer. A Redox timer handle has one deadline: each write
/// replaces it. This keeps the deadline armed and moves it only to make a
/// poll happen sooner, so switching between the active and idle periods
/// never pushes a due poll further out.
#[derive(Default)]
struct Ticker {
    pending: Option<Duration>,
}

impl Ticker {
    fn now(fd: &libredox::Fd) -> Option<Duration> {
        let mut t = syscall::data::TimeSpec::default();
        fd.read(&mut t).ok()?;
        Some(Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
    }

    /// A timer event: the deadline has passed.
    fn fired(&mut self, fd: &libredox::Fd) {
        match (self.pending, Self::now(fd)) {
            (Some(deadline), Some(now)) if deadline > now => {}
            _ => self.pending = None,
        }
    }

    /// Make sure a poll happens within `period`.
    fn arm(&mut self, fd: &libredox::Fd, period: Duration) {
        let Some(now) = Self::now(fd) else { return };
        let deadline = now + period;
        // A deadline long past without its event is re-armed rather than
        // trusted: waiting on it would stop polling for good.
        if self.pending.is_some_and(|d| d <= deadline && now < d + Duration::from_millis(100)) {
            return;
        }
        let t = syscall::data::TimeSpec {
            tv_sec: deadline.as_secs() as i64,
            tv_nsec: deadline.subsec_nanos() as i32,
        };
        if fd.write(&t).is_ok() {
            self.pending = Some(deadline);
        }
    }
}

fn main() {
    common::init();
    daemon::Daemon::new(daemon);
}
