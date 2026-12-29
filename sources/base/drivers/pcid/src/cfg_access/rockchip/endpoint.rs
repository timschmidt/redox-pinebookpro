//! Configuration of the direct endpoint on bus 1, device 0.
//! All AXI accesses, including BAR sizing, go through the same L0 check.
pub(super) trait Port {
    fn in_l0(&self) -> bool;
    fn axi_read(&self, address: usize) -> u32;
    fn axi_write(&self, address: usize, value: u32);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    InvalidAddress,
    LinkDown,
    NoResponse,
    NotEndpoint,
    DecodeEnabled,
    InvalidBar(u16),
    NoSpace(u16),
    Readback(u16),
    ChangedEndpoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub address: u32,
    pub size: u32,
    pub wide: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Function {
    pub id: u32,
    class_revision: u32,
    subsystem: u32,
    interrupt_pin: u8,
    pub multifunction: bool,
    pub windows: [Option<Window>; 6],
}

pub(super) struct Endpoint<'a, P> {
    pub port: &'a P,
    pub function: u8,
}

impl<P: Port> Endpoint<'_, P> {
    fn address(&self, offset: u16) -> Result<usize, Error> {
        if self.function > 7 || offset >= 4096 || offset & 3 != 0 {
            return Err(Error::InvalidAddress);
        }
        if !self.port.in_l0() {
            return Err(Error::LinkDown);
        }
        Ok((1 << 20) | (usize::from(self.function) << 12) | usize::from(offset))
    }

    pub fn read(&self, offset: u16) -> Result<u32, Error> {
        Ok(self.port.axi_read(self.address(offset)?))
    }

    pub fn write(&self, offset: u16, value: u32) -> Result<(), Error> {
        self.port.axi_write(self.address(offset)?, value);
        Ok(())
    }

    /// Configure a type 0 function with a non-CRS vendor/device ID.
    /// Leave decoding disabled until the PCI client claims the function,
    /// including on a partial failure. Never attempt cleanup over a lost link.
    pub fn configure(&self, id: u32, next: &mut u64, end: u64) -> Result<Function, Error> {
        if matches!(id as u16, 0 | 1 | 0xffff) {
            return Err(Error::NoResponse);
        }
        let header = self.read(0x0c)?;
        if (header >> 16) & 0x7f != 0 {
            return Err(Error::NotEndpoint);
        }
        let cmd = self.read(4)? & 0xffff;
        if cmd == 0xffff {
            return Err(Error::NoResponse);
        }
        // Never write the W1C status bits in the upper half.
        self.write(4, cmd & !7)?;
        if self.read(4)? & 7 != 0 {
            return Err(Error::DecodeEnabled);
        }

        let mut windows = [None; 6];
        let mut slot = 0;
        while slot < windows.len() {
            let offset = 0x10 + 4 * slot as u16;
            let original = self.read(offset)?;
            if original == u32::MAX {
                return Err(Error::NoResponse);
            }
            if original & 1 != 0 {
                // The host bridge has no I/O window.
                slot += 1;
                continue;
            }
            let wide = match original & 6 {
                0 => false,
                4 if slot + 1 < windows.len() => true,
                _ => return Err(Error::InvalidBar(offset)),
            };
            self.write(offset, u32::MAX)?;
            if wide {
                self.write(offset + 4, u32::MAX)?;
            }
            let low = self.read(offset)?;
            if low & 0xf != original & 0xf {
                return Err(Error::InvalidBar(offset));
            }
            if low == 0 && original == 0 {
                // Unimplemented registers read as zero and ignore writes.
                slot += 1;
                continue;
            }
            // An all-ones high word is normal for a small 64-bit BAR.
            let high = if wide {
                self.read(offset + 4)?
            } else {
                u32::MAX
            };
            let mask = (u64::from(high) << 32) | u64::from(low & !0xf);
            let size = mask.wrapping_neg();
            if !size.is_power_of_two() {
                return Err(Error::InvalidBar(offset));
            }
            let address = next.checked_add(size - 1).ok_or(Error::NoSpace(offset))? & mask;
            let limit = address.checked_add(size).ok_or(Error::NoSpace(offset))?;
            if limit > end || limit > (1 << 32) || size > u64::from(u32::MAX) {
                return Err(Error::NoSpace(offset));
            }
            let window = Window {
                address: address as u32,
                size: size as u32,
                wide,
            };
            self.write(offset, window.address)?;
            if wide {
                self.write(offset + 4, 0)?;
            }
            if self.read(offset)? != (window.address | (original & 0xf))
                || (wide && self.read(offset + 4)? != 0)
            {
                return Err(Error::Readback(offset));
            }
            windows[slot] = Some(window);
            *next = limit;
            slot += if wide { 2 } else { 1 };
        }

        if self.read(0)? != id {
            return Err(Error::NoResponse);
        }
        let class_revision = self.read(0x08)?;
        let subsystem = self.read(0x2c)?;
        let interrupt_pin = (self.read(0x3c)? >> 8) as u8;
        if class_revision == u32::MAX || interrupt_pin > 4 {
            return Err(Error::NoResponse);
        }
        Ok(Function {
            id,
            class_revision,
            subsystem,
            interrupt_pin,
            multifunction: header & (1 << 23) != 0,
            windows,
        })
    }
}

/// After PERST# the endpoint has decoding disabled. First verify every
/// function and its newly assigned windows, then re-enable memory and bus
/// mastering only for clients which still own a channel. This bridge uses
/// legacy INTx, with a fixed GIC route for every pin.
pub(super) fn restore_claims(
    port: &impl Port,
    expected: &[Option<Function>; 8],
    found: &[Option<Function>; 8],
    claimed: impl Fn(u8) -> bool,
) -> Result<(), Error> {
    if found != expected || found[0].is_none() {
        return Err(Error::ChangedEndpoint);
    }
    for (index, function) in found.iter().enumerate() {
        let Some(function) = function else { continue };
        if !claimed(index as u8) {
            continue;
        }
        let ep = Endpoint {
            port,
            function: index as u8,
        };
        if ep.read(0)? != function.id {
            return Err(Error::ChangedEndpoint);
        }
        let cmd = ep.read(4)? & 0xffff;
        if cmd == 0xffff {
            return Err(Error::NoResponse);
        }
        // Clear INTx disable and I/O enable. Never write status W1C bits.
        ep.write(4, (cmd & !0x401) | 0x6)?;
        if ep.read(4)? & 0x407 != 0x6 {
            return Err(Error::Readback(4));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const ID: u32 = 0x2522_8086;
    const START: u64 = 0xfa00_0000;
    const END: u64 = 0xfbe0_0000;

    struct Mock {
        regs: RefCell<[u32; 16]>,
        masks: [u32; 6],
        requests: Cell<usize>,
        link_until: usize,
        ignore: Option<usize>,
    }

    impl Mock {
        fn new() -> Self {
            let mut regs = [0; 16];
            regs[0] = ID;
            regs[1] = 0x8010_0107;
            regs[4] = 4; // 16 KiB 64-bit memory
            regs[6] = 8; // 1 MiB prefetchable
            regs[7] = 1; // I/O
            Self {
                regs: RefCell::new(regs),
                masks: [0xffff_c004, u32::MAX, 0xfff0_0008, 0xffff_ff01, 0, 0],
                requests: Cell::new(0),
                link_until: usize::MAX,
                ignore: None,
            }
        }

        fn access(&self, address: usize) -> usize {
            assert!(self.in_l0(), "AXI request sent with link down");
            assert_eq!(address >> 12, 0x100);
            assert_eq!(address & 3, 0);
            self.requests.set(self.requests.get() + 1);
            (address & 0xfff) / 4
        }

        fn configure(&self) -> Result<Function, Error> {
            let mut next = START;
            Endpoint {
                port: self,
                function: 0,
            }
            .configure(ID, &mut next, END)
        }
    }

    impl Port for Mock {
        fn in_l0(&self) -> bool {
            self.requests.get() < self.link_until
        }

        fn axi_read(&self, address: usize) -> u32 {
            let index = self.access(address);
            self.regs.borrow()[index]
        }

        fn axi_write(&self, address: usize, value: u32) {
            let index = self.access(address);
            if self.ignore == Some(index) && value != u32::MAX {
                return;
            }
            let mut regs = self.regs.borrow_mut();
            match index {
                1 => {
                    assert_eq!(value & 0xffff_0000, 0);
                    regs[index] = value;
                }
                4..=9 => {
                    assert_eq!(regs[1] & 7, 0, "decoding was left enabled while sizing");
                    let mask = self.masks[index - 4];
                    if index == 5 {
                        regs[index] = value & mask;
                    } else {
                        assert_eq!(regs[index] & 1, 0, "unexpected I/O BAR write");
                        regs[index] = (value & mask & !0xf) | (mask & 0xf);
                    }
                }
                _ => panic!("write outside BARs and command register"),
            }
        }
    }

    #[test]
    fn assigns_both_widths_with_alignment_and_no_io() {
        let port = Mock::new();
        port.regs.borrow_mut()[3] |= 1 << 23;
        let mut next = START;
        let f = Endpoint {
            port: &port,
            function: 0,
        }
        .configure(ID, &mut next, END)
        .unwrap();
        assert_eq!(f.id, ID);
        assert!(f.multifunction);
        assert_eq!(
            f.windows[0],
            Some(Window {
                address: START as u32,
                size: 0x4000,
                wide: true
            })
        );
        assert_eq!(
            f.windows[2],
            Some(Window {
                address: 0xfa10_0000,
                size: 1 << 20,
                wide: false
            })
        );
        assert_eq!(f.windows.iter().flatten().count(), 2);
        assert_eq!(next, 0xfa20_0000);
        assert_eq!(port.regs.borrow()[1], 0x100);
    }

    fn scanned(mock: &Mock) -> [Option<Function>; 8] {
        let mut functions = [None; 8];
        functions[0] = Some(mock.configure().unwrap());
        functions
    }

    #[test]
    fn resume_only_reenables_existing_claims_on_an_identical_endpoint() {
        let original = scanned(&Mock::new());
        let port = Mock::new();
        port.regs.borrow_mut()[1] |= 1 << 10;
        let found = scanned(&port);
        restore_claims(&port, &original, &found, |_| false).unwrap();
        assert_eq!(port.regs.borrow()[1] & 0x407, 0x400);
        restore_claims(&port, &original, &found, |n| n == 0).unwrap();
        assert_eq!(port.regs.borrow()[1] & 0x407, 6);
    }

    #[test]
    fn changed_function_geometry_or_identity_never_enables_dma() {
        let port = Mock::new();
        let original = scanned(&port);
        for field in 0..7 {
            let mut found = original;
            let f = found[0].as_mut().unwrap();
            match field {
                0 => f.id ^= 1,
                1 => f.class_revision ^= 1,
                2 => f.subsystem ^= 1,
                3 => f.interrupt_pin ^= 1,
                4 => f.windows[0].as_mut().unwrap().size *= 2,
                5 => found[0] = None,
                _ => found[1] = original[0],
            }
            assert_eq!(
                restore_claims(&port, &original, &found, |_| true),
                Err(Error::ChangedEndpoint)
            );
        }
        assert_eq!(port.regs.borrow()[1] & 7, 0);
    }

    #[test]
    fn resume_detects_ignored_command_write_and_link_loss() {
        let mut port = Mock::new();
        let original = scanned(&port);
        port.ignore = Some(1);
        assert_eq!(
            restore_claims(&port, &original, &original, |_| true),
            Err(Error::Readback(4))
        );
        port.ignore = None;
        for i in 0..4 {
            port.link_until = port.requests.get() + i;
            assert_eq!(
                restore_claims(&port, &original, &original, |_| true),
                Err(Error::LinkDown)
            );
        }
    }

    #[test]
    fn link_loss_before_each_individual_request() {
        let good = Mock::new();
        good.configure().unwrap();
        for n in 0..good.requests.get() {
            let port = Mock {
                link_until: n,
                ..Mock::new()
            };
            assert_eq!(port.configure().unwrap_err(), Error::LinkDown);
            assert_eq!(port.requests.get(), n);
        }
    }

    #[test]
    fn rejects_missing_controller_and_bad_requests_before_access() {
        let port = Mock::new();
        let ep = Endpoint {
            port: &port,
            function: 0,
        };
        let mut next = START;
        for id in [0, 0xffff_0001, u32::MAX] {
            assert_eq!(
                ep.configure(id, &mut next, END).unwrap_err(),
                Error::NoResponse
            );
        }
        for offset in [1, 3, 0xfff, 0x1000] {
            assert_eq!(ep.read(offset), Err(Error::InvalidAddress));
            assert_eq!(ep.write(offset, 0), Err(Error::InvalidAddress));
        }
        assert_eq!(
            Endpoint {
                port: &port,
                function: 8
            }
            .read(0),
            Err(Error::InvalidAddress)
        );
        assert_eq!(port.requests.get(), 0);
    }

    #[test]
    fn rejects_truncated_wide_bar_and_bad_masks() {
        let mut port = Mock::new();
        port.regs.borrow_mut()[9] = 4;
        assert_eq!(port.configure().unwrap_err(), Error::InvalidBar(0x24));
        for (low, high) in [(0xffff_e804, u32::MAX), (4, 0), (u32::MAX, u32::MAX)] {
            port = Mock::new();
            port.masks[0] = low;
            port.masks[1] = high;
            assert_eq!(port.configure().unwrap_err(), Error::InvalidBar(0x10));
        }
    }

    #[test]
    fn fails_closed_on_window_exhaustion_or_ignored_writes() {
        let port = Mock::new();
        let mut next = END - 0x1000;
        let ep = Endpoint {
            port: &port,
            function: 0,
        };
        assert_eq!(
            ep.configure(ID, &mut next, END).unwrap_err(),
            Error::NoSpace(0x10)
        );
        assert_eq!(port.regs.borrow()[1] & 7, 0);
        let port = Mock {
            ignore: Some(1),
            ..Mock::new()
        };
        assert_eq!(port.configure().unwrap_err(), Error::DecodeEnabled);
        let port = Mock {
            ignore: Some(5),
            ..Mock::new()
        };
        assert_eq!(port.configure().unwrap_err(), Error::Readback(0x10));
        let port = Mock::new();
        port.regs.borrow_mut()[1] = u32::MAX;
        assert_eq!(port.configure().unwrap_err(), Error::NoResponse);
    }
}
