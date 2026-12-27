//! CDC NCM (Network Control Model) framing: Ethernet frames travel in
//! transfer blocks (NTBs), several to a bulk transfer. Only the 16-bit
//! format (NTB16) is used; every NCM function supports it and it is the
//! format selected after reset.
//!
//! An NTB16 is a header (NTH16, "NCMH") pointing at a datagram pointer
//! table (NDP16, "NCM0"), which lists offset/length pairs ending in a zero
//! pair. NDPs may chain to further NDPs.
//!
//! Reference: USB CDC NCM 1.0, sections 3 and 6.2.1.

pub const SUBCLASS_NCM: u8 = 0x0d;
pub const GET_NTB_PARAMETERS: u8 = 0x80;

const NTH16_SIGNATURE: u32 = u32::from_le_bytes(*b"NCMH");
const NDP16_SIGNATURE: u32 = u32::from_le_bytes(*b"NCM0");
/// NDP16 that also carries CRCs: the datagrams are the same.
const NDP16_SIGNATURE_CRC: u32 = u32::from_le_bytes(*b"NCM1");
const NTH16_LEN: usize = 12;
/// Format bit for NTB16 in bmNtbFormatsSupported.
const FORMAT_NTB16: u16 = 1 << 0;

/// The function's transfer block limits (GetNtbParameters).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtbParams {
    pub in_max: usize,
    pub out_max: usize,
    /// Datagrams in an outgoing NTB start at `offset % divisor == remainder`.
    pub out_divisor: usize,
    pub out_remainder: usize,
    /// Alignment of the outgoing NDP.
    pub out_ndp_align: usize,
    /// Most datagrams in an outgoing NTB (0: no limit).
    pub out_max_datagrams: usize,
}

impl NtbParams {
    /// Parses the 28-byte NTB parameter structure.
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 28 {
            return None;
        }
        let u16_at = |i: usize| usize::from(u16::from_le_bytes([b[i], b[i + 1]]));
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        if u16_at(2) as u16 & FORMAT_NTB16 == 0 {
            return None;
        }
        let pow2 = |v: usize, default: usize| if v.is_power_of_two() { v } else { default };
        let out_divisor = pow2(u16_at(20), 4);
        let params = Self {
            in_max: u32_at(4),
            out_max: u32_at(16),
            out_divisor,
            out_remainder: u16_at(22) % out_divisor,
            out_ndp_align: pow2(u16_at(24), 4).max(4),
            out_max_datagrams: u16_at(26),
        };
        // An NTB must hold at least one full Ethernet frame.
        (params.in_max >= 1514 + 32 && params.out_max >= 1514 + 32).then_some(params)
    }
}

/// The datagrams of a received NTB16 as byte ranges of `ntb`. Malformed
/// blocks yield what could be parsed before the fault.
pub fn parse_ntb16(ntb: &[u8]) -> Vec<std::ops::Range<usize>> {
    let mut frames = Vec::new();
    let u16_at = |i: usize| -> Option<usize> {
        Some(usize::from(u16::from_le_bytes([*ntb.get(i)?, *ntb.get(i + 1)?])))
    };
    let u32_at = |i: usize| -> Option<u32> { Some(u32::from_le_bytes(ntb.get(i..i + 4)?.try_into().ok()?)) };
    if u32_at(0) != Some(NTH16_SIGNATURE) || u16_at(4) != Some(NTH16_LEN) {
        return frames;
    }
    let Some(block_len) = u16_at(8) else { return frames };
    // A block length of 0 means "up to the end of the transfer".
    let end = if block_len == 0 { ntb.len() } else { block_len.min(ntb.len()) };
    let mut ndp = u16_at(10).unwrap_or(0);
    // A chain that loops back would repeat datagrams.
    let mut seen = Vec::new();
    while ndp != 0 && !seen.contains(&ndp) {
        seen.push(ndp);
        let Some(sig) = u32_at(ndp) else { break };
        if sig != NDP16_SIGNATURE && sig != NDP16_SIGNATURE_CRC {
            break;
        }
        let Some(ndp_len) = u16_at(ndp + 4) else { break };
        if ndp_len < 16 || ndp + ndp_len > end {
            break;
        }
        let mut entry = ndp + 8;
        while entry + 4 <= ndp + ndp_len {
            let (Some(index), Some(len)) = (u16_at(entry), u16_at(entry + 2)) else { break };
            if index == 0 || len == 0 {
                break;
            }
            if index + len <= end && len >= 14 {
                frames.push(index..index + len);
            }
            entry += 4;
        }
        ndp = u16_at(ndp + 6).unwrap_or(0);
    }
    frames
}

fn align_to(offset: usize, divisor: usize, remainder: usize) -> usize {
    let base = offset - offset % divisor + remainder;
    if base >= offset { base } else { base + divisor }
}

/// How many of `frames` (taken in order) fit in one outgoing NTB.
pub fn ntb16_capacity(frames: &[&[u8]], p: &NtbParams) -> usize {
    let mut n = 0;
    while n < frames.len() {
        if p.out_max_datagrams != 0 && n + 1 > p.out_max_datagrams {
            break;
        }
        if layout(&frames[..=n], p).1 > p.out_max.min(0xffff) {
            break;
        }
        n += 1;
    }
    n
}

/// NDP offset, total length and datagram offsets for `frames`.
fn layout(frames: &[&[u8]], p: &NtbParams) -> (usize, usize, Vec<usize>) {
    let ndp = align_to(NTH16_LEN, p.out_ndp_align, 0);
    let ndp_len = 8 + 4 * (frames.len() + 1);
    let mut offset = ndp + ndp_len;
    let mut offsets = Vec::with_capacity(frames.len());
    for f in frames {
        offset = align_to(offset, p.out_divisor, p.out_remainder);
        offsets.push(offset);
        offset += f.len();
    }
    (ndp, offset, offsets)
}

/// Builds an NTB16 holding `frames` (check [`ntb16_capacity`] first).
/// `mps` is the bulk endpoint's packet size: a block that would end
/// exactly on a packet boundary gets a pad byte instead of a zero length
/// packet.
pub fn build_ntb16(seq: u16, frames: &[&[u8]], p: &NtbParams, mps: usize) -> Vec<u8> {
    let (ndp, mut total, offsets) = layout(frames, p);
    if mps > 0 && total % mps == 0 && total < p.out_max {
        total += 1;
    }
    let mut b = vec![0u8; total];
    b[0..4].copy_from_slice(&NTH16_SIGNATURE.to_le_bytes());
    b[4..6].copy_from_slice(&(NTH16_LEN as u16).to_le_bytes());
    b[6..8].copy_from_slice(&seq.to_le_bytes());
    b[8..10].copy_from_slice(&(total as u16).to_le_bytes());
    b[10..12].copy_from_slice(&(ndp as u16).to_le_bytes());
    b[ndp..ndp + 4].copy_from_slice(&NDP16_SIGNATURE.to_le_bytes());
    let ndp_len = 8 + 4 * (frames.len() + 1);
    b[ndp + 4..ndp + 6].copy_from_slice(&(ndp_len as u16).to_le_bytes());
    // wNextNdpIndex stays 0, as does the terminating entry.
    for (i, (f, &off)) in frames.iter().zip(&offsets).enumerate() {
        let e = ndp + 8 + 4 * i;
        b[e..e + 2].copy_from_slice(&(off as u16).to_le_bytes());
        b[e + 2..e + 4].copy_from_slice(&(f.len() as u16).to_le_bytes());
        b[off..off + f.len()].copy_from_slice(f);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> NtbParams {
        NtbParams {
            in_max: 16384,
            out_max: 16384,
            out_divisor: 4,
            out_remainder: 2,
            out_ndp_align: 4,
            out_max_datagrams: 0,
        }
    }

    #[test]
    fn parses_parameters() {
        // wLength 28, NTB16+32, in 16384, in div 4/rem 0/align 4, out 16384,
        // out div 4, rem 2, align 4, max 32 datagrams.
        let mut b = vec![28, 0, 3, 0];
        b.extend_from_slice(&16384u32.to_le_bytes());
        b.extend_from_slice(&[4, 0, 0, 0, 4, 0, 0, 0]);
        b.extend_from_slice(&16384u32.to_le_bytes());
        b.extend_from_slice(&[4, 0, 2, 0, 4, 0, 32, 0]);
        let p = NtbParams::parse(&b).unwrap();
        assert_eq!(p, NtbParams { out_max_datagrams: 32, ..params() });
    }

    #[test]
    fn round_trip() {
        let a: Vec<u8> = (0..60).collect();
        let b: Vec<u8> = (0..1514).map(|i| i as u8 ^ 0x5a).collect();
        let c = vec![7u8; 61];
        let frames = [&a[..], &b[..], &c[..]];
        let p = params();
        assert_eq!(ntb16_capacity(&frames, &p), 3);
        let ntb = build_ntb16(9, &frames, &p, 1024);
        assert_eq!(&ntb[0..4], b"NCMH");
        assert_eq!(u16::from_le_bytes([ntb[8], ntb[9]]) as usize, ntb.len());
        let got = parse_ntb16(&ntb);
        assert_eq!(got.len(), 3);
        for (r, f) in got.iter().zip(frames) {
            assert_eq!(r.start % 4, 2, "payload alignment");
            assert_eq!(&ntb[r.clone()], f);
        }
    }

    #[test]
    fn capacity_limits() {
        let big = vec![0u8; 1514];
        let frames: Vec<&[u8]> = (0..20).map(|_| &big[..]).collect();
        let p = params();
        // 16384 bytes hold ten full frames with headers and padding.
        assert_eq!(ntb16_capacity(&frames, &p), 10);
        let p = NtbParams { out_max_datagrams: 4, ..p };
        assert_eq!(ntb16_capacity(&frames, &p), 4);
    }

    #[test]
    fn pads_packet_boundary() {
        // NTH 12 + NDP 16 = 28, payload at 30 (rem 2): a 482-byte frame ends at 512.
        let f = vec![1u8; 482];
        let ntb = build_ntb16(0, &[&f], &params(), 512);
        assert_eq!(ntb.len(), 513);
        assert_eq!(parse_ntb16(&ntb), vec![30..512]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_ntb16(&[0u8; 64]).is_empty());
        // Datagram pointing past the block, and an NDP that chains to itself.
        let f = vec![1u8; 100];
        let mut ntb = build_ntb16(0, &[&f], &params(), 0);
        ntb[12 + 8 + 2] = 0xff;
        assert!(parse_ntb16(&ntb).is_empty());
        let mut ntb = build_ntb16(0, &[&f], &params(), 0);
        ntb[12 + 6] = 12;
        assert_eq!(parse_ntb16(&ntb).len(), 1);
    }
}
