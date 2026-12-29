//! Synopsys DesignWare APB UART (16550 compatible, 32-bit registers) with
//! automatic RTS/CTS flow control, as used for the Bluetooth HCI link.
//!
//! With auto flow control (MCR.AFCE) the UART deasserts RTS when its
//! receive FIFO reaches the trigger level, so the controller pauses instead
//! of overrunning the FIFO while this driver is not reading.
//!
//! Reference: DesignWare DW_apb_uart databook register map, Linux
//! drivers/tty/serial/8250/8250_dw.c.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use common::resume::DevicePower;

use crate::hw::Mmio;

const RBR: usize = 0x00; // receive buffer (DLAB = 0, read)
const THR: usize = 0x00; // transmit holding (DLAB = 0, write)
const DLL: usize = 0x00; // divisor latch low (DLAB = 1)
const DLH: usize = 0x04; // divisor latch high (DLAB = 1)
const IER: usize = 0x04;
const IIR: usize = 0x08; // read
const FCR: usize = 0x08; // write
const LCR: usize = 0x0c;
const MCR: usize = 0x10;
const LSR: usize = 0x14;
const USR: usize = 0x7c;
const RFL: usize = 0x84;
const SRR: usize = 0x88;

const IER_ERBFI: u32 = 1 << 0; // received data available (and timeout)
const IER_ELSI: u32 = 1 << 2; // receiver line status

const FCR_FIFOE: u32 = 1 << 0;
const FCR_RFIFOR: u32 = 1 << 1;
const FCR_XFIFOR: u32 = 1 << 2;
// Receive trigger two bytes short of full: auto flow control drops RTS
// there, so the controller is held off as rarely as possible (it loses
// SCO voice data while held off).
const FCR_RT_FULL2: u32 = 3 << 6;

const LCR_8N1: u32 = 0x03;
const LCR_DLAB: u32 = 1 << 7;

const MCR_RTS: u32 = 1 << 1;
const MCR_AFCE: u32 = 1 << 5;

const LSR_DR: u32 = 1 << 0;
const LSR_OE: u32 = 1 << 1;
const LSR_PE: u32 = 1 << 2;
const LSR_FE: u32 = 1 << 3;
const LSR_BI: u32 = 1 << 4;
const LSR_TEMT: u32 = 1 << 6;

const USR_BUSY: u32 = 1 << 0;
const USR_TFNF: u32 = 1 << 1;

const SRR_UR: u32 = 1 << 0;
const SRR_RFR: u32 = 1 << 1;
const SRR_XFR: u32 = 1 << 2;

/// Receive line errors seen so far.
#[derive(Clone, Copy, Debug, Default)]
pub struct LineErrors {
    pub overrun: u32,
    pub parity: u32,
    pub framing: u32,
    pub breaks: u32,
}

pub struct Uart {
    regs: Mmio,
    clock: u32,
    baud: u32,
    rx: Arc<Mutex<Rx>>,
    /// Whether the reader thread polls (while a voice link is up).
    fast: Arc<AtomicBool>,
}

/// The receive side: whoever holds the lock may drain the FIFO.
struct Rx {
    regs: Mmio,
    /// Received bytes not yet handed out.
    buf: Vec<u8>,
    retired: bool,
    errors: LineErrors,
}

impl Rx {
    /// Reads the line status, counting the error bits: reading clears
    /// them, so every LSR read goes through here.
    fn lsr(&mut self) -> u32 {
        let lsr = self.regs.r32(LSR);
        if lsr & LSR_OE != 0 {
            self.errors.overrun += 1;
        }
        if lsr & LSR_PE != 0 {
            self.errors.parity += 1;
        }
        if lsr & LSR_FE != 0 {
            self.errors.framing += 1;
        }
        if lsr & LSR_BI != 0 {
            self.errors.breaks += 1;
        }
        lsr
    }

    /// Moves what the FIFO holds into `buf`.
    fn drain(&mut self) {
        loop {
            let lsr = self.lsr();
            if lsr & LSR_DR == 0 {
                break;
            }
            // Drain what the FIFO level says without re-reading LSR per byte.
            let level = self.regs.r32(RFL).max(1);
            for _ in 0..level {
                let b = self.regs.r32(RBR) as u8;
                self.buf.push(b);
            }
        }
    }
}

/// Synchronous voice is isochronous: the controller discards SCO data it
/// cannot send while RTS is off, and the pump thread can be away from the
/// UART for milliseconds. While voice runs this thread empties the FIFO
/// every millisecond. It ends when the UART is dropped.
fn reader(rx: Weak<Mutex<Rx>>, fast: Arc<AtomicBool>, power: DevicePower, generation: u64) {
    loop {
        if !fast.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
            if rx.strong_count() == 0 {
                return;
            }
            continue;
        }
        {
            let Some(rx) = rx.upgrade() else { return };
            // This thread cannot take the controller lock. It may touch
            // the FIFO only in the generation that created this UART.
            if let Ok(access) = power.acquire() {
                if access.generation() != generation {
                    return;
                }
                let mut rx = rx.lock().unwrap_or_else(|e| e.into_inner());
                if rx.retired {
                    return;
                }
                rx.drain();
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Drop for Uart {
    fn drop(&mut self) {
        // A Weak upgrade can race the last owner on explicit power-off
        // (no generation change). Synchronize with any drain in progress.
        self.rx().retired = true;
    }
}

impl Uart {
    pub fn new(base: usize, size: usize, clock: u32) -> Result<Self, String> {
        let power = DevicePower::open().map_err(|e| e.to_string())?;
        let initial = power.acquire().map_err(|e| e.to_string())?;
        let generation = initial.generation();
        let rx = Arc::new(Mutex::new(Rx {
            regs: Mmio::map(base, size.max(0x100), true)?,
            buf: Vec::new(),
            retired: false,
            errors: LineErrors::default(),
        }));
        let fast = Arc::new(AtomicBool::new(false));
        let (weak, flag) = (Arc::downgrade(&rx), fast.clone());
        std::thread::Builder::new()
            .name("uart-rx".into())
            .spawn(move || reader(weak, flag, power, generation))
            .map_err(|e| format!("UART reader thread: {e}"))?;
        Ok(Self {
            regs: Mmio::map(base, size.max(0x100), true)?,
            clock,
            baud: 0,
            rx,
            fast,
        })
    }

    pub fn baud(&self) -> u32 {
        self.baud
    }

    /// Reset the UART and set it up for 8N1 at `baud` with FIFOs and
    /// automatic RTS/CTS flow control. Interrupts stay disabled.
    pub fn init(&mut self, baud: u32) -> Result<(), String> {
        self.regs.w32(SRR, SRR_UR | SRR_RFR | SRR_XFR);
        std::thread::sleep(Duration::from_millis(1));
        self.regs.w32(IER, 0);
        self.set_divisor(baud)?;
        self.regs
            .w32(FCR, FCR_FIFOE | FCR_RFIFOR | FCR_XFIFOR | FCR_RT_FULL2);
        self.regs.w32(MCR, MCR_AFCE | MCR_RTS);
        // Drop anything latched before the reset.
        let _ = self.regs.r32(LSR);
        let _ = self.regs.r32(USR);
        Ok(())
    }

    fn set_divisor(&mut self, baud: u32) -> Result<(), String> {
        let div = (self.clock + 8 * baud) / (16 * baud);
        if div == 0 || div > 0xffff {
            return Err(format!("baud rate {baud} not reachable from {} Hz", self.clock));
        }
        // LCR cannot be written while the UART is busy.
        let start = Instant::now();
        while self.regs.r32(USR) & USR_BUSY != 0 {
            if start.elapsed() > Duration::from_millis(50) {
                // Receiving: flush the receive FIFO and retry once more.
                self.regs.w32(SRR, SRR_RFR);
                if self.regs.r32(USR) & USR_BUSY != 0 {
                    return Err("UART stays busy; cannot change the baud rate".into());
                }
                break;
            }
            std::hint::spin_loop();
        }
        self.regs.w32(LCR, LCR_8N1 | LCR_DLAB);
        self.regs.w32(DLL, div & 0xff);
        self.regs.w32(DLH, div >> 8);
        self.regs.w32(LCR, LCR_8N1);
        if self.regs.r32(LCR) != LCR_8N1 {
            return Err(format!("LCR write did not stick ({:#x})", self.regs.r32(LCR)));
        }
        self.baud = self.clock / (16 * div);
        Ok(())
    }

    /// Change the baud rate after the transmitter has drained. Incoming data
    /// is held off with RTS meanwhile.
    pub fn set_baud(&mut self, baud: u32) -> Result<(), String> {
        self.wait_tx_empty(Duration::from_millis(100))?;
        self.regs.w32(MCR, 0);
        let result = self.set_divisor(baud);
        self.regs.w32(MCR, MCR_AFCE | MCR_RTS);
        result
    }

    pub fn wait_tx_empty(&mut self, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        while self.rx().lsr() & LSR_TEMT == 0 {
            if start.elapsed() > timeout {
                return Err("UART transmitter did not drain (CTS held off?)".into());
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    /// Queue `data` for transmission; blocks while the transmit FIFO is full
    /// (for example while the controller holds CTS off). Keeps draining the
    /// receive FIFO meanwhile so RTS stays asserted.
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        let timeout = Duration::from_secs(1);
        for &b in data {
            let start = Instant::now();
            while self.regs.r32(USR) & USR_TFNF == 0 {
                self.rx().drain();
                let waited = start.elapsed();
                if waited > timeout {
                    return Err("UART transmit FIFO stuck full (CTS held off?)".into());
                }
                // A FIFO's worth takes well under a millisecond; give up the
                // CPU only when CTS holds us off for longer.
                if waited > Duration::from_millis(2) {
                    std::thread::yield_now();
                } else {
                    std::hint::spin_loop();
                }
            }
            self.regs.w32(THR, u32::from(b));
        }
        Ok(())
    }

    fn rx(&self) -> MutexGuard<'_, Rx> {
        self.rx.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn errors(&self) -> LineErrors {
        self.rx().errors
    }

    /// Poll the receive FIFO from a thread of its own (voice links).
    pub fn set_fast(&self, fast: bool) {
        self.fast.store(fast, Ordering::Relaxed);
    }

    /// Move all received bytes into `out`; returns how many.
    pub fn read_available(&mut self, out: &mut Vec<u8>) -> usize {
        let mut rx = self.rx();
        rx.drain();
        let n = rx.buf.len();
        out.append(&mut rx.buf);
        n
    }

    /// Enable or disable the receive interrupts (data available, character
    /// timeout and line status).
    pub fn set_rx_irq(&mut self, enabled: bool) {
        self.regs
            .w32(IER, if enabled { IER_ERBFI | IER_ELSI } else { 0 });
    }

    /// Read IIR (clears a pending THR-empty indication) and USR (clears a
    /// busy-detect interrupt); returns IIR.
    pub fn ack_irq(&mut self) -> u32 {
        let iir = self.regs.r32(IIR);
        if iir & 0xf == 0x7 {
            let _ = self.regs.r32(USR);
        }
        iir
    }
}
