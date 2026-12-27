//! A DNS client for one question: the query (RFC 1035) over UDP, again
//! over TCP when the answer is truncated, and the records of the answer
//! section.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

pub const TYPE_A: u16 = 1;
pub const TYPE_NS: u16 = 2;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_SOA: u16 = 6;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_MX: u16 = 15;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
pub const TYPE_ANY: u16 = 255;
const TYPE_HINFO: u16 = 13;
const TYPE_CAA: u16 = 257;

const TYPES: &[(&str, u16)] = &[
    ("A", TYPE_A),
    ("NS", TYPE_NS),
    ("CNAME", TYPE_CNAME),
    ("SOA", TYPE_SOA),
    ("PTR", TYPE_PTR),
    ("HINFO", 13),
    ("MX", TYPE_MX),
    ("TXT", TYPE_TXT),
    ("AAAA", TYPE_AAAA),
    ("SRV", TYPE_SRV),
    ("NAPTR", 35),
    ("DS", 43),
    ("SSHFP", 44),
    ("RRSIG", 46),
    ("DNSKEY", 48),
    ("TLSA", 52),
    ("SVCB", 64),
    ("HTTPS", 65),
    ("CAA", 257),
    ("ANY", TYPE_ANY),
];

/// A type's code from its name ("MX", "mx") or "TYPE15".
pub fn type_code(name: &str) -> Option<u16> {
    let upper = name.to_ascii_uppercase();
    TYPES
        .iter()
        .find(|(n, _)| *n == upper)
        .map(|(_, code)| *code)
        .or_else(|| upper.strip_prefix("TYPE")?.parse().ok())
}

pub fn type_name(code: u16) -> String {
    TYPES
        .iter()
        .find(|(_, c)| *c == code)
        .map_or_else(|| format!("TYPE{code}"), |(n, _)| n.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rcode {
    NoError,
    Other(u8),
}

impl Rcode {
    pub fn code(self) -> u8 {
        match self {
            Rcode::NoError => 0,
            Rcode::Other(code) => code,
        }
    }

    pub fn name(self) -> String {
        match self.code() {
            0 => "NOERROR".into(),
            1 => "FORMERR".into(),
            2 => "SERVFAIL".into(),
            3 => "NXDOMAIN".into(),
            4 => "NOTIMP".into(),
            5 => "REFUSED".into(),
            code => format!("RCODE{code}"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum RecordData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(String),
    Ns(String),
    Ptr(String),
    Mx(u16, String),
    Txt(Vec<Vec<u8>>),
    /// Primary server, mailbox, serial, refresh, retry, expire, minimum.
    Soa(String, String, u32, u32, u32, u32, u32),
    /// Priority, weight, port, target.
    Srv(u16, u16, u16, String),
    /// CPU and OS (RFC 8482 answers ANY with one).
    Hinfo(Vec<Vec<u8>>),
    /// Flags, tag, value.
    Caa(u8, String, Vec<u8>),
    Other(Vec<u8>),
}

/// Names end with "." in record data, as in zone files.
impl fmt::Display for RecordData {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            RecordData::A(ip) => write!(f, "{ip}"),
            RecordData::Aaaa(ip) => write!(f, "{ip}"),
            RecordData::Cname(n) | RecordData::Ns(n) | RecordData::Ptr(n) => write!(f, "{n}."),
            RecordData::Mx(pref, host) => write!(f, "{pref} {host}."),
            RecordData::Txt(strings) => write!(f, "{}", quote_txt(strings)),
            RecordData::Soa(mname, rname, serial, refresh, retry, expire, minimum) => write!(
                f,
                "{mname}. {rname}. {serial} {refresh} {retry} {expire} {minimum}"
            ),
            RecordData::Srv(prio, weight, port, target) => {
                write!(f, "{prio} {weight} {port} {target}.")
            }
            RecordData::Hinfo(strings) => write!(f, "{}", quote_txt(strings)),
            RecordData::Caa(flags, tag, value) => {
                write!(
                    f,
                    "{flags} {tag} {}",
                    quote_txt(std::slice::from_ref(value))
                )
            }
            RecordData::Other(data) => {
                // RFC 3597's form for unknown types.
                write!(f, "\\# {}", data.len())?;
                if !data.is_empty() {
                    write!(f, " ")?;
                    for byte in data {
                        write!(f, "{byte:02X}")?;
                    }
                }
                Ok(())
            }
        }
    }
}

/// TXT strings in double quotes, with `"` and `\` escaped and other
/// unprintable bytes as \DDD.
pub fn quote_txt(strings: &[Vec<u8>]) -> String {
    let mut out = Vec::new();
    for s in strings {
        let mut q = String::from("\"");
        for &b in s {
            match b {
                b'"' | b'\\' => {
                    q.push('\\');
                    q.push(b as char);
                }
                0x20..=0x7e => q.push(b as char),
                _ => q += &format!("\\{b:03}"),
            }
        }
        q.push('"');
        out.push(q);
    }
    out.join(" ")
}

#[derive(Debug)]
pub struct Record {
    /// The owner name, without the final ".".
    pub name: String,
    pub rtype: u16,
    pub ttl: u32,
    pub data: RecordData,
}

impl Record {
    /// The record as a zone file line (host -a).
    pub fn zone_line(&self) -> String {
        format!(
            "{}.\t\t{}\tIN\t{}\t{}",
            self.name,
            self.ttl,
            type_name(self.rtype),
            self.data
        )
    }
}

#[derive(Debug)]
pub struct Response {
    pub rcode: Rcode,
    pub authoritative: bool,
    pub truncated: bool,
    pub answers: Vec<Record>,
}

fn random_id() -> u16 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::process::id() as u64);
    hasher.finish() as u16
}

/// The query message for `name`'s records of type `qtype`, recursion
/// desired.
pub fn encode_query(id: u16, name: &str, qtype: u16) -> io::Result<Vec<u8>> {
    let mut msg = Vec::with_capacity(32 + name.len());
    msg.extend_from_slice(&id.to_be_bytes());
    msg.extend_from_slice(&[0x01, 0x00]); // RD
    msg.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // one question
    let name = name.trim_end_matches('.');
    if !name.is_empty() {
        for label in name.split('.') {
            if label.is_empty() || label.len() > 63 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("'{name}' is not a valid name"),
                ));
            }
            msg.push(label.len() as u8);
            msg.extend_from_slice(label.as_bytes());
        }
    }
    msg.push(0);
    if msg.len() > 12 + 255 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "name too long"));
    }
    msg.extend_from_slice(&qtype.to_be_bytes());
    msg.extend_from_slice(&[0, 1]); // IN
    Ok(msg)
}

fn bad(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("malformed reply: {what}"),
    )
}

struct Reader<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn bytes(&mut self, n: usize) -> io::Result<&[u8]> {
        let slice = self
            .msg
            .get(self.pos..self.pos + n)
            .ok_or_else(|| bad("short message"))?;
        self.pos += n;
        Ok(slice)
    }

    fn u16(&mut self) -> io::Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> io::Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A name, following compression pointers.
    fn name(&mut self) -> io::Result<String> {
        let mut labels: Vec<String> = Vec::new();
        let mut pos = self.pos;
        let mut jumped = false;
        let mut jumps = 0;
        loop {
            let len = *self.msg.get(pos).ok_or_else(|| bad("name"))? as usize;
            match len {
                0 => {
                    pos += 1;
                    break;
                }
                0xc0..=0xff => {
                    let low = *self.msg.get(pos + 1).ok_or_else(|| bad("name"))? as usize;
                    if !jumped {
                        self.pos = pos + 2;
                    }
                    jumped = true;
                    jumps += 1;
                    if jumps > 64 {
                        return Err(bad("compression loop"));
                    }
                    pos = ((len & 0x3f) << 8) | low;
                }
                1..=63 => {
                    let label = self
                        .msg
                        .get(pos + 1..pos + 1 + len)
                        .ok_or_else(|| bad("name"))?;
                    labels.push(escape_label(label));
                    pos += 1 + len;
                }
                _ => return Err(bad("label type")),
            }
        }
        if !jumped {
            self.pos = pos;
        }
        Ok(labels.join("."))
    }
}

/// A label as text: "." and "\" escaped, unprintable bytes as \DDD.
fn escape_label(label: &[u8]) -> String {
    let mut s = String::new();
    for &b in label {
        match b {
            b'.' | b'\\' => {
                s.push('\\');
                s.push(b as char);
            }
            0x21..=0x7e => s.push(b as char),
            _ => s += &format!("\\{b:03}"),
        }
    }
    s
}

pub fn decode_response(msg: &[u8], id: u16) -> io::Result<Response> {
    let mut r = Reader { msg, pos: 0 };
    if r.u16()? != id {
        return Err(bad("wrong id"));
    }
    let flags = r.u16()?;
    if flags & 0x8000 == 0 {
        return Err(bad("not a response"));
    }
    let qdcount = r.u16()?;
    let ancount = r.u16()?;
    r.u16()?; // authority
    r.u16()?; // additional
    let rcode = match (flags & 0xf) as u8 {
        0 => Rcode::NoError,
        code => Rcode::Other(code),
    };
    let truncated = flags & 0x0200 != 0;
    let mut response = Response {
        rcode,
        authoritative: flags & 0x0400 != 0,
        truncated,
        answers: Vec::new(),
    };
    if truncated {
        return Ok(response);
    }
    for _ in 0..qdcount {
        r.name()?;
        r.bytes(4)?;
    }
    for _ in 0..ancount {
        let name = r.name()?;
        let rtype = r.u16()?;
        let _class = r.u16()?;
        let ttl = r.u32()?;
        let len = r.u16()? as usize;
        let start = r.pos;
        let end = start + len;
        if end > msg.len() {
            return Err(bad("record length"));
        }
        let data = match rtype {
            TYPE_A if len == 4 => {
                let b = r.bytes(4)?;
                RecordData::A(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
            }
            TYPE_AAAA if len == 16 => {
                let mut b = [0u8; 16];
                b.copy_from_slice(r.bytes(16)?);
                RecordData::Aaaa(Ipv6Addr::from(b))
            }
            TYPE_CNAME => RecordData::Cname(r.name()?),
            TYPE_NS => RecordData::Ns(r.name()?),
            TYPE_PTR => RecordData::Ptr(r.name()?),
            TYPE_MX => {
                let pref = r.u16()?;
                RecordData::Mx(pref, r.name()?)
            }
            TYPE_TXT => {
                let mut strings = Vec::new();
                while r.pos < end {
                    let n = r.bytes(1)?[0] as usize;
                    strings.push(r.bytes(n)?.to_vec());
                }
                RecordData::Txt(strings)
            }
            TYPE_SOA => {
                let mname = r.name()?;
                let rname = r.name()?;
                RecordData::Soa(
                    mname,
                    rname,
                    r.u32()?,
                    r.u32()?,
                    r.u32()?,
                    r.u32()?,
                    r.u32()?,
                )
            }
            TYPE_HINFO => {
                let mut strings = Vec::new();
                while r.pos < end {
                    let n = r.bytes(1)?[0] as usize;
                    strings.push(r.bytes(n)?.to_vec());
                }
                RecordData::Hinfo(strings)
            }
            TYPE_CAA if len >= 2 => {
                let flags = r.bytes(1)?[0];
                let n = r.bytes(1)?[0] as usize;
                let tag = String::from_utf8_lossy(r.bytes(n)?).into_owned();
                let value = r
                    .bytes(end.checked_sub(r.pos).ok_or_else(|| bad("CAA"))?)?
                    .to_vec();
                RecordData::Caa(flags, tag, value)
            }
            TYPE_SRV => {
                let (prio, weight, port) = (r.u16()?, r.u16()?, r.u16()?);
                RecordData::Srv(prio, weight, port, r.name()?)
            }
            _ => {
                r.pos = end;
                RecordData::Other(msg[start..end].to_vec())
            }
        };
        if r.pos != end {
            return Err(bad("record data"));
        }
        response.answers.push(Record {
            name,
            rtype,
            ttl,
            data,
        });
    }
    Ok(response)
}

fn query_udp(
    server: SocketAddr,
    msg: &[u8],
    id: u16,
    timeout: Duration,
    tries: u32,
) -> io::Result<Response> {
    let bind: SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let socket = UdpSocket::bind(bind)?;
    socket.connect(server)?;
    socket.set_read_timeout(Some(timeout))?;
    let mut buf = [0u8; 4096];
    let mut last = io::Error::new(io::ErrorKind::TimedOut, "timed out");
    for _ in 0..tries {
        socket.send(msg)?;
        // Skip stray replies (other ids) until the timeout.
        loop {
            match socket.recv(&mut buf) {
                Ok(n) => match decode_response(&buf[..n], id) {
                    Ok(response) => return Ok(response),
                    Err(e) => last = e,
                },
                // A malformed reply, if one came, says more than the timeout.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break
                }
                Err(e) => return Err(e),
            }
        }
    }
    Err(last)
}

fn query_tcp(server: SocketAddr, msg: &[u8], id: u16, timeout: Duration) -> io::Result<Response> {
    let mut stream = TcpStream::connect_timeout(&server, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    let mut framed = (msg.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(msg);
    stream.write_all(&framed)?;
    let mut len = [0u8; 2];
    stream.read_exact(&mut len)?;
    let mut reply = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut reply)?;
    decode_response(&reply, id)
}

/// Asks `server` for `name`'s records of type `qtype`.
pub fn query(
    server: SocketAddr,
    name: &str,
    qtype: u16,
    timeout: Duration,
    tries: u32,
) -> io::Result<Response> {
    let id = random_id();
    let msg = encode_query(id, name, qtype)?;
    let response = query_udp(server, &msg, id, timeout, tries)?;
    if response.truncated {
        return query_tcp(server, &msg, id, timeout);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding() {
        let msg = encode_query(0x1234, "example.com.", TYPE_MX).unwrap();
        assert_eq!(
            msg,
            b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x0f\x00\x01"
        );
        assert!(encode_query(1, "a..b", TYPE_A).is_err());
    }

    #[test]
    fn response_decoding() {
        let mut msg = encode_query(7, "www.example.com", TYPE_A).unwrap();
        msg[2] = 0x81;
        msg[3] = 0x80;
        msg[7] = 2; // two answers
                    // www.example.com CNAME example.com (pointer into the question)
        msg.extend_from_slice(b"\xc0\x0c\x00\x05\x00\x01\x00\x00\x0e\x10\x00\x02\xc0\x10");
        // example.com A 192.0.2.1
        msg.extend_from_slice(b"\xc0\x10\x00\x01\x00\x01\x00\x00\x0e\x10\x00\x04\xc0\x00\x02\x01");
        let r = decode_response(&msg, 7).unwrap();
        assert_eq!(r.rcode, Rcode::NoError);
        assert!(!r.authoritative);
        assert_eq!(r.answers.len(), 2);
        assert_eq!(r.answers[0].name, "www.example.com");
        assert_eq!(r.answers[0].data, RecordData::Cname("example.com".into()));
        assert_eq!(
            r.answers[1].data,
            RecordData::A(Ipv4Addr::new(192, 0, 2, 1))
        );
        assert_eq!(r.answers[1].ttl, 3600);
        assert!(decode_response(&msg, 8).is_err());
        // A pointer loop is refused.
        let mut looped = msg.clone();
        looped[msg.len() - 16] = 0xc0;
        looped[msg.len() - 15] = (msg.len() - 16) as u8;
        assert!(decode_response(&looped, 7).is_err());
    }

    #[test]
    fn names_and_text() {
        assert_eq!(type_code("mx"), Some(TYPE_MX));
        assert_eq!(type_code("TYPE99"), Some(99));
        assert_eq!(type_code("bogus"), None);
        assert_eq!(type_name(257), "CAA");
        assert_eq!(type_name(999), "TYPE999");
        assert_eq!(
            quote_txt(&[b"v=spf1 \"x\"".to_vec(), vec![7]]),
            "\"v=spf1 \\\"x\\\"\" \"\\007\""
        );
        assert_eq!(RecordData::Other(vec![1, 0xab]).to_string(), "\\# 2 01AB");
        assert_eq!(Rcode::Other(3).name(), "NXDOMAIN");
    }
}
