//! Pinebook Pro fixed-voltage USB Power Delivery sink policy.

const FIXED_5V: u32 = (5000 / 50) << 10;
const CURRENT: u32 = 0x3ff;
const USB_COMM: u32 = 1 << 26;
const BOARD_MAX_MA: u32 = 2500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sink {
    pdo: u32,
    pub(super) operating_uw: u32,
}

impl Sink {
    /// The board describes one fixed 5 V PDO with no other supply modes.
    /// Reject unexpected limits rather than treating them as authorization
    /// to negotiate any voltage or current outside that envelope.
    pub(super) fn new(pdo: u32, operating_uw: u32) -> Option<Self> {
        let sink = Self { pdo, operating_uw };
        if pdo & !(CURRENT | USB_COMM) != FIXED_5V
            || sink.max_ma() > BOARD_MAX_MA
            || operating_uw == 0
            || operating_uw > 5000 * sink.max_ma()
        {
            return None;
        }
        Some(sink)
    }

    pub(super) fn max_ma(self) -> u32 {
        (self.pdo & CURRENT) * 10
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinebook_sink_limits() {
        let pdo = FIXED_5V | USB_COMM | 250;
        let sink = Sink::new(pdo, 1_000_000).unwrap();
        assert_eq!(sink.max_ma(), 2500);
        assert_eq!(Sink::new(FIXED_5V | 50, 2_500_000).unwrap().max_ma(), 500);
        for bad in [pdo | (1 << 30), FIXED_5V, FIXED_5V | 251, (180 << 10) | 200] {
            assert_eq!(Sink::new(bad, 1_000_000), None);
        }
        assert_eq!(Sink::new(pdo, 0), None);
        assert_eq!(Sink::new(pdo, 12_500_001), None);
    }
}
