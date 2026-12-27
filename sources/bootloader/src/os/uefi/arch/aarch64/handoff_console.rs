//! Bounded diagnostic output after UEFI console services cease to be usable.
//! Only enabled for the known Pinebook Pro UART2 register layout. The port is
//! already configured by firmware; do not change its divisor, clock or format.
use core::ptr::{read_volatile, write_volatile};

pub(super) struct HandoffConsole {
    base: usize,
}

impl HandoffConsole {
    pub(super) fn base(&self) -> usize {
        self.base
    }

    pub(super) fn from_dtb(bytes: &[u8]) -> Option<Self> {
        let fdt = fdt::Fdt::new(bytes).ok()?;
        if !fdt
            .find_node("/")?
            .compatible()?
            .all()
            .any(|s| s == "pine64,pinebook-pro")
        {
            return None;
        }
        let node = fdt.find_node("/serial@ff1a0000")?;
        if !node.compatible()?.all().any(|s| s == "snps,dw-apb-uart")
            || node.property("reg-shift")?.as_usize()? != 2
            || node.property("reg-io-width")?.as_usize()? != 4
        {
            return None;
        }
        let reg = node.reg()?.next()?;
        let base = reg.starting_address as usize;
        if base != 0xff1a0000 || reg.size? < 0x80 {
            return None;
        }
        Some(Self { base })
    }

    pub(super) fn write(&self, bytes: &[u8]) -> bool {
        // A write to offset zero with DLAB set changes the baud divisor.
        if unsafe { read_volatile((self.base + 0x0c) as *const u32) } & (1 << 7) != 0 {
            return false;
        }
        for &byte in bytes {
            let mut ready = false;
            for _ in 0..100_000 {
                if unsafe { read_volatile((self.base + 0x14) as *const u32) } & (1 << 5) != 0 {
                    ready = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !ready {
                return false;
            }
            unsafe {
                write_volatile(self.base as *mut u32, u32::from(byte));
            }
        }
        true
    }
}

pub(super) fn mark(console: &Option<HandoffConsole>, bytes: &[u8]) -> bool {
    console.as_ref().is_some_and(|c| c.write(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_does_not_reprogram_uart() {
        let mut registers = [0x1234u32; 32];
        registers[5] = 1 << 5;
        let before = registers;
        let console = HandoffConsole {
            base: registers.as_mut_ptr() as usize,
        };
        assert!(console.write(b"R0"));
        assert_eq!(registers[0], u32::from(b'0'));
        assert_eq!(&registers[1..], &before[1..]);
    }

    #[test]
    fn stuck_uart_cannot_block_handoff_forever() {
        let mut registers = [0u32; 32];
        let console = HandoffConsole {
            base: registers.as_mut_ptr() as usize,
        };
        assert!(!console.write(b"R0"));
        assert_eq!(registers, [0; 32]);
    }

    #[test]
    fn divisor_latch_is_never_written() {
        let mut registers = [0u32; 32];
        registers[3] = 1 << 7;
        registers[5] = 1 << 5;
        let before = registers;
        let console = HandoffConsole {
            base: registers.as_mut_ptr() as usize,
        };
        assert!(!console.write(b"R0"));
        assert_eq!(registers, before);
    }
}
