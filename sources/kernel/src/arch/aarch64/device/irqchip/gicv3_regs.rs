//! GICv3 register programming for non-secure EL1, without LPI/ITS support.
//! Kept independent of system registers so the MMIO sequence can be tested.

pub(crate) const FRAME_SIZE: usize = 0x1_0000;
pub(crate) const REDIST_SIZE: usize = 2 * FRAME_SIZE;
const CTLR: usize = 0;
const TYPER: usize = 4;
const PIDR2: usize = 0xffe8;
const IGROUPR: usize = 0x80;
const ISENABLER: usize = 0x100;
const ICENABLER: usize = 0x180;
const ICPENDR: usize = 0x280;
const ICACTIVER: usize = 0x380;
const IPRIORITYR: usize = 0x400;
const ICFGR: usize = 0xc00;
const IROUTER: usize = 0x6000;
const GICR_TYPER: usize = 8;
const GICR_WAKER: usize = 0x14;
const ARE_NS: u32 = 1 << 4;
const DS: u32 = 1 << 6;
const DIST_RWP: u32 = 1 << 31;
const REDIST_RWP: u32 = 1 << 3;
const PROCESSOR_SLEEP: u32 = 1 << 1;
const CHILDREN_ASLEEP: u32 = 1 << 2;
const LAST: u64 = 1 << 4;
const VLPIS: u64 = 1 << 1;
const POLL_LIMIT: usize = 100_000;
pub(crate) const MPIDR_AFFINITY_MASK: u64 = 0xff00_ffff_ff;

pub(crate) trait RegisterIo {
    fn read32(&self, address: usize) -> u32;
    fn read64(&self, address: usize) -> u64;
    fn write32(&self, address: usize, value: u32);
    fn write64(&self, address: usize, value: u64);
    fn barrier(&self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegisterError {
    InvalidRange,
    UnsupportedVersion,
    MissingRedistributor,
    InvalidInterrupt,
    Timeout,
}

pub(crate) fn affinity(mpidr: u64) -> u32 {
    ((mpidr >> 8) & 0xff00_0000) as u32 | (mpidr & 0x00ff_ffff) as u32
}

#[derive(Debug)]
pub(crate) struct Registers<I> {
    io: I,
    pub(crate) distributor: usize,
    pub(crate) redistributor: usize,
    pub(crate) irq_count: u32,
}

impl<I: RegisterIo> Registers<I> {
    /// Reconstruct an already discovered CPU-local view. The caller retains
    /// the validated MMIO ranges and ensures this is the executing PE's GICR.
    pub(crate) unsafe fn from_local(
        io: I,
        distributor: usize,
        redistributor: usize,
        irq_count: u32,
    ) -> Self {
        Self {
            io,
            distributor,
            redistributor,
            irq_count,
        }
    }

    pub(crate) fn discover(
        io: I,
        distributor: (usize, usize),
        regions: &[(usize, usize)],
        stride: Option<usize>,
        mpidr: u64,
    ) -> Result<Self, RegisterError> {
        let valid_range = |base: usize, size: usize, minimum: usize| {
            base != 0
                && base.is_multiple_of(8)
                && size >= minimum
                && base.checked_add(size).is_some()
        };
        if !valid_range(distributor.0, distributor.1, FRAME_SIZE)
            || stride.is_some_and(|s| s < REDIST_SIZE || !s.is_multiple_of(FRAME_SIZE))
        {
            return Err(RegisterError::InvalidRange);
        }
        if !matches!(io.read32(distributor.0 + PIDR2) & 0xf0, 0x30 | 0x40) {
            return Err(RegisterError::UnsupportedVersion);
        }
        let mut found = None;
        for &(base, size) in regions {
            if !valid_range(base, size, REDIST_SIZE) {
                return Err(RegisterError::InvalidRange);
            }
            let mut offset = 0;
            while offset <= size - REDIST_SIZE {
                let current = base + offset;
                if !matches!(io.read32(current + PIDR2) & 0xf0, 0x30 | 0x40) {
                    return Err(RegisterError::UnsupportedVersion);
                }
                let typer = io.read64(current + GICR_TYPER);
                if (typer >> 32) as u32 == affinity(mpidr) {
                    found = Some(current);
                    break;
                }
                if typer & LAST != 0 {
                    break;
                }
                let minimum_stride = if typer & VLPIS != 0 {
                    4 * FRAME_SIZE
                } else {
                    REDIST_SIZE
                };
                let step = stride.unwrap_or(minimum_stride);
                if step < minimum_stride {
                    return Err(RegisterError::InvalidRange);
                }
                let Some(next) = offset.checked_add(step) else {
                    break;
                };
                offset = next;
            }
            if found.is_some() {
                break;
            }
        }
        let redistributor = found.ok_or(RegisterError::MissingRedistributor)?;
        let irq_count = (((io.read32(distributor.0 + TYPER) & 0x1f) + 1) * 32).min(1020);
        Ok(Self {
            io,
            distributor: distributor.0,
            redistributor,
            irq_count,
        })
    }

    fn wait_clear(&self, address: usize, mask: u32) -> Result<(), RegisterError> {
        for _ in 0..POLL_LIMIT {
            if self.io.read32(address) & mask == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(RegisterError::Timeout)
    }

    pub(crate) fn init_distributor(&self, boot_mpidr: u64) -> Result<(), RegisterError> {
        let base = self.distributor;
        // Disable group delivery before setting ARE. Preserve the security
        // configuration and any already-enabled affinity routing.
        let control = self.io.read32(base + CTLR) & (DS | ARE_NS);
        self.io.write32(base + CTLR, control);
        self.wait_clear(base + CTLR, DIST_RWP)?;
        self.io.write32(base + CTLR, control | ARE_NS);
        self.wait_clear(base + CTLR, DIST_RWP)?;
        if self.io.read32(base + CTLR) & ARE_NS == 0 {
            return Err(RegisterError::UnsupportedVersion);
        }
        for irq in (32..self.irq_count).step_by(32) {
            let word = (irq / 32) as usize * 4;
            self.io.write32(base + ICENABLER + word, u32::MAX);
            self.io.write32(base + ICPENDR + word, u32::MAX);
            self.io.write32(base + ICACTIVER + word, u32::MAX);
            self.io.write32(base + IGROUPR + word, u32::MAX);
        }
        self.wait_clear(base + CTLR, DIST_RWP)?;
        for irq in (32..self.irq_count).step_by(16) {
            self.io.write32(base + ICFGR + (irq / 16) as usize * 4, 0);
        }
        for irq in (32..self.irq_count).step_by(4) {
            self.io
                .write32(base + IPRIORITYR + irq as usize, 0xa0a0_a0a0);
        }
        // IROUTER contains MPIDR affinity fields in their original positions.
        // GICR_TYPER's packed affinity value is not an IROUTER value.
        for irq in 32..self.irq_count {
            self.io.write64(
                base + IROUTER + irq as usize * 8,
                boot_mpidr & MPIDR_AFFINITY_MASK,
            );
        }
        self.io.barrier();
        self.io.write32(base + CTLR, control | ARE_NS | 3);
        self.wait_clear(base + CTLR, DIST_RWP)
    }

    pub(crate) fn init_redistributor(&self) -> Result<(), RegisterError> {
        let base = self.redistributor;
        let waker = self.io.read32(base + GICR_WAKER);
        self.io.write32(base + GICR_WAKER, waker & !PROCESSOR_SLEEP);
        self.wait_clear(base + GICR_WAKER, CHILDREN_ASLEEP)?;
        let sgi = base + FRAME_SIZE;
        self.io.write32(sgi + ICENABLER, u32::MAX);
        self.wait_clear(base + CTLR, REDIST_RWP)?;
        self.io.write32(sgi + ICPENDR, u32::MAX);
        self.io.write32(sgi + ICACTIVER, u32::MAX);
        self.io.write32(sgi + IGROUPR, u32::MAX);
        for irq in (0..32).step_by(4) {
            self.io.write32(sgi + IPRIORITYR + irq, 0xa0a0_a0a0);
        }
        // SGIs have fixed edge triggering; only reset the PPI configuration.
        self.io.write32(sgi + ICFGR + 4, 0);
        self.io.barrier();
        self.wait_clear(base + CTLR, REDIST_RWP)
    }

    fn interrupt_base(&self, irq: u32) -> Result<usize, RegisterError> {
        if irq >= self.irq_count {
            return Err(RegisterError::InvalidInterrupt);
        }
        Ok(if irq < 32 {
            self.redistributor + FRAME_SIZE
        } else {
            self.distributor
        })
    }

    pub(crate) fn set_enabled(&self, irq: u32, enabled: bool) -> Result<(), RegisterError> {
        let base = self.interrupt_base(irq)?;
        // These registers are write-one-to-set/clear. A read/modify/write can
        // change other interrupts and is unnecessary.
        self.io.write32(
            base + if enabled { ISENABLER } else { ICENABLER } + (irq / 32) as usize * 4,
            1 << (irq % 32),
        );
        self.io.barrier();
        if !enabled {
            if irq < 32 {
                self.wait_clear(self.redistributor + CTLR, REDIST_RWP)?;
            } else {
                self.wait_clear(self.distributor + CTLR, DIST_RWP)?;
            }
        }
        Ok(())
    }

    pub(crate) fn configure(&self, irq: u32, flags: u32) -> Result<(), RegisterError> {
        let base = self.interrupt_base(irq)?;
        if irq < 16 {
            return Err(RegisterError::InvalidInterrupt);
        }
        let edge = match flags & 0xf {
            1 => true,
            4 => false,
            8 if irq < 32 => false, // architected PPI polarity is fixed
            _ => return Err(RegisterError::InvalidInterrupt),
        };
        let address = base + ICFGR + (irq / 16) as usize * 4;
        let shift = (irq % 16) * 2;
        let value = self.io.read32(address) & !(3 << shift);
        self.io
            .write32(address, value | (u32::from(edge) << (shift + 1)));
        self.io.barrier();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap};

    const DIST: usize = 0xfee0_0000;
    const REDIST: usize = 0xfef0_0000;

    #[derive(Default, Debug)]
    struct FakeIo {
        values: RefCell<BTreeMap<usize, u64>>,
        writes: RefCell<std::vec::Vec<(usize, u64)>>,
        stuck_waker: bool,
        stuck_rwp: bool,
    }
    impl RegisterIo for FakeIo {
        fn read32(&self, address: usize) -> u32 {
            let value = self.read64(address) as u32;
            if address == DIST && self.stuck_rwp {
                value | DIST_RWP
            } else {
                value
            }
        }
        fn read64(&self, address: usize) -> u64 {
            *self.values.borrow().get(&address).unwrap_or(&0)
        }
        fn write32(&self, address: usize, value: u32) {
            let value = if address == REDIST + GICR_WAKER && !self.stuck_waker {
                value & !CHILDREN_ASLEEP
            } else {
                value
            };
            self.write64(address, u64::from(value));
        }
        fn write64(&self, address: usize, value: u64) {
            self.writes.borrow_mut().push((address, value));
            self.values.borrow_mut().insert(address, value);
        }
        fn barrier(&self) {}
    }
    fn hardware() -> FakeIo {
        let io = FakeIo::default();
        {
            let mut values = io.values.borrow_mut();
            values.insert(DIST + PIDR2, 0x30);
            values.insert(DIST + TYPER, 5); // 192 interrupt IDs
                                            // RK3399 has four little cores and two big cores, in two clusters.
            for (index, mpidr) in [0, 1, 2, 3, 0x100, 0x101].into_iter().enumerate() {
                values.insert(REDIST + index * REDIST_SIZE + PIDR2, 0x30);
                values.insert(
                    REDIST + index * REDIST_SIZE + GICR_TYPER,
                    (u64::from(affinity(mpidr)) << 32) | if index == 5 { LAST } else { 0 },
                );
            }
        }
        io
    }
    fn registers(io: FakeIo, mpidr: u64) -> Registers<FakeIo> {
        Registers::discover(
            io,
            (DIST, FRAME_SIZE),
            &[(REDIST, 6 * REDIST_SIZE)],
            None,
            mpidr,
        )
        .unwrap()
    }

    #[test]
    fn finds_each_rk3399_core_by_affinity_instead_of_cpu_index() {
        for (index, mpidr) in [0, 1, 2, 3, 0x100, 0x101].into_iter().enumerate() {
            let regs = registers(hardware(), mpidr);
            assert_eq!(regs.redistributor, REDIST + index * REDIST_SIZE);
            assert_eq!(regs.irq_count, 192);
        }
        assert_eq!(affinity(0x12_8034_5678), 0x1234_5678);
    }

    #[test]
    fn distributor_routes_spis_by_full_affinity_without_v2_target_registers() {
        let regs = registers(hardware(), 0x101);
        regs.init_distributor(0x101).unwrap();
        assert_eq!(regs.io.read64(DIST + IROUTER + 132 * 8), 0x101);
        assert_eq!(regs.io.read32(DIST), ARE_NS | 3);
        let writes = regs.io.writes.borrow();
        assert!(!writes
            .iter()
            .any(|&(address, _)| (DIST + 0x800..DIST + 0xc00).contains(&address)));
        assert!(!writes.iter().any(|&(address, _)| address == DIST + 0xf00));
        assert!(writes.contains(&(DIST + IGROUPR + 16, u64::from(u32::MAX))));
    }

    #[test]
    fn local_timer_enable_uses_sgi_frame_and_uart_enable_uses_distributor() {
        let regs = registers(hardware(), 0);
        regs.init_redistributor().unwrap();
        regs.set_enabled(27, true).unwrap();
        regs.set_enabled(132, true).unwrap();
        let writes = regs.io.writes.borrow();
        assert!(writes.contains(&(REDIST + FRAME_SIZE + ISENABLER, 1 << 27)));
        assert!(writes.contains(&(DIST + ISENABLER + 16, 1 << 4)));
        assert!(!writes
            .iter()
            .any(|&(address, _)| address == DIST + ISENABLER));
    }

    #[test]
    fn disabling_one_interrupt_does_not_copy_other_enabled_bits() {
        let regs = registers(hardware(), 0);
        regs.io
            .values
            .borrow_mut()
            .insert(DIST + ICENABLER + 16, u64::from(u32::MAX));
        regs.set_enabled(132, false).unwrap();
        assert_eq!(
            regs.io.writes.borrow().last(),
            Some(&(DIST + ICENABLER + 16, 1 << 4))
        );
    }

    #[test]
    fn trigger_configuration_preserves_neighboring_interrupts() {
        let regs = registers(hardware(), 0);
        let address = DIST + ICFGR + 32;
        regs.io
            .values
            .borrow_mut()
            .insert(address, u64::from(u32::MAX));
        regs.configure(132, 4).unwrap();
        assert_eq!(regs.io.read32(address), u32::MAX & !(3 << 8));
        regs.configure(132, 1).unwrap();
        assert_eq!(regs.io.read32(address), (u32::MAX & !(3 << 8)) | (2 << 8));
        assert_eq!(regs.configure(132, 8), Err(RegisterError::InvalidInterrupt));
        assert_eq!(
            regs.set_enabled(192, true),
            Err(RegisterError::InvalidInterrupt)
        );
        regs.configure(27, 8).unwrap();
    }

    #[test]
    fn rejects_truncated_regions_bad_versions_and_missing_affinity() {
        assert!(matches!(
            Registers::discover(hardware(), (DIST, 4096), &[], None, 0),
            Err(RegisterError::InvalidRange)
        ));
        assert!(matches!(
            Registers::discover(
                hardware(),
                (DIST, FRAME_SIZE),
                &[(REDIST, FRAME_SIZE)],
                None,
                0
            ),
            Err(RegisterError::InvalidRange)
        ));
        assert!(matches!(
            Registers::discover(
                hardware(),
                (DIST, FRAME_SIZE),
                &[(REDIST, 6 * REDIST_SIZE)],
                None,
                0x102
            ),
            Err(RegisterError::MissingRedistributor)
        ));
        let io = hardware();
        io.values.borrow_mut().insert(REDIST + PIDR2, 0x20);
        assert!(matches!(
            Registers::discover(io, (DIST, FRAME_SIZE), &[(REDIST, REDIST_SIZE)], None, 0),
            Err(RegisterError::UnsupportedVersion)
        ));
    }

    #[test]
    fn honors_last_frame_and_explicit_stride() {
        let io = hardware();
        io.values.borrow_mut().insert(REDIST + GICR_TYPER, LAST);
        assert!(matches!(
            Registers::discover(
                io,
                (DIST, FRAME_SIZE),
                &[(REDIST, 6 * REDIST_SIZE)],
                None,
                1
            ),
            Err(RegisterError::MissingRedistributor)
        ));
        let io = hardware();
        let next = REDIST + 4 * FRAME_SIZE;
        io.values
            .borrow_mut()
            .insert(next + GICR_TYPER, (0x100 << 32) | LAST);
        let regs = Registers::discover(
            io,
            (DIST, FRAME_SIZE),
            &[(REDIST, 6 * REDIST_SIZE)],
            Some(4 * FRAME_SIZE),
            0x100,
        )
        .unwrap();
        assert_eq!(regs.redistributor, next);
    }

    #[test]
    fn redistributor_wakeup_and_distributor_rwp_time_out() {
        let mut io = hardware();
        io.stuck_waker = true;
        io.values.borrow_mut().insert(
            REDIST + GICR_WAKER,
            u64::from(PROCESSOR_SLEEP | CHILDREN_ASLEEP),
        );
        let regs = registers(io, 0);
        assert_eq!(regs.init_redistributor(), Err(RegisterError::Timeout));
        let mut io = hardware();
        io.stuck_rwp = true;
        assert_eq!(
            registers(io, 0).init_distributor(0),
            Err(RegisterError::Timeout)
        );
    }
}
