//! Register layout checks and the two CC.EN transitions, independent of MMIO.
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub(super) struct Caps(u64);

impl Caps {
    // Doorbells for the admin and one I/O queue pair.
    pub(super) const DOORBELLS: usize = 4;

    pub(super) fn decode(low: u32, high: u32, bar_size: usize) -> Result<Self, &'static str> {
        if low == u32::MAX || high == u32::MAX {
            return Err("unreadable capabilities");
        }
        let caps = Self(u64::from(low) | (u64::from(high) << 32));
        if caps.max_queue_entries() < 2 {
            return Err("I/O queue cannot hold a command");
        }
        if caps.min_page_size() != 4096 {
            return Err("controller requires a page larger than 4 KiB");
        }
        if caps.doorbell(Self::DOORBELLS - 1) + 4 > bar_size {
            return Err("doorbells outside BAR0");
        }
        Ok(caps)
    }

    pub(super) fn matches(self, low: u32, high: u32) -> bool {
        self.0 == u64::from(low) | (u64::from(high) << 32)
    }

    pub(super) fn doorbell(self, index: usize) -> usize {
        assert!(index < Self::DOORBELLS);
        let dstrd = (self.0 >> 32) & 0xf;
        0x1000 + index * (4 << dstrd)
    }

    /// Maximum entries of an I/O queue (MQES + 1).
    fn max_queue_entries(self) -> usize {
        (self.0 & 0xffff) as usize + 1
    }

    /// Largest supported power of two up to `wanted`.
    pub(super) fn io_queue_len(self, wanted: usize) -> usize {
        let max = self.max_queue_entries().min(wanted);
        1 << (usize::BITS - 1 - max.leading_zeros())
    }

    /// Smallest page size (CAP.MPSMIN), in bytes, also the unit of MDTS.
    pub(super) fn min_page_size(self) -> usize {
        4096 << ((self.0 >> 48) & 0xf)
    }

    /// An exponent too large for usize is also above our buffer cap.
    pub(super) fn transfer_limit(self, mdts: u8, cap: usize) -> usize {
        if mdts == 0 {
            return cap;
        }
        1usize
            .checked_shl(u32::from(mdts))
            .and_then(|pages| self.min_page_size().checked_mul(pages))
            .unwrap_or(cap)
            .min(cap)
    }

    /// CAP.TO is in 500 ms units for both transitions. Preserve the
    /// previous one-second allowance for short or zero timeouts.
    pub(super) fn timeout(self) -> Duration {
        Duration::from_millis(500 * ((self.0 >> 24) & 0xff).max(2))
    }
}

pub(super) fn wait_ready(
    enable: bool,
    mut status: impl FnMut() -> u32,
    mut retry: impl FnMut() -> bool,
) -> Result<(), &'static str> {
    const RDY: u32 = 1;
    const CFS: u32 = 2;
    loop {
        let csts = status();
        if csts == u32::MAX {
            return Err("controller disappeared");
        }
        // A reset may be needed precisely because CFS was set.
        if enable && csts & CFS != 0 {
            return Err("controller fatal status");
        }
        if (csts & RDY != 0) == enable {
            return Ok(());
        }
        if !retry() {
            return Err("controller ready timeout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_limits_and_doorbell_stride() {
        let caps = Caps::decode(127, 0, 0x1010).unwrap();
        assert_eq!(caps.io_queue_len(256), 128);
        assert_eq!(caps.io_queue_len(64), 64);
        assert_eq!(caps.doorbell(3), 0x100c);
        assert_eq!(Caps::decode(98, 1, 0x101c).unwrap().io_queue_len(256), 64);
        assert!(Caps::decode(127, 1, 0x101b).is_err());
        assert!(Caps::decode(127, 15, 0x4000).is_err());
    }

    #[test]
    fn mdts_cannot_wrap_to_zero() {
        let caps = Caps::decode(127, 0, 8192).unwrap();
        let cap = 2 * 1024 * 1024;
        for mdts in [0, 9, 20, 52, 63, 255] {
            assert_eq!(caps.transfer_limit(mdts, cap), cap);
        }
        assert_eq!(caps.transfer_limit(5, cap), 128 * 1024);
    }

    #[test]
    fn restore_requires_the_same_doorbell_and_queue_capabilities() {
        let caps = Caps::decode(127, 1, 0x2000).unwrap();
        assert!(caps.matches(127, 1));
        assert!(!caps.matches(127, 0));
        assert!(!caps.matches(63, 1));
        assert!(!caps.matches(u32::MAX, u32::MAX));
    }

    #[test]
    fn unusable_controller() {
        for (low, high) in [(0, 0), (u32::MAX, 0), (7, u32::MAX), (7, 1 << 16)] {
            assert!(Caps::decode(low, high, 0x4000).is_err());
        }
    }

    #[test]
    fn half_second_units_with_one_second_floor() {
        for (to, ms) in [(0, 1000), (1, 1000), (3, 1500), (30, 15000), (255, 127500)] {
            let caps = Caps::decode((to << 24) | 0xff, 0, 8192).unwrap();
            assert_eq!(caps.timeout(), Duration::from_millis(ms));
        }
    }

    #[test]
    fn reset_can_clear_fatal_status_but_enable_must_fail() {
        let mut reset = [3, 2].into_iter();
        assert!(wait_ready(false, || reset.next().unwrap(), || true).is_ok());
        let mut enable = [0, 0, 1].into_iter();
        assert!(wait_ready(true, || enable.next().unwrap(), || true).is_ok());
        for status in [2, 3, u32::MAX] {
            assert!(wait_ready(true, || status, || panic!("unexpected retry")).is_err());
        }
        assert!(wait_ready(false, || u32::MAX, || panic!("unexpected retry")).is_err());
    }

    #[test]
    fn bounded_in_both_directions() {
        for enable in [false, true] {
            let mut polls = 0;
            let err = wait_ready(
                enable,
                || u32::from(!enable),
                || {
                    polls += 1;
                    polls < 3
                },
            );
            assert!(err.is_err());
            assert_eq!(polls, 3);
        }
    }
}
