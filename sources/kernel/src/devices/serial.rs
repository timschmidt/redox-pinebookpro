use syscall::MmioPtr;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use syscall::Pio;

use crate::{
    devices::{uart_16550, uart_dw_apb, uart_meson, uart_pl011},
    scheme::debug::{debug_input, debug_notify},
    sync::CleanLockToken,
};

#[allow(dead_code)]
pub enum SerialKind {
    NotPresent,
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    Ns16550Pio(uart_16550::SerialPort<Pio<u8>>),
    Ns16550u8(uart_16550::SerialPort<MmioPtr<u8>>),
    Ns16550u32(uart_16550::SerialPort<MmioPtr<u32>>),
    DwApb(uart_dw_apb::SerialPort),
    Meson(uart_meson::SerialPort),
    Pl011(uart_pl011::SerialPort),
}

impl SerialKind {
    #[cfg(target_arch = "aarch64")]
    pub fn init_full(&mut self) -> Result<(), ()> {
        match self {
            Self::NotPresent => Err(()),
            Self::Meson(inner) => inner.init_full(),
            _ => Ok(()),
        }
    }

    #[cfg(target_arch = "aarch64")]
    pub fn enable_irq(&mut self) {
        //TODO: implement for NS16550
        match self {
            Self::NotPresent => {}
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Self::Ns16550Pio(_) => {}
            Self::Ns16550u8(_) => {}
            Self::Ns16550u32(_) => {}
            Self::DwApb(inner) => inner.enable_irq(),
            Self::Meson(inner) => inner.enable_irq(),
            Self::Pl011(inner) => inner.enable_irq(),
        }
    }

    pub fn receive(&mut self, token: &mut CleanLockToken) {
        //TODO: make PL011 receive work the same way as NS16550
        match self {
            Self::NotPresent => {}
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Self::Ns16550Pio(inner) => {
                while let Some(c) = inner.receive() {
                    debug_input(c, token);
                }
                debug_notify(token);
            }
            Self::Ns16550u8(inner) => {
                while let Some(c) = inner.receive() {
                    debug_input(c, token);
                }
                debug_notify(token);
            }
            Self::Ns16550u32(inner) => {
                while let Some(c) = inner.receive() {
                    debug_input(c, token);
                }
                debug_notify(token);
            }
            Self::DwApb(inner) => {
                while let Some(c) = inner.receive() {
                    if magic_key(c) {
                        let mut buf = [0u8; 64];
                        let msg = magic_report(&mut buf);
                        inner.write(msg);
                        #[cfg(target_arch = "aarch64")]
                        crate::arch::device::hangdiag::report("magic key");
                    }
                    debug_input(c, token);
                }
                debug_notify(token);
            }
            Self::Meson(inner) => inner.receive(token),
            Self::Pl011(inner) => inner.receive(token),
        }
    }

    /// Drains up to `buf.len()` received bytes without handing them to the debug scheme, so
    /// that the caller can do that after releasing the serial port lock. Returns the number of
    /// bytes stored. Ports without a byte-wise receive path deliver their input directly and
    /// return 0.
    pub fn receive_bytes(&mut self, buf: &mut [u8], token: &mut CleanLockToken) -> usize {
        let mut n = 0;
        match self {
            Self::NotPresent => {}
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Self::Ns16550Pio(inner) => {
                while n < buf.len() && let Some(c) = inner.receive() {
                    buf[n] = c;
                    n += 1;
                }
            }
            Self::Ns16550u8(inner) => {
                while n < buf.len() && let Some(c) = inner.receive() {
                    buf[n] = c;
                    n += 1;
                }
            }
            Self::Ns16550u32(inner) => {
                while n < buf.len() && let Some(c) = inner.receive() {
                    buf[n] = c;
                    n += 1;
                }
            }
            Self::DwApb(inner) => {
                while n < buf.len() && let Some(c) = inner.receive() {
                    if magic_key(c) {
                        let mut report = [0u8; 64];
                        let msg = magic_report(&mut report);
                        inner.write(msg);
                        #[cfg(target_arch = "aarch64")]
                        crate::arch::device::hangdiag::report("magic key");
                    }
                    buf[n] = c;
                    n += 1;
                }
            }
            Self::Meson(inner) => inner.receive(token),
            Self::Pl011(inner) => inner.receive(token),
        }
        n
    }

    pub fn write(&mut self, buf: &[u8]) {
        match self {
            Self::NotPresent => {}
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Self::Ns16550Pio(inner) => inner.write(buf),
            Self::Ns16550u8(inner) => inner.write(buf),
            Self::Ns16550u32(inner) => inner.write(buf),
            Self::DwApb(inner) => inner.write(buf),
            Self::Meson(inner) => inner.write(buf),
            Self::Pl011(inner) => inner.write(buf),
        }
    }
}

// Required for use in static mutex
unsafe impl Send for SerialKind {}

/// Serial "magic" keys for unattended hardware debugging, handled in the
/// receive interrupt without taking any locks:
/// - three Ctrl-\\ (0x1c) in a row: immediate firmware reset
/// - three Ctrl-] (0x1d) in a row: print a liveness line with the CPU id
fn magic_key(c: u8) -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    static LAST: AtomicU8 = AtomicU8::new(0);
    static COUNT: AtomicU8 = AtomicU8::new(0);
    let count = if LAST.swap(c, Ordering::Relaxed) == c {
        COUNT.fetch_add(1, Ordering::Relaxed) + 1
    } else {
        COUNT.store(1, Ordering::Relaxed);
        1
    };
    if count < 3 {
        return false;
    }
    match c {
        0x1c => {
            COUNT.store(0, Ordering::Relaxed);
            #[cfg(target_arch = "aarch64")]
            unsafe {
                crate::arch::stop::magic_reset();
            }
        }
        0x1d => {
            COUNT.store(0, Ordering::Relaxed);
            return true;
        }
        _ => {}
    }
    false
}

fn magic_report(buf: &mut [u8; 64]) -> &[u8] {
    use core::fmt::Write;
    struct W<'a>(&'a mut [u8], usize);
    impl Write for W<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &b in s.as_bytes() {
                if self.1 < self.0.len() {
                    self.0[self.1] = b;
                    self.1 += 1;
                }
            }
            Ok(())
        }
    }
    let mut w = W(buf, 0);
    let _ = write!(
        w,
        "\r\n[magic] kernel alive: irq on cpu {} of {}\r\n",
        crate::cpu_id().get(),
        crate::cpu_count()
    );
    let n = w.1;
    &buf[..n]
}
