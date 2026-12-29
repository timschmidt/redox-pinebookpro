//! Minimal ARM PL330 (DMA-330) driver: a channel running a cyclic program
//! between a ring in memory and a peripheral FIFO, with the position read
//! from the channel's source (playback) or destination (capture) address
//! register. Encodings as in Linux drivers/dma/pl330.c.

use std::thread;
use std::time::{Duration, Instant};

use log::info;

use crate::mmio::Mmio;

const DS: usize = 0x000;
const CS0: usize = 0x100;
const CPC0: usize = 0x104;
const SA0: usize = 0x400;
const DA0: usize = 0x404;
const DBGSTATUS: usize = 0xd00;
const DBGCMD: usize = 0xd04;
const DBGINST0: usize = 0xd08;
const DBGINST1: usize = 0xd0c;
const CR0: usize = 0xe00;

const DS_NS: u32 = 1 << 9;

const CC_SRCINC: u32 = 1 << 0;
const CC_DSTINC: u32 = 1 << 14;
const CC_SRCNS: u32 = 1 << 9;
const CC_DSTNS: u32 = 1 << 23;

pub struct Pl330 {
    regs: Mmio,
    chan: u8,
    ns: bool,
}

/// A program for one cyclic transfer, assembled into `buf`.
struct Asm {
    code: Vec<u8>,
}

impl Asm {
    fn mov(&mut self, rd: u8, val: u32) {
        self.code.extend_from_slice(&[0xbc, rd]);
        self.code.extend_from_slice(&val.to_le_bytes());
    }
    fn here(&self) -> usize {
        self.code.len()
    }
    fn lp(&mut self, lc1: bool, count: u32) -> usize {
        assert!((1..=256).contains(&count));
        self.code
            .extend_from_slice(&[0x20 | (u8::from(lc1) << 1), (count - 1) as u8]);
        self.here()
    }
    fn lpend(&mut self, lc1: bool, body: usize) {
        let jump = self.here() - body;
        self.code
            .extend_from_slice(&[0x38 | (u8::from(lc1) << 2), jump as u8]);
    }
    /// DMALPFE: DMALPEND with nf = 0. The lc bit must be 1 (as Linux
    /// emits it); with lc = 0 the PL330 faults with an undefined
    /// instruction.
    fn lpend_forever(&mut self, body: usize) {
        let jump = self.here() - body;
        self.code.extend_from_slice(&[0x2c, jump as u8]);
    }
}

impl Pl330 {
    pub fn new(base: usize, chan: u8) -> Result<Self, String> {
        let regs = Mmio::map(base, 0x1000, true)?;
        let ds = regs.r32(DS);
        let cr0 = regs.r32(CR0);
        let ns = ds & DS_NS != 0;
        info!(
            "pl330 @ {base:#x}: DS {ds:#x} ({}), CR0 {cr0:#x}: {} channels, {} peripherals",
            if ns { "non-secure" } else { "secure" },
            ((cr0 >> 4) & 7) + 1,
            ((cr0 >> 12) & 0x1f) + 1
        );
        Ok(Self { regs, chan, ns })
    }

    fn wait_dbg_idle(&self) -> Result<(), String> {
        let start = Instant::now();
        while self.regs.r32(DBGSTATUS) & 1 != 0 {
            if start.elapsed() > Duration::from_millis(10) {
                return Err("pl330: debug interface busy".into());
            }
        }
        Ok(())
    }

    /// Execute one instruction through the debug interface, on the manager
    /// thread or on our channel thread.
    fn exec(&self, insn: &[u8], on_channel: bool) -> Result<(), String> {
        self.wait_dbg_idle()?;
        let mut val = (u32::from(insn[0]) << 16) | (u32::from(insn[1]) << 24);
        if on_channel {
            val |= 1 | (u32::from(self.chan) << 8);
        }
        self.regs.w32(DBGINST0, val);
        let mut imm = [0u8; 4];
        let n = insn.len().saturating_sub(2).min(4);
        imm[..n].copy_from_slice(&insn[2..2 + n]);
        self.regs.w32(DBGINST1, u32::from_le_bytes(imm));
        self.regs.w32(DBGCMD, 0);
        Ok(())
    }

    pub fn channel_state(&self) -> u32 {
        self.regs.r32(CS0 + 8 * usize::from(self.chan)) & 0xf
    }

    pub fn stop(&self) -> Result<(), String> {
        // A previous DMAGO could still be in the debug interface.
        self.wait_dbg_idle()?;
        if self.channel_state() != 0 {
            // DMAKILL on the channel thread.
            self.exec(&[0x01, 0x00], true)?;
            let start = Instant::now();
            while self.channel_state() != 0 {
                if start.elapsed() > Duration::from_millis(100) {
                    return Err(format!(
                        "pl330: channel {} does not stop (state {})",
                        self.chan,
                        self.channel_state()
                    ));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Assemble a program that forever copies `len` bytes between the ring
    /// at `ring` and the peripheral FIFO register `fifo`, in bursts of 8
    /// words on request line `periph`: from the ring to the FIFO when
    /// `to_device`, else from the FIFO into the ring. `len` must be a
    /// multiple of 32 bytes, at most 2 MiB, and above 8 KiB a multiple of
    /// 8 KiB.
    pub fn cyclic_program(&self, ring: u32, len: usize, fifo: u32, periph: u8, to_device: bool) -> Vec<u8> {
        const BURST_WORDS: u32 = 8;
        let bursts = len / (4 * BURST_WORDS as usize);
        assert!(bursts > 0 && bursts * 32 == len && bursts <= 256 * 256);
        let ns = if self.ns { CC_SRCNS | CC_DSTNS } else { 0 };
        let ccr = if to_device { CC_SRCINC } else { CC_DSTINC }
            | (2 << 1) // source burst size: 4 bytes
            | ((BURST_WORDS - 1) << 4)
            | (2 << 15) // destination burst size: 4 bytes
            | ((BURST_WORDS - 1) << 18)
            | ns;
        let (outer, inner) = if bursts <= 256 {
            (1, bursts as u32)
        } else {
            assert!(bursts % 256 == 0);
            ((bursts / 256) as u32, 256)
        };
        let p = periph << 3;
        let mut a = Asm { code: Vec::new() };
        a.mov(1, ccr); // CCR
        // The FIFO end: DAR when writing to the device, SAR when reading.
        a.mov(if to_device { 2 } else { 0 }, fifo);
        a.code.extend_from_slice(&[0x35, p]); // DMAFLUSHP
        let top = a.here();
        // The ring end, rewound each time round.
        a.mov(if to_device { 0 } else { 2 }, ring);
        let body1 = a.lp(true, outer);
        let body0 = a.lp(false, inner);
        a.code.extend_from_slice(&[0x32, p]); // DMAWFP burst
        if to_device {
            a.code.push(0x07); // DMALDB
            a.code.extend_from_slice(&[0x2b, p]); // DMASTPB
        } else {
            a.code.extend_from_slice(&[0x27, p]); // DMALDPB
            a.code.push(0x0b); // DMASTB
        }
        a.lpend(false, body0);
        a.lpend(true, body1);
        a.lpend_forever(top);
        a.code.push(0x00); // DMAEND (not reached)
        a.code
    }

    /// Start our channel at the program at physical address `prog`.
    pub fn start(&self, prog: u32) -> Result<(), String> {
        self.stop()?;
        let mut go = vec![0xa0 | (u8::from(self.ns) << 1), self.chan];
        go.extend_from_slice(&prog.to_le_bytes());
        self.exec(&go, false)?;
        let start = Instant::now();
        loop {
            // RK3399 TRM DMAC_CS: waiting for a peripheral is normal
            // before I2S starts. A faulting channel has not started.
            match self.channel_state() {
                1..=5 | 7 => return Ok(()),
                0xe | 0xf => {
                    let status = self.status();
                    self.stop()?;
                    return Err(format!("pl330: fault on start: {status}"));
                }
                _ if start.elapsed() > Duration::from_millis(10) => {
                    let status = self.status();
                    self.stop()?;
                    return Err(format!("pl330: failed to start: {status}"));
                }
                _ => {}
            }
        }
    }

    /// Current source address of the channel.
    pub fn source_addr(&self) -> u32 {
        self.regs.r32(SA0 + 0x20 * usize::from(self.chan))
    }

    /// Current destination address of the channel.
    pub fn dest_addr(&self) -> u32 {
        self.regs.r32(DA0 + 0x20 * usize::from(self.chan))
    }

    pub fn status(&self) -> String {
        let c = usize::from(self.chan);
        format!(
            "CS {:#x} CPC {:#x} SA {:#x} DA {:#x} FTR {:#x}",
            self.regs.r32(CS0 + 8 * c),
            self.regs.r32(CPC0 + 8 * c),
            self.regs.r32(SA0 + 0x20 * c),
            self.regs.r32(DA0 + 0x20 * c),
            self.regs.r32(0x40 + 4 * c)
        )
    }
}
