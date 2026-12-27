//! Our SDP server: three records, the A2DP audio source, the AVRCP
//! target and the hands-free audio gateway.
//!
//! Peers (BlueZ in particular) look for it before they keep an AVDTP
//! session with us. Handles ServiceSearch, ServiceAttribute and
//! ServiceSearchAttribute, with continuation for small byte limits
//! (Core 5.3 Vol 3 Part B).

struct Record {
    handle: u32,
    /// UUIDs anywhere in the record (what a search pattern may name).
    uuids: &'static [u32],
    /// Attribute IDs and encoded values, in ascending ID order.
    attributes: fn() -> Vec<(u16, Vec<u8>)>,
}

const RECORDS: [Record; 3] = [
    Record { handle: 0x0001_0000, uuids: &[0x110a, 0x0100, 0x0019, 0x1002, 0x110d], attributes: a2dp_source },
    Record { handle: 0x0001_0001, uuids: &[0x110c, 0x0100, 0x0017, 0x1002, 0x110e], attributes: avrcp_target },
    Record { handle: 0x0001_0002, uuids: &[0x111f, 0x1203, 0x0100, 0x0003, 0x1002, 0x111e], attributes: hfp_gateway },
];

fn text(s: &[u8]) -> Vec<u8> {
    let mut elem = vec![0x25, s.len() as u8];
    elem.extend_from_slice(s);
    elem
}

fn handle_elem(handle: u32) -> Vec<u8> {
    [&[0x0a][..], &handle.to_be_bytes()].concat()
}

fn a2dp_source() -> Vec<(u16, Vec<u8>)> {
    vec![
        (0x0000, handle_elem(RECORDS[0].handle)),
        // Service class: Audio Source.
        (0x0001, vec![0x35, 0x03, 0x19, 0x11, 0x0a]),
        // L2CAP PSM 0x0019, AVDTP 1.3.
        (
            0x0004,
            vec![0x35, 0x10, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x00, 0x19, 0x35, 0x06, 0x19, 0x00, 0x19, 0x09, 0x01, 0x03],
        ),
        // Public browse group.
        (0x0005, vec![0x35, 0x03, 0x19, 0x10, 0x02]),
        // English, UTF-8, names at 0x0100.
        (0x0006, vec![0x35, 0x09, 0x09, 0x65, 0x6e, 0x09, 0x00, 0x6a, 0x09, 0x01, 0x00]),
        // Advanced Audio Distribution 1.3.
        (0x0009, vec![0x35, 0x08, 0x35, 0x06, 0x19, 0x11, 0x0d, 0x09, 0x01, 0x03]),
        (0x0100, text(b"Audio Source")),
        // Supported features: player.
        (0x0311, vec![0x09, 0x00, 0x01]),
    ]
}

fn hfp_gateway() -> Vec<(u16, Vec<u8>)> {
    vec![
        (0x0000, handle_elem(RECORDS[2].handle)),
        // Service classes: Handsfree Audio Gateway, Generic Audio.
        (0x0001, vec![0x35, 0x06, 0x19, 0x11, 0x1f, 0x19, 0x12, 0x03]),
        // L2CAP, RFCOMM on our server channel.
        (0x0004, vec![0x35, 0x0c, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x05, 0x19, 0x00, 0x03, 0x08, crate::hfp::AG_CHANNEL]),
        (0x0005, vec![0x35, 0x03, 0x19, 0x10, 0x02]),
        (0x0006, vec![0x35, 0x09, 0x09, 0x65, 0x6e, 0x09, 0x00, 0x6a, 0x09, 0x01, 0x00]),
        // Hands-Free 1.8.
        (0x0009, vec![0x35, 0x08, 0x35, 0x06, 0x19, 0x11, 0x1e, 0x09, 0x01, 0x08]),
        (0x0100, text(b"Hands-Free Audio Gateway")),
        // Network: no ability to reject calls.
        (0x0301, vec![0x08, 0x00]),
        // Supported features: none.
        (0x0311, vec![0x09, 0x00, 0x00]),
    ]
}

fn avrcp_target() -> Vec<(u16, Vec<u8>)> {
    vec![
        (0x0000, handle_elem(RECORDS[1].handle)),
        // Service class: A/V Remote Control Target.
        (0x0001, vec![0x35, 0x03, 0x19, 0x11, 0x0c]),
        // L2CAP PSM 0x0017, AVCTP 1.4.
        (
            0x0004,
            vec![0x35, 0x10, 0x35, 0x06, 0x19, 0x01, 0x00, 0x09, 0x00, 0x17, 0x35, 0x06, 0x19, 0x00, 0x17, 0x09, 0x01, 0x04],
        ),
        (0x0005, vec![0x35, 0x03, 0x19, 0x10, 0x02]),
        (0x0006, vec![0x35, 0x09, 0x09, 0x65, 0x6e, 0x09, 0x00, 0x6a, 0x09, 0x01, 0x00]),
        // A/V Remote Control 1.0: PASS THROUGH only.
        (0x0009, vec![0x35, 0x08, 0x35, 0x06, 0x19, 0x11, 0x0e, 0x09, 0x01, 0x00]),
        (0x0100, text(b"AVRCP Target")),
        // Supported features: category 1 (player).
        (0x0311, vec![0x09, 0x00, 0x01]),
    ]
}

fn be(b: &[u8]) -> u32 {
    b.iter().fold(0, |a, x| (a << 8) | u32::from(*x))
}

/// A sequence element at the start of `b`: its contents and total length.
fn seq(b: &[u8]) -> Option<(&[u8], usize)> {
    let (len, start) = match *b.first()? {
        0x35 => (usize::from(*b.get(1)?), 2),
        0x36 => (be(b.get(1..3)?) as usize, 3),
        0x37 => (be(b.get(1..5)?) as usize, 5),
        _ => return None,
    };
    Some((b.get(start..start + len)?, start + len))
}

fn seq_header(len: usize) -> Vec<u8> {
    if len < 256 {
        vec![0x35, len as u8]
    } else {
        let mut h = vec![0x36];
        h.extend_from_slice(&(len as u16).to_be_bytes());
        h
    }
}

/// A search pattern matches a record if it holds every UUID in it.
fn matches(record: &Record, pattern: &[u8]) -> Option<bool> {
    let mut rest = pattern;
    let mut all = true;
    let mut count = 0;
    while !rest.is_empty() {
        let (uuid, used) = match rest[0] {
            0x19 => (be(rest.get(1..3)?), 3),
            0x1a => (be(rest.get(1..5)?), 5),
            // 128-bit: only base-UUID forms can match.
            0x1c => {
                let u = rest.get(1..17)?;
                let base = [0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5f, 0x9b, 0x34, 0xfb];
                (if u[4..] == base { be(&u[..4]) } else { u32::MAX }, 17)
            }
            _ => return None,
        };
        all &= record.uuids.contains(&uuid);
        count += 1;
        rest = &rest[used..];
    }
    (count > 0).then_some(all)
}

/// The requested attributes as an attribute-list sequence.
fn attributes(record: &Record, ids: &[u8]) -> Option<Vec<u8>> {
    let mut wanted: Vec<(u16, u16)> = Vec::new();
    let mut rest = ids;
    while !rest.is_empty() {
        match rest[0] {
            0x09 => {
                let id = be(rest.get(1..3)?) as u16;
                wanted.push((id, id));
                rest = &rest[3..];
            }
            0x0a => {
                let r = be(rest.get(1..5)?);
                wanted.push(((r >> 16) as u16, r as u16));
                rest = &rest[5..];
            }
            _ => return None,
        }
    }
    let mut body = Vec::new();
    for (id, value) in (record.attributes)() {
        if wanted.iter().any(|&(lo, hi)| (lo..=hi).contains(&id)) {
            body.push(0x09);
            body.extend_from_slice(&id.to_be_bytes());
            body.extend_from_slice(&value);
        }
    }
    let mut list = seq_header(body.len());
    list.extend_from_slice(&body);
    Some(list)
}

fn error(tid: [u8; 2], code: u16) -> Vec<u8> {
    let mut r = vec![0x01, tid[0], tid[1], 0x00, 0x02];
    r.extend_from_slice(&code.to_be_bytes());
    r
}

/// Answers one SDP request PDU.
pub fn respond(req: &[u8]) -> Vec<u8> {
    let tid = [req.get(1).copied().unwrap_or(0), req.get(2).copied().unwrap_or(0)];
    respond_inner(req).unwrap_or_else(|| error(tid, 0x0003)) // invalid syntax
}

fn respond_inner(req: &[u8]) -> Option<Vec<u8>> {
    let (pdu, tid) = (*req.first()?, [*req.get(1)?, *req.get(2)?]);
    let params = req.get(5..)?;
    let mut rsp;
    match pdu {
        // ServiceSearch
        0x02 => {
            let (pattern, used) = seq(params)?;
            let max = be(params.get(used..used + 2)?);
            let mut handles = Vec::new();
            for r in &RECORDS {
                if matches(r, pattern)? && handles.len() < max as usize {
                    handles.push(r.handle);
                }
            }
            let n = handles.len() as u16;
            rsp = vec![0x03, tid[0], tid[1], 0, 0];
            rsp.extend_from_slice(&n.to_be_bytes());
            rsp.extend_from_slice(&n.to_be_bytes());
            for h in handles {
                rsp.extend_from_slice(&h.to_be_bytes());
            }
            rsp.push(0); // no continuation
        }
        // ServiceAttribute and ServiceSearchAttribute
        0x04 | 0x06 => {
            let (lists, rest) = if pdu == 0x04 {
                let handle = be(params.get(0..4)?);
                let Some(record) = RECORDS.iter().find(|r| r.handle == handle) else {
                    return Some(error(tid, 0x0002)); // invalid record handle
                };
                let max = be(params.get(4..6)?) as usize;
                let (ids, used) = seq(params.get(6..)?)?;
                (attributes(record, ids)?, (max, params.get(6 + used..)?))
            } else {
                let (pattern, used) = seq(params)?;
                let max = be(params.get(used..used + 2)?) as usize;
                let (ids, used2) = seq(params.get(used + 2..)?)?;
                let mut body = Vec::new();
                for r in &RECORDS {
                    if matches(r, pattern)? {
                        body.extend_from_slice(&attributes(r, ids)?);
                    }
                }
                let mut all = seq_header(body.len());
                all.extend_from_slice(&body);
                (all, (max, params.get(used + 2 + used2..)?))
            };
            let (max, cont) = rest;
            // Continuation state: our 2-byte offset into the full answer.
            let offset = match *cont.first()? {
                0 => 0,
                2 => be(cont.get(1..3)?) as usize,
                _ => return None,
            };
            let max = max.max(7);
            let part = lists.get(offset..)?;
            let take = part.len().min(max);
            rsp = vec![pdu + 1, tid[0], tid[1], 0, 0];
            rsp.extend_from_slice(&(take as u16).to_be_bytes());
            rsp.extend_from_slice(&part[..take]);
            if take < part.len() {
                rsp.push(2);
                rsp.extend_from_slice(&((offset + take) as u16).to_be_bytes());
            } else {
                rsp.push(0);
            }
        }
        _ => return Some(error(tid, 0x0003)),
    }
    let len = (rsp.len() - 5) as u16;
    rsp[3..5].copy_from_slice(&len.to_be_bytes());
    Some(rsp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_attribute_finds_source() {
        // UUID 0x110A, max 0xffff, all attributes, no continuation.
        let req = [0x06, 0, 1, 0, 0x0f, 0x35, 0x03, 0x19, 0x11, 0x0a, 0xff, 0xff, 0x35, 0x05, 0x0a, 0, 0, 0xff, 0xff, 0];
        let r = respond(&req);
        assert_eq!(r[0], 0x07);
        assert_eq!(*r.last().unwrap(), 0);
        let n = usize::from(u16::from_be_bytes([r[5], r[6]]));
        assert_eq!(r.len(), 5 + 2 + n + 1);
        // HID: an empty list.
        let req = [0x06, 0, 1, 0, 0x0f, 0x35, 0x03, 0x19, 0x11, 0x24, 0xff, 0xff, 0x35, 0x05, 0x0a, 0, 0, 0xff, 0xff, 0];
        assert_eq!(respond(&req)[5..], [0, 2, 0x35, 0, 0]);
    }

    #[test]
    fn avrcp_target_record() {
        // ServiceSearch for A/V Remote Control Target: the second record.
        let r = respond(&[0x02, 0, 2, 0, 0, 0x35, 0x03, 0x19, 0x11, 0x0c, 0x00, 0x05, 0]);
        assert_eq!(r[5..], [0, 1, 0, 1, 0, 1, 0, 1, 0]);
        // The browse group lists all three.
        let r = respond(&[0x02, 0, 2, 0, 0, 0x35, 0x03, 0x19, 0x10, 0x02, 0x00, 0x05, 0]);
        assert_eq!(r[5..9], [0, 3, 0, 3]);
        // Its profile descriptor by handle.
        let r = respond(&[0x04, 0, 3, 0, 0, 0, 1, 0, 1, 0xff, 0xff, 0x35, 0x03, 0x09, 0x00, 0x09, 0]);
        assert_eq!(r[7..r.len() - 1], [0x35, 13, 0x09, 0, 9, 0x35, 0x08, 0x35, 0x06, 0x19, 0x11, 0x0e, 0x09, 0x01, 0x00]);
    }

    #[test]
    fn hfp_gateway_record() {
        // ServiceSearchAttribute for the Handsfree AG class: its protocol list.
        let req = [0x06, 0, 4, 0, 0, 0x35, 0x03, 0x19, 0x11, 0x1f, 0xff, 0xff, 0x35, 0x03, 0x09, 0x00, 0x04, 0];
        let r = respond(&req);
        let body = &r[7..r.len() - 1];
        assert_eq!(body[..4], [0x35, 0x13, 0x35, 0x11]);
        assert_eq!(body[body.len() - 2..], [0x08, 3]);
    }

    #[test]
    fn continuation_reassembles() {
        let mut whole = Vec::new();
        let mut cont = vec![0u8];
        loop {
            let mut req = vec![0x06, 0, 1, 0, 0, 0x35, 0x03, 0x19, 0x10, 0x02, 0x00, 0x10, 0x35, 0x05, 0x0a, 0, 0, 0xff, 0xff];
            req.extend_from_slice(&cont);
            let r = respond(&req);
            let n = usize::from(u16::from_be_bytes([r[5], r[6]]));
            whole.extend_from_slice(&r[7..7 + n]);
            cont = r[7 + n..].to_vec();
            if cont == [0] {
                break;
            }
        }
        let full = respond(&[0x06, 0, 1, 0, 0, 0x35, 0x03, 0x19, 0x10, 0x02, 0xff, 0xff, 0x35, 0x05, 0x0a, 0, 0, 0xff, 0xff, 0]);
        assert_eq!(whole, full[7..full.len() - 1]);
    }

    #[test]
    fn service_search_and_attribute() {
        let r = respond(&[0x02, 0, 2, 0, 0, 0x35, 0x03, 0x19, 0x11, 0x0a, 0x00, 0x05, 0]);
        assert_eq!(r[5..], [0, 1, 0, 1, 0, 1, 0, 0, 0]);
        let r = respond(&[0x04, 0, 3, 0, 0, 0, 1, 0, 0, 0xff, 0xff, 0x35, 0x03, 0x09, 0x00, 0x01, 0]);
        assert_eq!(r[5..], [0, 10, 0x35, 8, 0x09, 0, 1, 0x35, 3, 0x19, 0x11, 0x0a, 0]);
    }
}
