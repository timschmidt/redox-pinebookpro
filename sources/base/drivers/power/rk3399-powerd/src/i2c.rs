//! Polled driver for the Rockchip rk3x I2C controller ("rockchip,rk3399-i2c").
//!
//! This is a polling port of the interrupt state machine of Linux
//! drivers/i2c/busses/i2c-rk3x.c (which itself has a polling mode that just
//! calls the IRQ handler in a loop), including the v1 (RK3399) divider and
//! tuning calculation. Every wait is bounded; errors are returned, never
//! panicked on.

use std::fmt;
use std::time::{Duration, Instant};

use log::{info, warn};

use crate::mmio::Mmio;

const REG_CON: usize = 0x00;
const REG_CLKDIV: usize = 0x04;
const REG_MRXADDR: usize = 0x08;
const REG_MRXRADDR: usize = 0x0c;
const REG_MTXCNT: usize = 0x10;
const REG_MRXCNT: usize = 0x14;
const REG_IEN: usize = 0x18;
const REG_IPD: usize = 0x1c;
const TXBUFFER_BASE: usize = 0x100;
const RXBUFFER_BASE: usize = 0x200;

const CON_EN: u32 = 1 << 0;
const CON_MOD_TX: u32 = 0;
const CON_MOD_REGISTER_TX: u32 = 1;
const CON_MOD_RX: u32 = 2;
const CON_MOD_MASK: u32 = 3 << 1;
const CON_START: u32 = 1 << 3;
const CON_STOP: u32 = 1 << 4;
const CON_LASTACK: u32 = 1 << 5;
const CON_ACTACK: u32 = 1 << 6;
const CON_TUNING_MASK: u32 = 0xff00;

const fn con_mod(m: u32) -> u32 {
    m << 1
}

const fn mrxaddr_valid(x: u32) -> u32 {
    1 << (24 + x)
}

const INT_BTF: u32 = 1 << 0;
const INT_BRF: u32 = 1 << 1;
const INT_MBTF: u32 = 1 << 2;
const INT_MBRF: u32 = 1 << 3;
const INT_START: u32 = 1 << 4;
const INT_STOP: u32 = 1 << 5;
const INT_NAKRCV: u32 = 1 << 6;
const INT_ALL: u32 = 0x7f;

/// Maximum wait without progress, plus an allowance for the transfer length.
const XFER_TIMEOUT: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum I2cError {
    /// The target did not acknowledge (address or data).
    Nak,
    /// The controller did not finish in time.
    Timeout { state: &'static str, ipd: u32 },
    /// Unexpected controller status.
    Protocol { state: &'static str, ipd: u32 },
    /// Unsupported request.
    Invalid(&'static str),
}

impl fmt::Display for I2cError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            I2cError::Nak => write!(f, "NAK"),
            I2cError::Timeout { state, ipd } => write!(f, "timeout in {state} (IPD {ipd:#x})"),
            I2cError::Protocol { state, ipd } => {
                write!(f, "unexpected status in {state} (IPD {ipd:#x})")
            }
            I2cError::Invalid(what) => write!(f, "invalid request: {what}"),
        }
    }
}

/// Timing parameters for the v1 divider calculation.
#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub bus_hz: u64,
    pub scl_rise_ns: u64,
    pub scl_fall_ns: u64,
}

struct Spec {
    min_low_ns: u64,
    min_high_ns: u64,
    min_setup_start_ns: u64,
    max_data_hold_ns: u64,
    min_data_setup_ns: u64,
    min_setup_stop_ns: u64,
}

const STANDARD_MODE: Spec = Spec {
    min_low_ns: 4700,
    min_high_ns: 4000,
    min_setup_start_ns: 4700,
    max_data_hold_ns: 3450,
    min_data_setup_ns: 250,
    min_setup_stop_ns: 4000,
};

const FAST_MODE: Spec = Spec {
    min_low_ns: 1300,
    min_high_ns: 600,
    min_setup_start_ns: 600,
    max_data_hold_ns: 900,
    min_data_setup_ns: 100,
    min_setup_stop_ns: 600,
};

const FAST_MODE_PLUS: Spec = Spec {
    min_low_ns: 500,
    min_high_ns: 260,
    min_setup_start_ns: 260,
    max_data_hold_ns: 400,
    min_data_setup_ns: 50,
    min_setup_stop_ns: 260,
};

/// Result of the v1 timing calculation: register values for CLKDIV and the
/// CON tuning field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calced {
    pub div_low: u32,
    pub div_high: u32,
    pub tuning: u32,
}

impl Calced {
    pub fn clkdiv(&self) -> u32 {
        (self.div_high << 16) | (self.div_low & 0xffff)
    }
}

fn div_round_up(a: u64, b: u64) -> u64 {
    a.div_ceil(b.max(1))
}

/// Port of Linux `rk3x_i2c_v1_calc_timings`.
pub fn calc_v1_timings(clk_rate: u64, t: &Timings) -> Calced {
    let bus_hz = t.bus_hz.clamp(1000, 1_000_000);
    let spec = if bus_hz <= 100_000 {
        &STANDARD_MODE
    } else if bus_hz <= 400_000 {
        &FAST_MODE
    } else {
        &FAST_MODE_PLUS
    };

    let clk_khz = div_round_up(clk_rate, 1000).max(1);
    let scl_khz = bus_hz / 1000;
    let min_total_div = div_round_up(clk_khz, scl_khz * 8);

    let min_high_ns = t.scl_rise_ns + spec.min_high_ns;
    let mut min_high_div = div_round_up(clk_khz * min_high_ns, 8 * 1_000_000);
    let min_low_ns = t.scl_fall_ns + spec.min_low_ns;
    let mut min_low_div = div_round_up(clk_khz * min_low_ns, 8 * 1_000_000);

    if min_high_div < 1 {
        min_high_div = 2;
    }
    if min_low_div < 1 {
        min_low_div = 2;
    }

    let min_div_for_hold = min_low_div + min_high_div;
    let (div_low, div_high) = if min_div_for_hold >= min_total_div {
        (min_low_div, min_high_div)
    } else {
        let extra_div = min_total_div - min_div_for_hold;
        let extra_low_div = div_round_up(min_low_div * extra_div, min_div_for_hold);
        (
            min_low_div + extra_low_div,
            min_high_div + (extra_div - extra_low_div),
        )
    };

    let mut sda_update_cfg: u64 = 3;
    while sda_update_cfg > 0 {
        let max_hold_data_ns = div_round_up((sda_update_cfg * div_low + 1) * 1_000_000, clk_khz);
        let min_setup_data_ns =
            div_round_up(((8 - sda_update_cfg) * div_low + 1) * 1_000_000, clk_khz);
        if max_hold_data_ns < spec.max_data_hold_ns && min_setup_data_ns > spec.min_data_setup_ns {
            break;
        }
        sda_update_cfg -= 1;
    }

    let min_setup_start_ns = t.scl_rise_ns + spec.min_setup_start_ns;
    let stp_sta_cfg = div_round_up(
        (clk_khz * min_setup_start_ns).saturating_sub(1_000_000),
        8 * 1_000_000 * div_high,
    );
    let min_setup_stop_ns = t.scl_rise_ns + spec.min_setup_stop_ns;
    let stp_sto_cfg = div_round_up(
        (clk_khz * min_setup_stop_ns).saturating_sub(1_000_000),
        8 * 1_000_000 * div_high,
    );

    // Linux decrements these unconditionally; saturate instead of letting a
    // zero wrap around and corrupt the other CON bits.
    let sda = (sda_update_cfg.saturating_sub(1) & 7) as u32;
    let sta = (stp_sta_cfg.saturating_sub(1) & 3) as u32;
    let sto = (stp_sto_cfg.saturating_sub(1) & 3) as u32;

    Calced {
        div_low: div_low.saturating_sub(1).min(0xffff) as u32,
        div_high: div_high.saturating_sub(1).min(0xffff) as u32,
        tuning: (sda << 8) | (sta << 12) | (sto << 14),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Start,
    Write,
    Read,
    Stop,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Idle => "IDLE",
            State::Start => "START",
            State::Write => "WRITE",
            State::Read => "READ",
            State::Stop => "STOP",
        }
    }
}

enum Msg<'a> {
    Write(&'a [u8]),
    Read(&'a mut [u8]),
}

impl Msg<'_> {
    fn len(&self) -> usize {
        match self {
            Msg::Write(b) => b.len(),
            Msg::Read(b) => b.len(),
        }
    }
}

pub struct I2c {
    name: String,
    regs: Mmio,
}

struct Xfer<'r, 'a> {
    regs: &'r Mmio,
    msg: Msg<'a>,
    addr: u8,
    mode: u32,
    state: State,
    processed: usize,
    error: Option<I2cError>,
}

impl<'r, 'a> Xfer<'r, 'a> {
    fn clean_ipd(&self) {
        self.regs.w32(REG_IPD, INT_ALL);
    }

    fn start(&mut self) {
        let mut val = self.regs.r32(REG_CON) & CON_TUNING_MASK;
        self.regs.w32(REG_IEN, INT_START);
        val |= CON_EN | con_mod(self.mode) | CON_START | CON_ACTACK;
        self.regs.w32(REG_CON, val);
    }

    fn stop(&mut self, error: Option<I2cError>) {
        self.processed = 0;
        if self.error.is_none() {
            self.error = error;
        }
        // Every transfer here is a single (possibly combined) message, so
        // this is always the last message: generate a STOP.
        self.regs.w32(REG_IEN, INT_STOP);
        self.state = State::Stop;
        let ctrl = self.regs.r32(REG_CON) | CON_STOP;
        self.regs.w32(REG_CON, ctrl);
    }

    fn prepare_read(&mut self) {
        let mut len = self.msg.len() - self.processed;
        let mut con = self.regs.r32(REG_CON);
        if len > 32 {
            len = 32;
            con &= !CON_LASTACK;
        } else {
            con |= CON_LASTACK;
        }
        if self.processed != 0 {
            con &= !CON_MOD_MASK;
            con |= con_mod(CON_MOD_RX);
        }
        self.regs.w32(REG_CON, con);
        self.regs.w32(REG_MRXCNT, len as u32);
    }

    fn fill_transmit_buf(&mut self) {
        let Msg::Write(buf) = &self.msg else {
            return;
        };
        let len = buf.len();
        let mut cnt: u32 = 0;
        for i in 0..8 {
            let mut val: u32 = 0;
            for j in 0..4 {
                if self.processed == len && cnt != 0 {
                    break;
                }
                let byte = if self.processed == 0 && cnt == 0 {
                    (self.addr & 0x7f) << 1
                } else {
                    let b = buf[self.processed];
                    self.processed += 1;
                    b
                };
                val |= u32::from(byte) << (j * 8);
                cnt += 1;
            }
            self.regs.w32(TXBUFFER_BASE + 4 * i, val);
            if self.processed == len {
                break;
            }
        }
        self.regs.w32(REG_MTXCNT, cnt);
    }

    fn handle_start(&mut self, ipd: u32) {
        if ipd & INT_START == 0 {
            self.stop(Some(I2cError::Protocol {
                state: "START",
                ipd,
            }));
            self.clean_ipd();
            return;
        }
        self.regs.w32(REG_IPD, INT_START);
        let con = self.regs.r32(REG_CON) & !CON_START;
        self.regs.w32(REG_CON, con);
        if self.mode == CON_MOD_TX {
            self.regs.w32(REG_IEN, INT_MBTF | INT_NAKRCV);
            self.state = State::Write;
            self.fill_transmit_buf();
        } else {
            self.regs.w32(REG_IEN, INT_MBRF | INT_NAKRCV);
            self.state = State::Read;
            self.prepare_read();
        }
    }

    fn handle_write(&mut self, ipd: u32) {
        if ipd & INT_MBTF == 0 {
            self.stop(Some(I2cError::Protocol {
                state: "WRITE",
                ipd,
            }));
            self.clean_ipd();
            return;
        }
        self.regs.w32(REG_IPD, INT_MBTF);
        if self.processed == self.msg.len() {
            self.stop(None);
        } else {
            self.fill_transmit_buf();
        }
    }

    fn handle_read(&mut self, ipd: u32) {
        if ipd & INT_MBRF == 0 {
            return;
        }
        // A read also produces a spurious START flag; clear it too.
        self.regs.w32(REG_IPD, INT_MBRF | INT_START);
        let total = self.msg.len();
        let len = (total - self.processed).min(32);
        let mut val = 0;
        if let Msg::Read(buf) = &mut self.msg {
            for i in 0..len {
                if i % 4 == 0 {
                    val = self.regs.r32(RXBUFFER_BASE + (i / 4) * 4);
                }
                buf[self.processed] = (val >> ((i % 4) * 8)) as u8;
                self.processed += 1;
            }
        }
        if self.processed == total {
            self.stop(None);
        } else {
            self.prepare_read();
        }
    }

    fn handle_stop(&mut self, ipd: u32) {
        if ipd & INT_STOP == 0 {
            // Already stopping; record and keep waiting for STOP.
            if self.error.is_none() {
                self.error = Some(I2cError::Protocol { state: "STOP", ipd });
            }
            self.regs.w32(REG_IPD, ipd & !INT_STOP);
            return;
        }
        self.regs.w32(REG_IPD, INT_STOP);
        let con = self.regs.r32(REG_CON) & !CON_STOP;
        self.regs.w32(REG_CON, con);
        self.state = State::Idle;
    }

    /// One iteration of the (polled) interrupt handler.
    fn poll(&mut self) {
        let mut ipd = self.regs.r32(REG_IPD);
        ipd &= !(INT_BRF | INT_BTF);
        if ipd & INT_NAKRCV != 0 {
            self.regs.w32(REG_IPD, INT_NAKRCV);
            ipd &= !INT_NAKRCV;
            if self.state != State::Stop {
                self.stop(Some(I2cError::Nak));
            }
        }
        if ipd & INT_ALL == 0 {
            return;
        }
        match self.state {
            State::Start => self.handle_start(ipd),
            State::Write => self.handle_write(ipd),
            State::Read => self.handle_read(ipd),
            State::Stop => self.handle_stop(ipd),
            State::Idle => {}
        }
    }
}

impl I2c {
    pub fn new(name: &str, base: usize) -> Result<Self, String> {
        let regs = Mmio::map(base, 0x1000, true)?;
        let i2c = Self {
            name: name.to_string(),
            regs,
        };
        // Quiesce: no interrupts, no stale status.
        i2c.regs.w32(REG_IEN, 0);
        i2c.regs.w32(REG_IPD, INT_ALL);
        Ok(i2c)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Program SCL timing for the given input clock rate.
    pub fn set_timings(&self, clk_rate: u64, t: &Timings) {
        let calc = calc_v1_timings(clk_rate, t);
        let old_con = self.regs.r32(REG_CON);
        let old_div = self.regs.r32(REG_CLKDIV);
        let con = (old_con & !CON_TUNING_MASK) | calc.tuning;
        self.regs.w32(REG_CON, con);
        self.regs.w32(REG_CLKDIV, calc.clkdiv());
        let t_low_ns = 8_000_000_000u64 * (u64::from(calc.div_low) + 1) / clk_rate.max(1);
        let t_high_ns = 8_000_000_000u64 * (u64::from(calc.div_high) + 1) / clk_rate.max(1);
        info!(
            "{}: clk {} Hz, target {} Hz (rise {} ns, fall {} ns): CLKDIV {old_div:#010x} -> {:#010x}, CON {old_con:#010x} -> {con:#010x}; SCL low {t_low_ns} ns high {t_high_ns} ns",
            self.name,
            clk_rate,
            t.bus_hz,
            t.scl_rise_ns,
            t.scl_fall_ns,
            calc.clkdiv()
        );
    }

    fn run(&self, addr: u8, msg: Msg<'_>, reg: Option<&[u8]>) -> Result<(), I2cError> {
        if addr > 0x7f {
            return Err(I2cError::Invalid("address"));
        }
        if msg.len() == 0 {
            return Err(I2cError::Invalid("empty transfer"));
        }
        let addr8 = u32::from(addr & 0x7f) << 1;
        let mode = match (&msg, reg) {
            (Msg::Read(_), Some(reg)) => {
                if reg.is_empty() || reg.len() > 3 {
                    return Err(I2cError::Invalid("register address length"));
                }
                let mut raddr = 0;
                for (i, b) in reg.iter().enumerate() {
                    raddr |= u32::from(*b) << (i * 8);
                    raddr |= mrxaddr_valid(i as u32);
                }
                self.regs.w32(REG_MRXADDR, addr8 | mrxaddr_valid(0));
                self.regs.w32(REG_MRXRADDR, raddr);
                CON_MOD_REGISTER_TX
            }
            (Msg::Read(_), None) => {
                self.regs.w32(REG_MRXADDR, addr8 | 1 | mrxaddr_valid(0));
                self.regs.w32(REG_MRXRADDR, 0);
                CON_MOD_REGISTER_TX
            }
            (Msg::Write(_), None) => CON_MOD_TX,
            (Msg::Write(_), Some(_)) => return Err(I2cError::Invalid("write with register")),
        };
        let timeout = XFER_TIMEOUT + Duration::from_micros(200 * msg.len() as u64);
        let mut x = Xfer {
            regs: &self.regs,
            msg,
            addr,
            mode,
            state: State::Start,
            processed: 0,
            error: None,
        };
        x.clean_ipd();
        x.start();

        let mut start = Instant::now();
        loop {
            // Evaluate the deadline before polling so the status is always
            // checked once more after it passed (we may have been
            // descheduled for a while).
            let expired = start.elapsed() > timeout;
            let before = (x.state, x.processed);
            x.poll();
            if x.state == State::Idle {
                break;
            }
            // A late poll can complete START or a FIFO chunk and launch
            // the next operation. Give that operation its own deadline.
            // Only finite progress renews it, never a repeated status bit.
            if (x.state, x.processed) != before {
                start = Instant::now();
                continue;
            }
            if expired {
                let ipd = self.regs.r32(REG_IPD);
                let state = x.state.name();
                // Force a STOP condition, as Linux does on timeout.
                self.regs.w32(REG_IEN, 0);
                let val = (self.regs.r32(REG_CON) & CON_TUNING_MASK) | CON_EN | CON_STOP;
                self.regs.w32(REG_CON, val);
                let stop_start = Instant::now();
                while stop_start.elapsed() < Duration::from_millis(2) {
                    if self.regs.r32(REG_IPD) & INT_STOP != 0 {
                        break;
                    }
                    std::thread::yield_now();
                }
                self.regs.w32(REG_IPD, INT_ALL);
                self.regs
                    .w32(REG_CON, self.regs.r32(REG_CON) & CON_TUNING_MASK);
                return Err(I2cError::Timeout { state, ipd });
            }
            std::hint::spin_loop();
        }
        match x.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Plain write of `data` to the target.
    pub fn write(&self, addr: u8, data: &[u8]) -> Result<(), I2cError> {
        self.run(addr, Msg::Write(data), None)
    }

    /// Write a register address (1..3 bytes) then read `buf.len()` bytes
    /// after a repeated start (SMBus-style register read).
    pub fn write_read(&self, addr: u8, reg: &[u8], buf: &mut [u8]) -> Result<(), I2cError> {
        self.run(addr, Msg::Read(buf), Some(reg))
    }

    /// Read `buf.len()` consecutive registers starting at `reg`.
    pub fn read_regs(&self, addr: u8, reg: u8, buf: &mut [u8]) -> Result<(), I2cError> {
        self.write_read(addr, &[reg], buf)
    }

    pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
        let mut b = [0u8];
        self.read_regs(addr, reg, &mut b)?;
        Ok(b[0])
    }

    pub fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
        self.write(addr, &[reg, val])
    }

    /// Log the controller state (for diagnostics).
    pub fn dump(&self) {
        warn!(
            "{}: CON {:#010x} CLKDIV {:#010x} IEN {:#x} IPD {:#x}",
            self.name,
            self.regs.r32(REG_CON),
            self.regs.r32(REG_CLKDIV),
            self.regs.r32(REG_IEN),
            self.regs.r32(REG_IPD)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rk3399_200mhz_100khz() {
        let c = calc_v1_timings(
            200_000_000,
            &Timings {
                bus_hz: 100_000,
                scl_rise_ns: 600,
                scl_fall_ns: 20,
            },
        );
        assert_eq!(c.div_low, 126);
        assert_eq!(c.div_high, 122);
        assert_eq!(c.tuning, 0x1200);
    }
}
