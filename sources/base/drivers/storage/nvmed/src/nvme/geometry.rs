/// See NVME spec section 5.15.2.1.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub(super) struct IdentifyNamespaceData {
    pub nsze: u64,
    pub ncap: u64,
    pub nuse: u64,

    pub nsfeat: u8,
    pub nlbaf: u8,
    pub flbas: u8,
    pub mc: u8,

    pub dpc: u8,
    pub dps: u8,
    pub nmic: u8,
    pub rescap: u8,
    // 32
    pub fpi: u8,
    pub dlfeat: u8,
    pub nawun: u16,

    pub nawupf: u16,
    pub nacwu: u16,
    // 40
    pub nabsn: u16,
    pub nabo: u16,

    pub nabspf: u16,
    pub noiob: u16,
    // 48
    pub nvmcap: u128,
    // 64
    pub npwg: u16,
    pub npwa: u16,
    pub npdg: u16,
    pub npda: u16,
    // 72
    pub nows: u16,
    pub _rsvd1: [u8; 18],
    // 92
    pub anagrpid: u32,
    pub _rsvd2: [u8; 3],
    pub nsattr: u8,

    // 100
    pub nvmsetid: u16,
    pub endgid: u16,
    pub nguid: [u8; 16],
    pub eui64: u64,

    pub lba_format_support: [LbaFormat; 64],
    pub vendor_specific: [u8; 3712],
}

impl IdentifyNamespaceData {
    pub fn size_in_blocks(&self) -> u64 {
        self.nsze
    }
    pub fn capacity_in_blocks(&self) -> u64 {
        self.ncap
    }
    /// FLBAS[6:5] contain index bits 5:4 only for namespaces with
    /// more than sixteen formats. Bit 4 describes metadata placement.
    fn format_index(&self) -> usize {
        let high = if self.nlbaf >= 16 {
            (self.flbas & 0x60) >> 1
        } else {
            0
        };
        usize::from(high | (self.flbas & 0xf))
    }

    pub(super) fn block_size(&self, max_transfer: usize) -> Result<u64, &'static str> {
        if self.ncap == 0 || self.ncap > self.nsze {
            return Err("invalid capacity");
        }
        let index = self.format_index();
        if index > usize::from(self.nlbaf) || self.nlbaf >= 64 {
            return Err("invalid formatted LBA index");
        }
        let format = self.lba_format_support[index];
        if format.metadata_size() != 0 {
            // Neither separate metadata buffers nor extended LBAs
            // are part of the driver's I/O commands.
            return Err("unsupported metadata");
        }
        let size = format.lba_data_size().ok_or("invalid LBA size")?;
        if size > max_transfer as u64 {
            return Err("block exceeds transfer limit");
        }
        if self.nsze.checked_mul(size).is_none() {
            return Err("namespace size overflow");
        }
        Ok(size)
    }
}

const _: () = assert!(core::mem::size_of::<IdentifyNamespaceData>() == 4096);
const _: () = assert!(core::mem::offset_of!(IdentifyNamespaceData, lba_format_support) == 128);

#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct LbaFormat(pub u32);

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RelativePerformance {
    Best = 0b00,
    Better,
    Good,
    Degraded,
}
impl Ord for RelativePerformance {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // higher performance is better, hence reversed
        Ord::cmp(&(*self as u8), &(*other as u8)).reverse()
    }
}
impl PartialOrd for RelativePerformance {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(Ord::cmp(self, other))
    }
}

impl LbaFormat {
    pub fn relative_performance(&self) -> RelativePerformance {
        match (self.0 >> 24) & 0b11 {
            0b00 => RelativePerformance::Best,
            0b01 => RelativePerformance::Better,
            0b10 => RelativePerformance::Good,
            0b11 => RelativePerformance::Degraded,
            _ => unreachable!(),
        }
    }
    pub fn is_available(&self) -> bool {
        self.log_lba_data_size() != 0
    }
    pub fn log_lba_data_size(&self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }
    pub fn lba_data_size(&self) -> Option<u64> {
        if self.log_lba_data_size() < 9 {
            return None;
        }
        if self.log_lba_data_size() >= 32 {
            return None;
        }
        Some(1u64 << self.log_lba_data_size())
    }
    pub fn metadata_size(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn namespace() -> IdentifyNamespaceData {
        // The descriptor consists entirely of integer fields.
        let mut ns: IdentifyNamespaceData = unsafe { core::mem::zeroed() };
        ns.nsze = 1024;
        ns.ncap = 512;
        ns.lba_format_support[0] = LbaFormat(9 << 16);
        ns
    }

    #[test]
    fn format_index_depends_on_number_of_formats() {
        let mut ns = namespace();
        ns.flbas = 0x60;
        assert_eq!(ns.block_size(4096), Ok(512));
        ns.nlbaf = 47;
        assert!(ns.block_size(4096).is_err());
        ns.nlbaf = 48;
        ns.lba_format_support[48] = LbaFormat(12 << 16);
        assert_eq!(ns.block_size(4096), Ok(4096));
        ns.flbas = 1;
        ns.nlbaf = 0;
        assert!(ns.block_size(4096).is_err());
    }

    #[test]
    fn never_issue_io_with_unmapped_metadata() {
        let mut ns = namespace();
        ns.lba_format_support[0] = LbaFormat((9 << 16) | 8);
        for flags in [0, 0x10] {
            ns.flbas = flags;
            assert_eq!(ns.block_size(4096), Err("unsupported metadata"));
        }
    }

    #[test]
    fn invalid_capacity_or_transfer_size() {
        let mut ns = namespace();
        assert_eq!(ns.size_in_blocks(), 1024);
        assert_eq!(ns.capacity_in_blocks(), 512);
        for exponent in [0, 8, 13, 31, 32, 255] {
            ns.lba_format_support[0] = LbaFormat(exponent << 16);
            assert!(ns.block_size(4096).is_err());
        }
        for (blocks, capacity) in [(0, 0), (1, 0), (1, 2), (u64::MAX, 1)] {
            let mut ns = namespace();
            ns.nsze = blocks;
            ns.ncap = capacity;
            assert!(ns.block_size(4096).is_err());
        }
    }
}
