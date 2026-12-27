//! dig: query a DNS server and print the answer, as ISC dig does.
//!
//!     dig [@SERVER] [-p PORT] [-t TYPE] [-x ADDR] [NAME] [TYPE] [+short]
//!         [+tcp] [+norecurse] [+time=N] [+tries=N]
//!
//! The server is SERVER, else the one netstack uses now
//! (/scheme/netcfg/resolv/nameserver), else /etc/net/dns or
//! /etc/resolv.conf. Exit status as dig's: 0 for any answer (NXDOMAIN
//! too), 1 for a usage error, 9 when no server answered.

use std::convert::TryFrom;
use std::env;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::exit;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TYPES: &[(&str, u16)] = &[
    ("A", 1),
    ("NS", 2),
    ("CNAME", 5),
    ("SOA", 6),
    ("PTR", 12),
    ("HINFO", 13),
    ("MX", 15),
    ("TXT", 16),
    ("AAAA", 28),
    ("SRV", 33),
    ("NAPTR", 35),
    ("DS", 43),
    ("RRSIG", 46),
    ("DNSKEY", 48),
    ("HTTPS", 65),
    ("ANY", 255),
    ("CAA", 257),
];

const RCODES: &[&str] = &[
    "NOERROR", "FORMERR", "SERVFAIL", "NXDOMAIN", "NOTIMP", "REFUSED", "YXDOMAIN", "YXRRSET",
    "NXRRSET", "NOTAUTH", "NOTZONE",
];

fn type_code(name: &str) -> Option<u16> {
    let upper = name.to_ascii_uppercase();
    if let Some(&(_, code)) = TYPES.iter().find(|(n, _)| *n == upper) {
        return Some(code);
    }
    upper.strip_prefix("TYPE").and_then(|n| n.parse().ok())
}

fn type_name(code: u16) -> String {
    match TYPES.iter().find(|(_, c)| *c == code) {
        Some((n, _)) => n.to_string(),
        None => format!("TYPE{code}"),
    }
}

fn class_name(code: u16) -> String {
    match code {
        1 => "IN".into(),
        3 => "CH".into(),
        4 => "HS".into(),
        255 => "ANY".into(),
        _ => format!("CLASS{code}"),
    }
}

struct Options {
    server: Option<String>,
    port: u16,
    name: Option<String>,
    qtype: Option<u16>,
    qclass: u16,
    short: bool,
    tcp: bool,
    recurse: bool,
    timeout: u64,
    tries: u32,
}

fn usage_error(msg: &str) -> ! {
    eprintln!("dig: {msg}");
    eprintln!("Usage: dig [@server] [-p port] [-t type] [-x addr] [name] [type] [+short] [+tcp]");
    exit(1);
}

/// The reverse lookup name of an address (in-addr.arpa or ip6.arpa).
fn reverse_name(addr: &str) -> String {
    match addr.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let o = v4.octets();
            format!("{}.{}.{}.{}.in-addr.arpa.", o[3], o[2], o[1], o[0])
        }
        Ok(IpAddr::V6(v6)) => {
            let mut s = String::new();
            for byte in v6.octets().iter().rev() {
                let _ = write!(s, "{:x}.{:x}.", byte & 0xf, byte >> 4);
            }
            s + "ip6.arpa."
        }
        Err(_) => usage_error(&format!("'{addr}' is not a valid IP address")),
    }
}

fn parse_args() -> Options {
    let mut o = Options {
        server: None,
        port: 53,
        name: None,
        qtype: None,
        qclass: 1,
        short: false,
        tcp: false,
        recurse: true,
        timeout: 5,
        tries: 3,
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if let Some(server) = arg.strip_prefix('@') {
            o.server = Some(server.to_string());
        } else if let Some(opt) = arg.strip_prefix('+') {
            let (key, value) = match opt.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (opt, None),
            };
            let num = |v: Option<&str>| -> u64 {
                v.and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage_error(&format!("invalid option '+{opt}'")))
            };
            match key {
                "short" => o.short = true,
                "noshort" => o.short = false,
                "tcp" | "vc" => o.tcp = true,
                "notcp" | "novc" => o.tcp = false,
                "recurse" => o.recurse = true,
                "norecurse" => o.recurse = false,
                "time" => o.timeout = num(value).max(1),
                "tries" => o.tries = num(value).max(1) as u32,
                "retry" => o.tries = num(value) as u32 + 1,
                // Accepted and ignored, as output details.
                "nocmd" | "cmd" | "nostats" | "stats" | "noall" | "all" | "answer"
                | "noanswer" | "noquestion" | "question" | "nocomments" | "comments"
                | "search" | "nosearch" | "edns" | "noedns" | "nocookie" | "cookie" => {}
                _ => usage_error(&format!("invalid option '+{opt}'")),
            }
        } else if arg == "-x" {
            let addr = args.next().unwrap_or_else(|| usage_error("-x needs an address"));
            o.name = Some(reverse_name(&addr));
            o.qtype.get_or_insert(12);
        } else if arg == "-t" {
            let t = args.next().unwrap_or_else(|| usage_error("-t needs a type"));
            o.qtype = Some(type_code(&t).unwrap_or_else(|| usage_error(&format!("invalid type '{t}'"))));
        } else if arg == "-p" {
            let p = args.next().unwrap_or_else(|| usage_error("-p needs a port"));
            o.port = p.parse().unwrap_or_else(|_| usage_error(&format!("invalid port '{p}'")));
        } else if arg == "-c" {
            let c = args.next().unwrap_or_else(|| usage_error("-c needs a class"));
            o.qclass = match c.to_ascii_uppercase().as_str() {
                "IN" => 1,
                "CH" => 3,
                "HS" => 4,
                _ => usage_error(&format!("invalid class '{c}'")),
            };
        } else if arg == "-h" || arg == "--help" {
            println!(
                "Usage: dig [@server] [-p port] [-t type] [-c class] [-x addr] [name] [type]\n\
                 \x20          [+short] [+tcp] [+norecurse] [+time=N] [+tries=N]"
            );
            exit(0);
        } else if arg.starts_with('-') && arg.len() > 1 {
            usage_error(&format!("invalid option '{arg}'"));
        } else if o.name.is_some() && o.qtype.is_none() && type_code(&arg).is_some() {
            o.qtype = type_code(&arg);
        } else if o.name.is_none() {
            o.name = Some(arg);
        } else if let Some(t) = type_code(&arg) {
            o.qtype = Some(t);
        } else if ["IN", "CH", "HS"].contains(&arg.to_ascii_uppercase().as_str()) {
            o.qclass = match arg.to_ascii_uppercase().as_str() {
                "IN" => 1,
                "CH" => 3,
                _ => 4,
            };
        } else {
            usage_error(&format!("unexpected argument '{arg}'"));
        }
    }
    o
}

/// The first name server of netstack, /etc/net/dns or /etc/resolv.conf.
fn default_server() -> Option<String> {
    for path in ["/scheme/netcfg/resolv/nameserver", "/etc/net/dns"] {
        if let Ok(s) = std::fs::read_to_string(path) {
            if let Some(line) = s.lines().map(str::trim).find(|l| !l.is_empty()) {
                return Some(line.to_string());
            }
        }
    }
    let conf = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .map(|s| s.trim().to_string())
        .next()
}

fn encode_name(name: &str, out: &mut Vec<u8>) {
    for label in name.trim_end_matches('.').split('.').filter(|l| !l.is_empty()) {
        let bytes = label.as_bytes();
        if bytes.len() > 63 {
            usage_error(&format!("'{name}' is not a legal name (label too long)"));
        }
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0);
}

fn build_query(id: u16, o: &Options, name: &str, qtype: u16) -> Vec<u8> {
    let flags: u16 = if o.recurse { 0x0100 } else { 0 };
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&flags.to_be_bytes());
    q.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1]);
    encode_name(name, &mut q);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&o.qclass.to_be_bytes());
    // EDNS0 OPT: root name, type 41, UDP payload 1232, no flags.
    q.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0, 0, 0, 0]);
    q
}

struct Reader<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Option<u8> {
        let b = *self.msg.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes([self.u8()?, self.u8()?, self.u8()?, self.u8()?]))
    }
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let b = self.msg.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(b)
    }
    /// A domain name, following compression pointers, as dig prints it.
    fn name(&mut self) -> Option<String> {
        let mut out = String::new();
        let mut pos = self.pos;
        let mut jumped = false;
        for _ in 0..128 {
            let len = *self.msg.get(pos)? as usize;
            if len & 0xc0 == 0xc0 {
                let ptr = ((len & 0x3f) << 8) | *self.msg.get(pos + 1)? as usize;
                if !jumped {
                    self.pos = pos + 2;
                }
                jumped = true;
                pos = ptr;
                continue;
            }
            if len == 0 {
                if !jumped {
                    self.pos = pos + 1;
                }
                if out.is_empty() {
                    out.push('.');
                }
                return Some(out);
            }
            for &b in self.msg.get(pos + 1..pos + 1 + len)? {
                escape_label_byte(b, &mut out);
            }
            out.push('.');
            pos += 1 + len;
        }
        None
    }
}

fn escape_label_byte(b: u8, out: &mut String) {
    match b {
        b'.' | b';' | b'\\' | b'(' | b')' | b'@' | b'$' | b'"' => {
            out.push('\\');
            out.push(b as char);
        }
        0x21..=0x7e => out.push(b as char),
        _ => {
            let _ = write!(out, "\\{b:03}");
        }
    }
}

/// A character string, quoted as dig prints it.
fn quoted(bytes: &[u8]) -> String {
    let mut s = String::from("\"");
    for &b in bytes {
        match b {
            b'"' | b'\\' => {
                s.push('\\');
                s.push(b as char);
            }
            0x20..=0x7e => s.push(b as char),
            _ => {
                let _ = write!(s, "\\{b:03}");
            }
        }
    }
    s.push('"');
    s
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// The record data in dig's text form.
fn rdata(msg: &[u8], rtype: u16, start: usize, len: usize) -> Option<String> {
    let data = msg.get(start..start + len)?;
    let mut r = Reader { msg, pos: start };
    let text = match rtype {
        1 if len == 4 => Ipv4Addr::new(data[0], data[1], data[2], data[3]).to_string(),
        28 if len == 16 => Ipv6Addr::from(<[u8; 16]>::try_from(data).ok()?).to_string(),
        2 | 5 | 12 => r.name()?,
        15 => {
            let pref = r.u16()?;
            format!("{pref} {}", r.name()?)
        }
        6 => {
            let (mname, rname) = (r.name()?, r.name()?);
            let v: Vec<String> = (0..5).map(|_| r.u32().map(|n| n.to_string())).collect::<Option<_>>()?;
            format!("{mname} {rname} {}", v.join(" "))
        }
        16 | 13 => {
            let mut parts = Vec::new();
            while r.pos < start + len {
                let n = r.u8()? as usize;
                parts.push(quoted(r.bytes(n)?));
            }
            parts.join(" ")
        }
        33 => {
            let (prio, weight, port) = (r.u16()?, r.u16()?, r.u16()?);
            format!("{prio} {weight} {port} {}", r.name()?)
        }
        257 => {
            let flags = r.u8()?;
            let tag_len = r.u8()? as usize;
            let tag = String::from_utf8_lossy(r.bytes(tag_len)?).into_owned();
            let value = r.bytes(start + len - r.pos)?;
            format!("{flags} {tag} {}", quoted(value))
        }
        _ => {
            if len == 0 {
                "\\# 0".to_string()
            } else {
                format!("\\# {len} {}", hex(data))
            }
        }
    };
    Some(text)
}

struct Record {
    name: String,
    rtype: u16,
    class: u16,
    ttl: u32,
    data: String,
}

struct Response {
    id: u16,
    flags: u16,
    question: Vec<(String, u16, u16)>,
    sections: [Vec<Record>; 3],
    edns_udp: Option<u16>,
}

fn parse(msg: &[u8]) -> Option<Response> {
    let mut r = Reader { msg, pos: 0 };
    let id = r.u16()?;
    let flags = r.u16()?;
    let counts = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
    let mut question = Vec::new();
    for _ in 0..counts[0] {
        question.push((r.name()?, r.u16()?, r.u16()?));
    }
    let mut sections: [Vec<Record>; 3] = Default::default();
    let mut edns_udp = None;
    for (i, section) in sections.iter_mut().enumerate() {
        for _ in 0..counts[i + 1] {
            let name = r.name()?;
            let (rtype, class, ttl, len) = (r.u16()?, r.u16()?, r.u32()?, r.u16()? as usize);
            let start = r.pos;
            r.bytes(len)?;
            if rtype == 41 {
                edns_udp = Some(class);
                continue;
            }
            let data = rdata(msg, rtype, start, len)?;
            section.push(Record {
                name,
                rtype,
                class,
                ttl,
                data,
            });
        }
    }
    Some(Response {
        id,
        flags,
        question,
        sections,
        edns_udp,
    })
}

fn exchange_udp(server: SocketAddr, query: &[u8], o: &Options) -> Option<Vec<u8>> {
    let bind: SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let sock = UdpSocket::bind(bind).ok()?;
    sock.connect(server).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(o.timeout))).ok()?;
    let mut buf = vec![0u8; 65535];
    for _ in 0..o.tries {
        sock.send(query).ok()?;
        let deadline = Instant::now() + Duration::from_secs(o.timeout);
        while Instant::now() < deadline {
            match sock.recv(&mut buf) {
                // Only the answer to this query (the same id).
                Ok(n) if n >= 2 && buf[..2] == query[..2] => return Some(buf[..n].to_vec()),
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
    None
}

fn exchange_tcp(server: SocketAddr, query: &[u8], o: &Options) -> Option<Vec<u8>> {
    let timeout = Duration::from_secs(o.timeout);
    for _ in 0..o.tries {
        let Ok(mut s) = TcpStream::connect_timeout(&server, timeout) else {
            continue;
        };
        s.set_read_timeout(Some(timeout)).ok()?;
        let mut framed = (query.len() as u16).to_be_bytes().to_vec();
        framed.extend_from_slice(query);
        s.write_all(&framed).ok()?;
        let mut len = [0u8; 2];
        if s.read_exact(&mut len).is_err() {
            continue;
        }
        let mut msg = vec![0u8; u16::from_be_bytes(len) as usize];
        if s.read_exact(&mut msg).is_ok() {
            return Some(msg);
        }
    }
    None
}

fn flags_text(flags: u16) -> String {
    let names = [
        (0x8000, "qr"),
        (0x0400, "aa"),
        (0x0200, "tc"),
        (0x0100, "rd"),
        (0x0080, "ra"),
        (0x0020, "ad"),
        (0x0010, "cd"),
    ];
    names
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join(" ")
}

fn print_record(rec: &Record) {
    println!(
        "{}\t\t{}\t{}\t{}\t{}",
        rec.name,
        rec.ttl,
        class_name(rec.class),
        type_name(rec.rtype),
        rec.data
    );
}

fn main() {
    let o = parse_args();
    let (name, qtype) = match &o.name {
        Some(n) => (
            if n.ends_with('.') { n.clone() } else { format!("{n}.") },
            o.qtype.unwrap_or(1),
        ),
        // As dig: the root name servers.
        None => (".".to_string(), o.qtype.unwrap_or(2)),
    };
    let server_name = o
        .server
        .clone()
        .or_else(default_server)
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let server = match server_name.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, o.port),
        Err(_) => match (server_name.as_str(), o.port).to_socket_addrs().ok().and_then(|mut a| a.next()) {
            Some(a) => a,
            None => {
                eprintln!("dig: couldn't get address for '{server_name}': not found");
                exit(10);
            }
        },
    };

    let id = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() ^ d.as_secs() as u32)
        .unwrap_or(0)
        ^ std::process::id()) as u16;
    let query = build_query(id, &o, &name, qtype);
    let started = Instant::now();
    let mut via_tcp = o.tcp;
    let mut reply = if o.tcp {
        exchange_tcp(server, &query, &o)
    } else {
        exchange_udp(server, &query, &o)
    };
    // A truncated answer: again over TCP, as dig does.
    if !o.tcp && reply.as_ref().is_some_and(|m| m.len() > 3 && m[2] & 0x02 != 0) {
        if !o.short {
            println!(";; Truncated, retrying in TCP mode.");
        }
        via_tcp = true;
        reply = exchange_tcp(server, &query, &o).or(reply);
    }
    let elapsed = started.elapsed();
    let Some(msg) = reply else {
        println!(";; communications error to {}#{}: timed out", server.ip(), server.port());
        println!(";; no servers could be reached");
        exit(9);
    };
    let Some(resp) = parse(&msg) else {
        println!(";; Got bad packet: FORMERR");
        exit(9);
    };

    if o.short {
        for rec in &resp.sections[0] {
            println!("{}", rec.data);
        }
        return;
    }

    let shown_name = o.name.clone().unwrap_or_default();
    println!();
    println!(
        "; <<>> DiG (Redox extrautils) <<>> {}{}{}",
        o.server.as_ref().map_or(String::new(), |s| format!("@{s} ")),
        shown_name,
        o.qtype.map_or(String::new(), |t| format!(" {}", type_name(t)))
    );
    if o.server.is_some() {
        println!("; (1 server found)");
    }
    println!(";; global options: +cmd");
    println!(";; Got answer:");
    let rcode = (resp.flags & 0xf) as usize;
    println!(
        ";; ->>HEADER<<- opcode: QUERY, status: {}, id: {}",
        RCODES.get(rcode).map_or(format!("RCODE{rcode}"), |s| s.to_string()),
        resp.id
    );
    println!(
        ";; flags: {}; QUERY: {}, ANSWER: {}, AUTHORITY: {}, ADDITIONAL: {}",
        flags_text(resp.flags),
        resp.question.len(),
        resp.sections[0].len(),
        resp.sections[1].len(),
        resp.sections[2].len() + usize::from(resp.edns_udp.is_some())
    );
    if let Some(udp) = resp.edns_udp {
        println!();
        println!(";; OPT PSEUDOSECTION:");
        println!("; EDNS: version: 0, flags:; udp: {udp}");
    } else {
        println!();
    }
    println!(";; QUESTION SECTION:");
    for (qname, qt, qc) in &resp.question {
        println!(";{qname}\t\t\t{}\t{}", class_name(*qc), type_name(*qt));
    }
    for (title, section) in ["ANSWER", "AUTHORITY", "ADDITIONAL"].iter().zip(&resp.sections) {
        if !section.is_empty() {
            println!();
            println!(";; {title} SECTION:");
            for rec in section {
                print_record(rec);
            }
        }
    }
    println!();
    println!(";; Query time: {} msec", elapsed.as_millis());
    println!(
        ";; SERVER: {}#{}({}) ({})",
        server.ip(),
        server.port(),
        server_name,
        if via_tcp { "TCP" } else { "UDP" }
    );
    println!(
        ";; WHEN: {} seconds since the epoch",
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    );
    println!(";; MSG SIZE  rcvd: {}", msg.len());
    println!();
}
