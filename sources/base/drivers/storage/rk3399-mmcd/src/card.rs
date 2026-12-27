//! Card-side (SD / MMC protocol) definitions shared by both host drivers.

/// Standard block size used for all transfers.
pub const BLOCK_SIZE: usize = 512;

/// Maximum number of blocks transferred by one CMD18/CMD25.
pub const MAX_BLOCKS_PER_CMD: usize = 256;

// Card status (R1) bits
pub const R1_OUT_OF_RANGE: u32 = 1 << 31;
pub const R1_ADDRESS_ERROR: u32 = 1 << 30;
pub const R1_BLOCK_LEN_ERROR: u32 = 1 << 29;
pub const R1_WP_VIOLATION: u32 = 1 << 26;
pub const R1_LOCK_UNLOCK_FAILED: u32 = 1 << 24;
pub const R1_CARD_ECC_FAILED: u32 = 1 << 21;
pub const R1_CC_ERROR: u32 = 1 << 20;
pub const R1_ERROR: u32 = 1 << 19;
pub const R1_SWITCH_ERROR: u32 = 1 << 7;
pub const R1_READY_FOR_DATA: u32 = 1 << 8;
pub const R1_APP_CMD: u32 = 1 << 5;

/// Error bits that indicate that a read/write command (or the programming
/// that followed it) failed.
pub const R1_XFER_ERRORS: u32 = R1_OUT_OF_RANGE
    | R1_ADDRESS_ERROR
    | R1_BLOCK_LEN_ERROR
    | R1_WP_VIOLATION
    | R1_LOCK_UNLOCK_FAILED
    | R1_CARD_ECC_FAILED
    | R1_CC_ERROR
    | R1_ERROR;

pub fn r1_state(status: u32) -> u32 {
    (status >> 9) & 0xf
}

pub const STATE_TRAN: u32 = 4;
pub const STATE_PRG: u32 = 7;

pub fn state_name(state: u32) -> &'static str {
    match state {
        0 => "idle",
        1 => "ready",
        2 => "ident",
        3 => "stby",
        4 => "tran",
        5 => "data",
        6 => "rcv",
        7 => "prg",
        8 => "dis",
        _ => "?",
    }
}

/// A 128-bit CSD/CID register in "spec layout": `raw[0]` holds bits 31..0
/// (bits 7..1 being the CRC7), `raw[3]` holds bits 127..96.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reg128 {
    pub raw: [u32; 4],
}

impl Reg128 {
    /// Extract bits `hi..=lo`.
    pub fn bits(&self, hi: u32, lo: u32) -> u64 {
        assert!(hi >= lo && hi < 128 && hi - lo < 64);
        let mut v: u64 = 0;
        for bit in (lo..=hi).rev() {
            let word = self.raw[(bit / 32) as usize];
            v = (v << 1) | u64::from((word >> (bit % 32)) & 1);
        }
        v
    }

    /// Build from SDHCI response registers, which hold bits 127..8 of the
    /// R2 response shifted down by 8 (the CRC byte is stripped).
    pub fn from_sdhci(resp: [u32; 4]) -> Self {
        let mut raw = [0u32; 4];
        raw[0] = resp[0] << 8;
        for i in 1..4 {
            raw[i] = (resp[i] << 8) | (resp[i - 1] >> 24);
        }
        Self { raw }
    }
}

/// Capacity in 512-byte blocks computed from an SD CSD.
pub fn sd_csd_blocks(csd: &Reg128) -> Option<u64> {
    match csd.bits(127, 126) {
        0 => Some(csd_v1_bytes(csd) / BLOCK_SIZE as u64),
        // CSD 2.0 (SDHC/SDXC): C_SIZE is 22 bits at 69:48
        1 => Some((csd.bits(69, 48) + 1) * 1024),
        // CSD 3.0 (SDUC): C_SIZE is 28 bits at 75:48
        2 => Some((csd.bits(75, 48) + 1) * 1024),
        _ => None,
    }
}

/// Capacity in bytes from the "version 1" CSD layout (also used by MMC).
pub fn csd_v1_bytes(csd: &Reg128) -> u64 {
    let c_size = csd.bits(73, 62);
    let c_size_mult = csd.bits(49, 47);
    let read_bl_len = csd.bits(83, 80);
    (c_size + 1) << (c_size_mult + 2 + read_bl_len)
}

/// Card command classes from the CSD (bits 95:84).
pub fn csd_ccc(csd: &Reg128) -> u32 {
    csd.bits(95, 84) as u32
}

pub fn sd_cid_string(cid: &Reg128) -> String {
    let mid = cid.bits(127, 120);
    let oid = cid.bits(119, 104) as u16;
    let mut name = String::new();
    for i in 0..5u32 {
        let hi = 103 - i * 8;
        let c = cid.bits(hi, hi - 7) as u8;
        name.push(if c.is_ascii_graphic() { c as char } else { '?' });
    }
    let prv = cid.bits(63, 56);
    let psn = cid.bits(55, 24);
    let year = 2000 + cid.bits(19, 12);
    let month = cid.bits(11, 8);
    let oid_bytes = oid.to_be_bytes();
    format!(
        "MID {mid:#04x} OID {}{} name '{name}' rev {}.{} serial {psn:#010x} date {year}-{month:02}",
        printable(oid_bytes[0]),
        printable(oid_bytes[1]),
        prv >> 4,
        prv & 0xf
    )
}

pub fn mmc_cid_string(cid: &Reg128) -> String {
    let mid = cid.bits(127, 120);
    let mut name = String::new();
    for i in 0..6u32 {
        let hi = 103 - i * 8;
        let c = cid.bits(hi, hi - 7) as u8;
        name.push(printable(c));
    }
    let prv = cid.bits(55, 48);
    let psn = cid.bits(47, 16);
    format!(
        "MID {mid:#04x} name '{}' rev {}.{} serial {psn:#010x}",
        name.trim_end(),
        prv >> 4,
        prv & 0xf
    )
}

fn printable(c: u8) -> char {
    if c.is_ascii_graphic() || c == b' ' {
        c as char
    } else {
        '?'
    }
}

/// Human-readable size.
pub fn size_string(blocks: u64) -> String {
    let bytes = blocks * BLOCK_SIZE as u64;
    if bytes >= 1 << 30 {
        format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1u64 << 20) as f64)
    }
}

/// Copy little-endian FIFO words into a byte buffer.
#[inline]
pub fn put_word(buf: &mut [u8], word_idx: usize, word: u32) {
    let i = word_idx * 4;
    buf[i..i + 4].copy_from_slice(&word.to_le_bytes());
}

/// Read a little-endian FIFO word from a byte buffer.
#[inline]
pub fn get_word(buf: &[u8], word_idx: usize) -> u32 {
    let i = word_idx * 4;
    u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csd_v2_capacity() {
        // CSD of a 32 GB SDHC card: 400e00325b590000ed2b7f800a404000
        let bytes: [u8; 16] = [
            0x40, 0x0e, 0x00, 0x32, 0x5b, 0x59, 0x00, 0x00, 0xed, 0x2b, 0x7f, 0x80, 0x0a, 0x40,
            0x40, 0x00,
        ];
        let mut raw = [0u32; 4];
        for i in 0..4 {
            raw[3 - i] = u32::from_be_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let csd = Reg128 { raw };
        assert_eq!(csd.bits(127, 126), 1);
        assert_eq!(csd.bits(69, 48), 0xed2b);
        assert_eq!(sd_csd_blocks(&csd), Some((0xed2b + 1) * 1024));
    }

    #[test]
    fn sdhci_shift() {
        let r = Reg128::from_sdhci([0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0x00dd_eeff]);
        assert_eq!(r.raw[0], 0x2233_4400);
        assert_eq!(r.raw[1], 0x6677_8811);
        assert_eq!(r.raw[3], 0xddee_ff99);
    }
}
