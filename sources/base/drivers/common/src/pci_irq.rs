//! Query the ACPI PCI routing table for a root-bus INTx pin.
//! A read/write call takes six bytes and returns a little-endian u32 GSI.

pub const PATH: &str = "/scheme/acpi/pci-irq";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciIrq {
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    /// PCI configuration space numbering, INTA=1 through INTD=4.
    pub pin: u8,
}

impl PciIrq {
    pub fn encode(self) -> [u8; 6] {
        let [lo, hi] = self.segment.to_le_bytes();
        [lo, hi, self.bus, self.device, self.function, self.pin]
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let [lo, hi, bus, device @ 0..=31, function @ 0..=7, pin @ 1..=4] = *bytes else {
            return None;
        };
        Some(Self {
            segment: u16::from_le_bytes([lo, hi]),
            bus,
            device,
            function,
            pin,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let q = PciIrq {
            segment: 0x1234,
            bus: 0xff,
            device: 31,
            function: 7,
            pin: 4,
        };
        assert_eq!(q.encode(), [0x34, 0x12, 255, 31, 7, 4]);
        assert_eq!(PciIrq::decode(&q.encode()), Some(q));
        assert!(PciIrq::decode(&q.encode()[..5]).is_none());
        for bad in [
            PciIrq { pin: 0, ..q },
            PciIrq { pin: 5, ..q },
            PciIrq { device: 32, ..q },
            PciIrq { function: 8, ..q },
        ] {
            assert_eq!(PciIrq::decode(&bad.encode()), None);
        }
    }
}
