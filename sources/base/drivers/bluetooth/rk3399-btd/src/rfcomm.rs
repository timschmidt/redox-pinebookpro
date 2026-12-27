//! RFCOMM (TS 07.10 multiplexer over L2CAP PSM 3), responder side, with
//! credit-based flow control: enough for the hands-free profile, whose
//! headset opens the session and one data channel to our server channel.
//!
//! References: Bluetooth RFCOMM 1.2, ETSI TS 07.10 (frames, FCS, the
//! multiplexer control commands PN, MSC, RPN, RLS, Test, NSC).

pub const PSM_RFCOMM: u16 = 0x0003;

pub const SABM: u8 = 0x2f;
pub const UA: u8 = 0x63;
pub const DM: u8 = 0x0f;
pub const DISC: u8 = 0x43;
pub const UIH: u8 = 0xef;
const PF: u8 = 0x10;

/// Multiplexer control types as they sit in the type octet (shifted past
/// the EA and C/R bits).
pub const MCC_PN: u8 = 0x20 << 2;
pub const MCC_MSC: u8 = 0x38 << 2;
pub const MCC_RPN: u8 = 0x24 << 2;
pub const MCC_RLS: u8 = 0x14 << 2;
pub const MCC_TEST: u8 = 0x08 << 2;
pub const MCC_FCON: u8 = 0x28 << 2;
pub const MCC_FCOFF: u8 = 0x18 << 2;
pub const MCC_NSC: u8 = 0x04 << 2;

/// Credits we hand the peer at a time.
pub const RX_CREDITS: u8 = 7;
/// Largest information field we accept.
pub const MAX_FRAME: u16 = 127;

const fn crc_table() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u8;
        let mut b = 0;
        while b < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xe0 } else { c >> 1 };
            b += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
const CRC: [u8; 256] = crc_table();

/// The frame check sequence over `data`.
pub fn fcs(data: &[u8]) -> u8 {
    0xff - data.iter().fold(0xffu8, |f, &b| CRC[usize::from(f ^ b)])
}

/// One received frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub dlci: u8,
    pub cr: bool,
    /// Frame type without the P/F bit.
    pub kind: u8,
    pub pf: bool,
    /// The information field (for UIH with P/F on a data channel, the
    /// credit byte comes first).
    pub info: &'a [u8],
}

pub fn parse(p: &[u8]) -> Option<Frame<'_>> {
    let (addr, ctrl) = (*p.first()?, *p.get(1)?);
    let l0 = *p.get(2)?;
    let (len, hdr) = if l0 & 1 != 0 {
        (usize::from(l0 >> 1), 3)
    } else {
        (usize::from(l0 >> 1) | (usize::from(*p.get(3)?) << 7), 4)
    };
    let kind = ctrl & !PF;
    let pf = ctrl & PF != 0;
    // For UIH with P/F on a data channel a credit byte precedes the data,
    // not counted in the length.
    let extra = usize::from(kind == UIH && pf && addr >> 2 != 0);
    let info = p.get(hdr..hdr + extra + len)?;
    let fcs_byte = *p.get(hdr + extra + len)?;
    // UIH: the FCS covers address and control only; others the length too.
    let covered = if kind == UIH { &p[..2] } else { &p[..hdr] };
    if fcs(covered) != fcs_byte {
        return None;
    }
    Some(Frame { dlci: addr >> 2, cr: addr & 2 != 0, kind, pf, info })
}

/// Encodes a frame. `credits`, if given, makes it a UIH with P/F carrying
/// that credit byte.
pub fn build(dlci: u8, cr: bool, kind: u8, pf: bool, credits: Option<u8>, info: &[u8]) -> Vec<u8> {
    let addr = 1 | (u8::from(cr) << 1) | (dlci << 2);
    let ctrl = kind | if pf || credits.is_some() { PF } else { 0 };
    let mut f = vec![addr, ctrl];
    if info.len() < 128 {
        f.push(((info.len() as u8) << 1) | 1);
    } else {
        f.extend_from_slice(&((info.len() as u16) << 1).to_le_bytes());
    }
    let covered = if kind == UIH { 2 } else { f.len() };
    let check = fcs(&f[..covered]);
    if let Some(c) = credits {
        f.push(c);
    }
    f.extend_from_slice(info);
    f.push(check);
    f
}

/// A multiplexer control message: type (without EA and C/R), command or
/// response, values.
pub fn parse_mcc(info: &[u8]) -> Option<(u8, bool, &[u8])> {
    let t = *info.first()?;
    let l = *info.get(1)?;
    if l & 1 == 0 {
        return None; // multi-byte lengths: never this long here
    }
    let len = usize::from(l >> 1);
    Some((t & 0xfc, t & 2 != 0, info.get(2..2 + len)?))
}

pub fn build_mcc(kind: u8, command: bool, values: &[u8]) -> Vec<u8> {
    let mut m = vec![kind | (u8::from(command) << 1) | 1, ((values.len() as u8) << 1) | 1];
    m.extend_from_slice(values);
    m
}

/// Our answer to a PN (parameter negotiation) command: credit-based flow
/// control if asked for, the smaller frame size, `RX_CREDITS` initial
/// credits. Also returns the peer's frame size and initial credits.
pub fn pn_response(v: &[u8]) -> Option<(Vec<u8>, u16, u8, bool)> {
    if v.len() < 8 {
        return None;
    }
    let cfc = v[1] >> 4 == 0xf;
    let n1 = u16::from_le_bytes([v[4], v[5]]).clamp(23, MAX_FRAME);
    let mut r = v[..8].to_vec();
    r[1] = if cfc { 0xe0 } else { 0x00 };
    r[3] = 0;
    r[4..6].copy_from_slice(&n1.to_le_bytes());
    r[6] = 0;
    r[7] = if cfc { RX_CREDITS } else { 0 };
    Some((r, n1, v[7] & 7, cfc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcs_of_sabm_on_dlci_0() {
        // The initiator's SABM on the control channel: 03 3f 01 1c.
        assert_eq!(fcs(&[0x03, 0x3f, 0x01]), 0x1c);
        assert_eq!(build(0, true, SABM, true, None, &[]), [0x03, 0x3f, 0x01, 0x1c]);
        // Our UA (responder, response: C/R set): 03 73 01 d7.
        assert_eq!(build(0, true, UA, true, None, &[]), [0x03, 0x73, 0x01, 0xd7]);
    }

    #[test]
    fn uih_round_trip_with_credits() {
        let f = build(6, false, UIH, false, Some(5), b"OK");
        let p = parse(&f).unwrap();
        assert_eq!((p.dlci, p.cr, p.kind, p.pf), (6, false, UIH, true));
        assert_eq!(p.info, [5, b'O', b'K']);
        let f = build(6, false, UIH, false, None, b"AT+BRSF=0\r");
        assert_eq!(parse(&f).unwrap().info, b"AT+BRSF=0\r");
        let long = vec![b'x'; 200];
        let f = build(6, false, UIH, false, None, &long);
        assert_eq!(parse(&f).unwrap().info, &long[..]);
    }

    #[test]
    fn bad_fcs_is_rejected() {
        let mut f = build(0, true, SABM, true, None, &[]);
        f[3] ^= 1;
        assert!(parse(&f).is_none());
    }

    #[test]
    fn linux_pn_command() {
        // Captured from the Linux kernel's RFCOMM: PN for DLCI 6, CFC, N1 1016, k 7.
        let f = parse(&[0x03, 0xef, 0x15, 0x83, 0x11, 0x06, 0xf0, 0x07, 0x00, 0xf8, 0x03, 0x00, 0x07, 0x70]).unwrap();
        let (kind, command, values) = parse_mcc(f.info).unwrap();
        assert_eq!((kind, command), (MCC_PN, true));
        assert_eq!(values, [0x06, 0xf0, 0x07, 0x00, 0xf8, 0x03, 0x00, 0x07]);
        // Its MSC command.
        let f = parse(&[0x03, 0xef, 0x09, 0xe3, 0x05, 0x1b, 0x8d, 0x70]).unwrap();
        assert_eq!(parse_mcc(f.info).unwrap(), (MCC_MSC, true, &[0x1b, 0x8d][..]));
    }

    #[test]
    fn pn_negotiation() {
        // DLCI 6, CFC request, priority 7, N1 = 1013, k = 7.
        let cmd = [0x06, 0xf0, 0x07, 0x00, 0xf5, 0x03, 0x00, 0x07];
        let (r, n1, k, cfc) = pn_response(&cmd).unwrap();
        assert_eq!(r, [0x06, 0xe0, 0x07, 0x00, 127, 0x00, 0x00, RX_CREDITS]);
        assert_eq!((n1, k, cfc), (127, 7, true));
        let m = build_mcc(MCC_PN, false, &r);
        assert_eq!(parse_mcc(&m).unwrap(), (MCC_PN, false, &r[..]));
    }
}
