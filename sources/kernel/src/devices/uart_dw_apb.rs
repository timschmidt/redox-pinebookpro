//! Firmware-initialized DesignWare APB console, with 32-bit registers at stride 4.
//!
//! Keep the firmware baud clock, divisor, line format and pinmux. In particular,
//! RK3399 uses a programmable CRU clock and cannot use the PC's 115200 divisor.

use core::ptr::{read_volatile, write_volatile};

const DATA: usize = 0x00;
const IER: usize = 0x04;
const IIR: usize = 0x08;
const LCR: usize = 0x0c;
const LSR: usize = 0x14;
const USR: usize = 0x7c;
const DLAB: u32 = 1 << 7;
const DATA_READY: u32 = 1;
const THR_EMPTY: u32 = 1 << 5;

pub const REGISTER_SIZE: usize = USR + size_of::<u32>();

pub struct SerialPort {
    base: usize,
}

impl SerialPort {
    /// # Safety
    /// `base` must map at least REGISTER_SIZE bytes of exclusively owned,
    /// aligned device memory for a clocked, firmware-configured DW APB UART.
    pub unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn write_reg(&mut self, offset: usize, value: u32) {
        unsafe { write_volatile((self.base + offset) as *mut u32, value) }
    }

    pub fn init_early(&mut self) -> Result<(), ()> {
        // DLAB aliases DATA and IER to the baud divisor registers. Do not
        // change LCR to recover: DW may reject that write while busy.
        if self.read(LCR) & DLAB != 0 {
            return Err(());
        }
        // RX interrupts must wait until the kernel's interrupt handler exists.
        self.write_reg(IER, 0);
        self.ack_busy();
        Ok(())
    }

    pub fn enable_irq(&mut self) {
        // Receive-data and receive-timeout interrupts, without TX interrupts.
        self.write_reg(IER, 1);
    }

    fn ack_busy(&self) {
        // DW's busy-detect interrupt (IIR=7) is cleared by reading USR.
        // A normal 16550 LSR/RBR drain alone leaves this interrupt asserted.
        if self.read(IIR) & 0x0f == 7 {
            let _ = self.read(USR);
        }
    }

    pub fn receive(&mut self) -> Option<u8> {
        self.ack_busy();
        (self.read(LSR) & DATA_READY != 0).then(|| self.read(DATA) as u8)
    }

    fn send(&mut self, byte: u8) {
        while self.read(LSR) & THR_EMPTY == 0 {
            core::hint::spin_loop();
        }
        self.write_reg(DATA, u32::from(byte));
    }

    pub fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match byte {
                8 | 0x7f => {
                    self.send(8);
                    self.send(b' ');
                    self.send(8);
                }
                b'\n' => {
                    self.send(b'\r');
                    self.send(b'\n');
                }
                _ => self.send(byte),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_preserves_firmware_line_and_clock_configuration() {
        let mut registers = [0xa5a5_0000u32; REGISTER_SIZE / 4];
        registers[LCR / 4] = 3;
        let before = registers;
        let mut port = unsafe { SerialPort::new(registers.as_mut_ptr() as usize) };
        port.init_early().unwrap();
        assert_eq!(registers[IER / 4], 0);
        for index in 0..registers.len() {
            if index != IER / 4 {
                assert_eq!(registers[index], before[index]);
            }
        }
        port.enable_irq();
        assert_eq!(registers[IER / 4], 1);
    }

    #[test]
    fn refuses_divisor_alias_without_touching_hardware() {
        let mut registers = [0x1357u32; REGISTER_SIZE / 4];
        registers[LCR / 4] = DLAB | 3;
        let before = registers;
        let mut port = unsafe { SerialPort::new(registers.as_mut_ptr() as usize) };
        assert_eq!(port.init_early(), Err(()));
        assert_eq!(registers, before);
    }

    #[test]
    fn transmits_and_polls_receive_at_dw_register_offsets() {
        let mut registers = [0u32; REGISTER_SIZE / 4];
        registers[LSR / 4] = THR_EMPTY;
        let mut port = unsafe { SerialPort::new(registers.as_mut_ptr() as usize) };
        assert_eq!(port.receive(), None);
        port.write(b"Z");
        assert_eq!(registers[DATA / 4], u32::from(b'Z'));
        port.write_reg(LSR, THR_EMPTY | DATA_READY);
        port.write_reg(DATA, 0x141);
        assert_eq!(port.receive(), Some(b'A'));
    }
}
