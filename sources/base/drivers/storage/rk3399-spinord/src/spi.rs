//! Rockchip SPI controller (`rockchip,rk3066-spi` family) as an SPI master,
//! polled, 8-bit frames, mode 0, chip select driven through SER.
//!
//! References: RK3399 TRM part 2 (SPI), Linux drivers/spi/spi-rockchip.c,
//! U-Boot drivers/spi/rk_spi.c.

use std::time::{Duration, Instant};

use crate::hw::Mmio;

const CTRLR0: usize = 0x00;
const SSIENR: usize = 0x08;
const SER: usize = 0x0c;
const BAUDR: usize = 0x10;
const TXFTLR: usize = 0x14;
const RXFLR: usize = 0x20;
const SR: usize = 0x24;
const IMR: usize = 0x2c;
const DMACR: usize = 0x3c;
const TXDR: usize = 0x400;
const RXDR: usize = 0x800;

const SR_BUSY: u32 = 1 << 0;

/// 8-bit frames (DFS = 1), half-cycle sample delay (SSD), 8-bit APB
/// access (BHT), Motorola SPI, transmit and receive, master.
const CTRLR0_VALUE: u32 = 0x1 | (1 << 10) | (1 << 13);

/// No byte takes this long, even at the slowest clock.
const FIFO_TIMEOUT: Duration = Duration::from_millis(100);

pub struct Spi {
    regs: Mmio,
    base: usize,
    max_hz: u32,
    fifo: usize,
    /// The bus clock.
    pub hz: u32,
}

impl Spi {
    /// Sets the controller up for a bus clock of at most `max_hz` from an
    /// input clock of `input_hz`.
    pub fn new(base: usize, input_hz: u32, max_hz: u32) -> Result<Self, String> {
        if max_hz == 0 || input_hz == 0 {
            return Err("missing SPI clock".into());
        }
        // RK3399 SPI_BAUDR accepts even divisors in 2..=65534. Clamping
        // a larger divisor would exceed the flash's clock limit.
        let required = input_hz.div_ceil(max_hz);
        if required > 0xfffe {
            return Err(format!(
                "cannot clock SPI at or below {max_hz} Hz from {input_hz} Hz"
            ));
        }
        let div = (required + 1) & !1;
        let regs = Mmio::map(base, 0x1000, true)?;
        regs.w32(SSIENR, 0);
        regs.w32(SER, 0);
        regs.w32(IMR, 0);
        regs.w32(DMACR, 0);
        // The FIFO depth: the largest TX threshold that sticks, plus one.
        let mut fifo = 2;
        while fifo < 256 {
            regs.w32(TXFTLR, fifo as u32);
            if regs.r32(TXFTLR) != fifo as u32 {
                break;
            }
            fifo += 1;
        }
        regs.w32(TXFTLR, 0);
        if fifo < 8 {
            return Err(format!(
                "SPI controller at {base:#x}: FIFO depth reads {fifo}"
            ));
        }
        regs.w32(CTRLR0, CTRLR0_VALUE);
        regs.w32(BAUDR, div);
        if regs.r32(BAUDR) != div {
            return Err("SPI clock divider did not latch".into());
        }
        Ok(Self {
            regs,
            base,
            max_hz,
            fifo,
            hz: input_hz / div,
        })
    }

    /// Power loss can reset both the CRU and the SPI controller.
    pub fn restore(&mut self) -> Result<(), String> {
        *self = Self::new(self.base, crate::setup_spi1()?, self.max_hz)?;
        Ok(())
    }

    pub fn fifo_depth(&self) -> usize {
        self.fifo
    }

    /// One transaction with chip select `cs` held: sends `tx`, then reads
    /// `rx.len()` bytes (clocking out 0xff).
    pub fn transfer(&mut self, cs: u8, tx: &[u8], rx: &mut [u8]) -> Result<(), String> {
        if cs > 1 {
            return Err(format!("invalid SPI chip select {cs}"));
        }
        self.regs.w32(SER, 1 << cs);
        self.regs.w32(SSIENR, 1);
        // Disabling the controller clears both FIFOs (RK3399 SPI_ENR).
        // If the count is stale even now, do not clock a command.
        let result = if self.regs.r32(RXFLR) != 0 {
            Err("SPI RX FIFO not empty after reset".into())
        } else {
            self.shift(Some(tx), None, tx.len()).and_then(|()| {
                let len = rx.len();
                self.shift(None, Some(rx), len)
            })
        };
        // Always allow an in-flight byte to finish before dropping CS.
        let idle = self.wait_idle();
        self.regs.w32(SSIENR, 0);
        self.regs.w32(SER, 0);
        result.and(idle)
    }

    fn wait_idle(&self) -> Result<(), String> {
        let deadline = Instant::now() + FIFO_TIMEOUT;
        while self.regs.r32(SR) & SR_BUSY != 0 {
            if Instant::now() >= deadline {
                return Err("SPI still busy after transfer".into());
            }
            std::hint::spin_loop();
        }
        Ok(())
    }

    /// Full-duplex shifting of `len` bytes, a FIFO's worth at a time.
    fn shift(
        &mut self,
        out: Option<&[u8]>,
        mut inp: Option<&mut [u8]>,
        len: usize,
    ) -> Result<(), String> {
        let mut pos = 0;
        while pos < len {
            let n = self.fifo.min(len - pos);
            for i in 0..n {
                self.regs
                    .w32(TXDR, out.map_or(0xff, |o| u32::from(o[pos + i])));
            }
            for i in 0..n {
                let deadline = Instant::now() + FIFO_TIMEOUT;
                while self.regs.r32(RXFLR) == 0 {
                    if Instant::now() >= deadline {
                        return Err(format!("SPI receive timeout at byte {} of {len}", pos + i));
                    }
                }
                let b = self.regs.r32(RXDR) as u8;
                if let Some(inp) = inp.as_deref_mut() {
                    inp[pos + i] = b;
                }
            }
            pos += n;
        }
        Ok(())
    }
}
