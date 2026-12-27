//! gencat: compile message catalogs for catopen and catgets.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/gencat.html>.
//!
//! The catalog format is NetBSD's (as musl and relibc read it), big
//! endian: a header of magic 0xff88ff89, the number of sets, the size of
//! the rest, and the offsets (in the rest) of the message headers and the
//! texts; the sets (number, message count, index of the first message
//! header); the message headers (number, length with the NUL, offset of the
//! text); the NUL-terminated texts. Sets and messages are sorted.

use std::collections::BTreeMap;
use std::convert::TryInto;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::process;

const MAGIC: u32 = 0xff88_ff89;
const HEADER: usize = 20;
/// NL_SETD: the set of messages before any $set.
const DEFAULT_SET: u32 = 1;

type Catalog = BTreeMap<u32, BTreeMap<u32, Vec<u8>>>;

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The messages of an existing catalog, to merge the new ones into.
fn read_catalog(data: &[u8]) -> Option<Catalog> {
    if word(data, 0)? != MAGIC || HEADER + word(data, 8)? as usize != data.len() {
        return None;
    }
    let sets = word(data, 4)? as usize;
    let headers = HEADER + word(data, 12)? as usize;
    let texts = HEADER + word(data, 16)? as usize;
    let mut catalog = Catalog::new();
    for s in 0..sets {
        let at = HEADER + s * 12;
        let (set, count, first) = (word(data, at)?, word(data, at + 4)?, word(data, at + 8)?);
        let messages = catalog.entry(set).or_default();
        for m in 0..count as usize {
            let at = headers + (first as usize + m) * 12;
            let offset = texts + word(data, at + 8)? as usize;
            let len = data.get(offset..)?.iter().position(|&b| b == 0)?;
            messages.insert(word(data, at)?, data[offset..offset + len].to_vec());
        }
    }
    Some(catalog)
}

fn write_catalog(catalog: &Catalog) -> Vec<u8> {
    let sets: Vec<_> = catalog.iter().filter(|(_, m)| !m.is_empty()).collect();
    let mut set_table = Vec::new();
    let mut msg_table = Vec::new();
    let mut texts = Vec::new();
    let mut index = 0_u32;
    for (set, messages) in &sets {
        set_table.extend_from_slice(&set.to_be_bytes());
        set_table.extend_from_slice(&(messages.len() as u32).to_be_bytes());
        set_table.extend_from_slice(&index.to_be_bytes());
        for (id, text) in messages.iter() {
            msg_table.extend_from_slice(&id.to_be_bytes());
            msg_table.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
            msg_table.extend_from_slice(&(texts.len() as u32).to_be_bytes());
            texts.extend_from_slice(text);
            texts.push(0);
            index += 1;
        }
    }
    let rest = set_table.len() + msg_table.len() + texts.len();
    let mut out = Vec::with_capacity(HEADER + rest);
    out.extend_from_slice(&MAGIC.to_be_bytes());
    out.extend_from_slice(&(sets.len() as u32).to_be_bytes());
    out.extend_from_slice(&(rest as u32).to_be_bytes());
    out.extend_from_slice(&(set_table.len() as u32).to_be_bytes());
    out.extend_from_slice(&((set_table.len() + msg_table.len()) as u32).to_be_bytes());
    out.extend_from_slice(&set_table);
    out.extend_from_slice(&msg_table);
    out.extend_from_slice(&texts);
    out
}

/// A number at the start of `s`, and the rest.
fn number(s: &[u8]) -> Option<(u32, &[u8])> {
    let digits = s.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let n = std::str::from_utf8(&s[..digits]).ok()?.parse().ok()?;
    Some((n, &s[digits..]))
}

fn is_blank(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

struct Parser<'a> {
    name: &'a str,
    line: usize,
    set: u32,
    quote: Option<u8>,
}

impl Parser<'_> {
    fn error(&self, what: &str) -> String {
        format!("{}:{}: {}", self.name, self.line, what)
    }

    /// Parses one message source file into `catalog`.
    fn parse(&mut self, source: &[u8], catalog: &mut Catalog) -> Result<(), String> {
        let mut lines = source.split(|&b| b == b'\n').peekable();
        while let Some(line) = lines.next() {
            self.line += 1;
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            if line[0] == b'$' {
                self.directive(&line[1..], catalog)?;
                continue;
            }
            let Some((id, rest)) = number(line) else {
                // Lines that are neither directives nor messages: POSIX
                // leaves them undefined; they are skipped, as blank lines.
                if line.iter().all(|&b| is_blank(b)) {
                    continue;
                }
                return Err(self.error("invalid line"));
            };
            if rest.is_empty() {
                // A number alone deletes the message.
                if let Some(messages) = catalog.get_mut(&self.set) {
                    messages.remove(&id);
                }
                continue;
            }
            if !is_blank(rest[0]) {
                return Err(self.error("invalid message number"));
            }
            let mut text = Vec::new();
            let mut src = rest[1..].to_vec();
            let mut quoted = false;
            if let Some(q) = self.quote {
                if src.first() == Some(&q) {
                    quoted = true;
                    src.remove(0);
                }
            }
            loop {
                match self.text(&src, quoted, &mut text) {
                    Ok(true) => {
                        // A continued line.
                        let Some(next) = lines.next() else {
                            break;
                        };
                        self.line += 1;
                        src = next.strip_suffix(b"\r").unwrap_or(next).to_vec();
                    }
                    Ok(false) => break,
                    Err(e) => return Err(self.error(e)),
                }
            }
            catalog.entry(self.set).or_default().insert(id, text);
        }
        Ok(())
    }

    fn directive(&mut self, rest: &[u8], catalog: &mut Catalog) -> Result<(), String> {
        let word_len = rest.iter().take_while(|&&b| !is_blank(b)).count();
        let (word, args) = rest.split_at(word_len);
        let args: Vec<u8> = args.iter().copied().skip_while(|&b| is_blank(b)).collect();
        match word {
            b"set" => {
                let Some((n, _)) = number(&args) else {
                    return Err(self.error("$set needs a set number"));
                };
                if n == 0 {
                    return Err(self.error("set numbers start at 1"));
                }
                self.set = n;
                catalog.entry(n).or_default();
            }
            b"delset" => {
                let Some((n, _)) = number(&args) else {
                    return Err(self.error("$delset needs a set number"));
                };
                catalog.remove(&n);
            }
            b"quote" => self.quote = args.first().copied(),
            // "$" and a blank (or nothing) begins a comment; other words are
            // unknown directives, ignored as comments too.
            _ => {}
        }
        Ok(())
    }

    /// Appends the text of `src` to `out`; true when it goes on on the next
    /// line (a final backslash).
    fn text(&self, src: &[u8], quoted: bool, out: &mut Vec<u8>) -> Result<bool, &'static str> {
        let mut i = 0;
        while i < src.len() {
            let b = src[i];
            if quoted && Some(b) == self.quote {
                // The closing quote; what follows it is ignored.
                return Ok(false);
            }
            if b != b'\\' {
                out.push(b);
                i += 1;
                continue;
            }
            i += 1;
            let Some(&e) = src.get(i) else {
                return Ok(true);
            };
            i += 1;
            match e {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0b),
                b'b' => out.push(0x08),
                b'r' => out.push(b'\r'),
                b'f' => out.push(0x0c),
                b'\\' => out.push(b'\\'),
                b'0'..=b'7' => {
                    let mut v = u32::from(e - b'0');
                    let mut n = 1;
                    while n < 3 {
                        match src.get(i) {
                            Some(&d @ b'0'..=b'7') => {
                                v = v * 8 + u32::from(d - b'0');
                                i += 1;
                                n += 1;
                            }
                            _ => break,
                        }
                    }
                    if v > 0xff {
                        return Err("octal escape out of range");
                    }
                    out.push(v as u8);
                }
                other => out.push(other),
            }
        }
        if quoted {
            return Err("unterminated quoted message");
        }
        Ok(false)
    }
}

fn usage() -> ! {
    eprintln!("usage: gencat catfile msgfile...");
    process::exit(1);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 {
        usage();
    }
    let cat_path = &args[0];

    let mut catalog = Catalog::new();
    if cat_path != "-" {
        if let Ok(old) = fs::read(cat_path) {
            if !old.is_empty() {
                match read_catalog(&old) {
                    Some(old) => catalog = old,
                    None => {
                        eprintln!("gencat: {}: not a message catalog", cat_path);
                        process::exit(1);
                    }
                }
            }
        }
    }

    for msg_path in &args[1..] {
        let source = if msg_path == "-" {
            let mut s = Vec::new();
            if let Err(e) = io::stdin().read_to_end(&mut s) {
                eprintln!("gencat: stdin: {}", e);
                process::exit(1);
            }
            s
        } else {
            match fs::read(msg_path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("gencat: {}: {}", msg_path, e);
                    process::exit(1);
                }
            }
        };
        let mut parser = Parser {
            name: msg_path,
            line: 0,
            set: DEFAULT_SET,
            quote: None,
        };
        if let Err(e) = parser.parse(&source, &mut catalog) {
            eprintln!("gencat: {}", e);
            process::exit(1);
        }
    }

    let out = write_catalog(&catalog);
    let written = if cat_path == "-" {
        io::stdout().write_all(&out)
    } else {
        fs::write(cat_path, &out)
    };
    if let Err(e) = written {
        eprintln!("gencat: {}: {}", cat_path, e);
        process::exit(1);
    }
}
