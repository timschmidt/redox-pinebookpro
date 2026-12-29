//! Verify write masks, readback failures and companion ports on the host.
extern crate self as common;

#[path = "../../src/phy.rs"]
mod phy;

pub mod io {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub struct Bus {
        pub regs: BTreeMap<usize, u32>,
        pub writes: Vec<(usize, u32)>,
        pub ignore: Option<usize>,
        pub unmappable: Option<usize>,
        pub mapped: usize,
    }

    thread_local! { pub static BUS: RefCell<Bus> = RefCell::default(); }

    pub struct MmioRegion(usize);

    impl MmioRegion {
        pub fn map(addr: usize, len: usize, write: bool) -> Result<Self, String> {
            assert_eq!((len, write), (4, true));
            BUS.with_borrow_mut(|bus| {
                if bus.unmappable == Some(addr) {
                    return Err("cannot map".into());
                }
                bus.mapped += 1;
                Ok(Self(addr))
            })
        }

        pub fn r32(&self, off: usize) -> u32 {
            assert_eq!(off, 0);
            BUS.with_borrow(|bus| bus.regs[&self.0])
        }

        pub fn w32(&self, off: usize, value: u32) {
            assert_eq!(off, 0);
            BUS.with_borrow_mut(|bus| {
                bus.writes.push((self.0, value));
                if bus.ignore != Some(self.0) {
                    let reg = bus.regs.get_mut(&self.0).unwrap();
                    let mask = value >> 16;
                    *reg = (*reg & !mask) | (value & mask);
                }
            });
        }
    }

    impl Drop for MmioRegion {
        fn drop(&mut self) {
            BUS.with_borrow_mut(|bus| bus.mapped -= 1);
        }
    }
}

use io::BUS;
use phy::HostPhy;
const CLOCK: usize = 0xff76_0318;
const PORT0: usize = 0xff77_e458;
const PORT1: usize = 0xff77_e468;

fn reset() {
    BUS.with_borrow_mut(|bus| {
        *bus = io::Bus::default();
        bus.regs
            .extend([(CLOCK, 0xffff), (PORT0, 0x5555), (PORT1, 0x5555)]);
    });
}

#[test]
fn each_companion_pair_enables_only_its_clock_and_host_port() {
    for (base, bit, port) in [(0xfe38_0000, 5, PORT0), (0xfe3c_0000, 6, PORT1)] {
        reset();
        for phys in [base, base + 0x20000] {
            HostPhy::rk3399(phys).unwrap().power_on().unwrap();
        }
        BUS.with_borrow(|bus| {
            assert_eq!(bus.regs[&CLOCK], 0xffff ^ (1 << bit));
            assert_eq!(bus.regs[&port], 0x5556);
            assert_eq!(
                bus.writes,
                [(CLOCK, 1 << (16 + bit)), (port, 0x30002), (port, 0x30002)]
            );
            assert_eq!(bus.mapped, 0);
        });
    }
    assert!(HostPhy::rk3399(0xfe80_0000).is_none());
}

#[test]
fn map_failures_leave_both_registers_untouched() {
    for addr in [CLOCK, PORT0] {
        reset();
        BUS.with_borrow_mut(|bus| bus.unmappable = Some(addr));
        assert!(HostPhy::rk3399(0xfe3a_0000).unwrap().power_on().is_err());
        BUS.with_borrow(|bus| {
            assert!(bus.writes.is_empty());
            assert_eq!(bus.mapped, 0);
        });
    }
}

#[test]
fn ignored_write_stops_the_sequence_and_can_be_retried() {
    for addr in [CLOCK, PORT1] {
        reset();
        let phy = HostPhy::rk3399(0xfe3e_0000).unwrap();
        BUS.with_borrow_mut(|bus| bus.ignore = Some(addr));
        assert!(phy.power_on().is_err());
        BUS.with_borrow_mut(|bus| {
            assert_eq!(bus.writes.last().unwrap().0, addr);
            assert_eq!(bus.mapped, 0);
            bus.ignore = None;
        });
        phy.power_on().unwrap();
        BUS.with_borrow(|bus| assert_eq!(bus.regs[&PORT1], 0x5556));
    }
}
