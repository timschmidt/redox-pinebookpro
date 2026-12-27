//! `iconv.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/iconv.h.html>.
//!
//! Character set names are matched ignoring case, `-` and `_`. A target may
//! end in `//IGNORE` (characters it cannot hold are dropped) or `//TRANSLIT`
//! (they become `?`); either way they count as irreversible conversions.

use alloc::boxed::Box;

use crate::{
    c_str::CStr,
    header::errno::{E2BIG, EBADF, EILSEQ, EINVAL},
    platform::{
        ERRNO,
        types::{c_char, c_int, c_void, size_t},
    },
};

#[allow(non_camel_case_types)]
pub type iconv_t = *mut c_void;

const ERROR: size_t = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endian {
    Big,
    Little,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Charset {
    Utf8,
    /// UTF-16 or UTF-32 without an order: a byte order mark decides when
    /// reading (native order without one); written in native order after a
    /// mark, as glibc does.
    Utf16(Option<Endian>),
    Utf32(Option<Endian>),
    /// UCS-2: UTF-16 without surrogates.
    Ucs2(Endian),
    Ascii,
    Latin1,
    Latin9,
    Cp1252,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unconvertible {
    Fail,
    Ignore,
    Translit,
}

struct Conv {
    from: Charset,
    to: Charset,
    unconvertible: Unconvertible,
    /// The byte order a mark gave the input, for the conversion's life (or
    /// until a reset).
    from_order: Option<Endian>,
    /// A byte order mark is still to be written before the output.
    to_mark: bool,
}

const NATIVE: Endian = if cfg!(target_endian = "little") {
    Endian::Little
} else {
    Endian::Big
};

fn charset(name: &[u8]) -> Option<Charset> {
    let mut norm = [0_u8; 32];
    let mut len = 0;
    for &b in name {
        if b == b'-' || b == b'_' {
            continue;
        }
        *norm.get_mut(len)? = b.to_ascii_uppercase();
        len += 1;
    }
    Some(match &norm[..len] {
        b"UTF8" => Charset::Utf8,
        b"UTF16" => Charset::Utf16(None),
        b"UTF16LE" => Charset::Utf16(Some(Endian::Little)),
        b"UTF16BE" => Charset::Utf16(Some(Endian::Big)),
        b"UTF32" | b"UCS4" => Charset::Utf32(None),
        b"UTF32LE" | b"UCS4LE" => Charset::Utf32(Some(Endian::Little)),
        b"UTF32BE" | b"UCS4BE" => Charset::Utf32(Some(Endian::Big)),
        b"WCHART" => Charset::Utf32(Some(NATIVE)),
        b"UCS2" => Charset::Ucs2(NATIVE),
        b"UCS2BE" => Charset::Ucs2(Endian::Big),
        b"UCS2LE" => Charset::Ucs2(Endian::Little),
        b"ASCII" | b"USASCII" | b"ANSIX3.41968" | b"646" => Charset::Ascii,
        b"ISO88591" | b"LATIN1" | b"L1" | b"ISO885911987" | b"CP819" => Charset::Latin1,
        b"ISO885915" | b"LATIN9" | b"LATIN0" => Charset::Latin9,
        b"CP1252" | b"WINDOWS1252" => Charset::Cp1252,
        _ => return None,
    })
}

/// CP1252's 0x80..0xA0 (0 for the five unassigned bytes).
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC,
    0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
];

/// ISO-8859-15's differences from ISO-8859-1: (byte, character).
const LATIN9_DIFF: [(u8, u32); 8] = [
    (0xA4, 0x20AC),
    (0xA6, 0x0160),
    (0xA8, 0x0161),
    (0xB4, 0x017D),
    (0xB8, 0x017E),
    (0xBC, 0x0152),
    (0xBD, 0x0153),
    (0xBE, 0x0178),
];

enum Decoded {
    /// A character and the bytes it took.
    Char(u32, usize),
    /// A byte order mark of this many bytes, which gives the order.
    Mark(Endian, usize),
    Incomplete,
    Invalid,
}

fn unit16(b: &[u8], order: Endian) -> u32 {
    let v = [b[0], b[1]];
    u32::from(match order {
        Endian::Big => u16::from_be_bytes(v),
        Endian::Little => u16::from_le_bytes(v),
    })
}

fn unit32(b: &[u8], order: Endian) -> u32 {
    let v = [b[0], b[1], b[2], b[3]];
    match order {
        Endian::Big => u32::from_be_bytes(v),
        Endian::Little => u32::from_le_bytes(v),
    }
}

fn valid(c: u32) -> bool {
    c < 0x11_0000 && !(0xD800..0xE000).contains(&c)
}

fn decode(cs: Charset, order: Option<Endian>, b: &[u8]) -> Decoded {
    let Some(&first) = b.first() else {
        return Decoded::Incomplete;
    };
    match cs {
        Charset::Utf8 => {
            let need = match first {
                0x00..=0x7F => return Decoded::Char(first.into(), 1),
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => return Decoded::Invalid,
            };
            // Continuation bytes so far must be right even if incomplete.
            for (i, &c) in b.iter().enumerate().take(need).skip(1) {
                let ok = match (i, first) {
                    (1, 0xE0) => (0xA0..=0xBF).contains(&c),
                    (1, 0xED) => (0x80..=0x9F).contains(&c),
                    (1, 0xF0) => (0x90..=0xBF).contains(&c),
                    (1, 0xF4) => (0x80..=0x8F).contains(&c),
                    _ => c & 0xC0 == 0x80,
                };
                if !ok {
                    return Decoded::Invalid;
                }
            }
            if b.len() < need {
                return Decoded::Incomplete;
            }
            match core::str::from_utf8(&b[..need]) {
                Ok(s) => Decoded::Char(s.chars().next().map_or(0, u32::from), need),
                Err(_) => Decoded::Invalid,
            }
        }
        Charset::Utf16(_) | Charset::Ucs2(_) => {
            if b.len() < 2 {
                return Decoded::Incomplete;
            }
            let explicit = match cs {
                Charset::Ucs2(e) => Some(e),
                Charset::Utf16(fixed) => fixed,
                _ => None,
            };
            let order = explicit.or(order);
            if order.is_none() && explicit.is_none() {
                match (b[0], b[1]) {
                    (0xFE, 0xFF) => return Decoded::Mark(Endian::Big, 2),
                    (0xFF, 0xFE) => return Decoded::Mark(Endian::Little, 2),
                    _ => {}
                }
            }
            let order = order.unwrap_or(NATIVE);
            let u = unit16(b, order);
            match u {
                0xD800..=0xDBFF if matches!(cs, Charset::Utf16(_)) => {
                    if b.len() < 4 {
                        return Decoded::Incomplete;
                    }
                    let low = unit16(&b[2..], order);
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Decoded::Invalid;
                    }
                    Decoded::Char(0x10000 + ((u - 0xD800) << 10) + (low - 0xDC00), 4)
                }
                0xD800..=0xDFFF => Decoded::Invalid,
                _ => Decoded::Char(u, 2),
            }
        }
        Charset::Utf32(fixed) => {
            if b.len() < 4 {
                return Decoded::Incomplete;
            }
            if fixed.is_none() && order.is_none() {
                match (b[0], b[1], b[2], b[3]) {
                    (0, 0, 0xFE, 0xFF) => return Decoded::Mark(Endian::Big, 4),
                    (0xFF, 0xFE, 0, 0) => return Decoded::Mark(Endian::Little, 4),
                    _ => {}
                }
            }
            let c = unit32(b, fixed.or(order).unwrap_or(NATIVE));
            if valid(c) {
                Decoded::Char(c, 4)
            } else {
                Decoded::Invalid
            }
        }
        Charset::Ascii if first >= 0x80 => Decoded::Invalid,
        Charset::Ascii | Charset::Latin1 => Decoded::Char(first.into(), 1),
        Charset::Latin9 => Decoded::Char(
            LATIN9_DIFF
                .iter()
                .find(|&&(byte, _)| byte == first)
                .map_or(first.into(), |&(_, c)| c),
            1,
        ),
        Charset::Cp1252 => match first {
            0x80..=0x9F => match CP1252_HIGH[usize::from(first - 0x80)] {
                0 => Decoded::Invalid,
                c => Decoded::Char(c.into(), 1),
            },
            _ => Decoded::Char(first.into(), 1),
        },
    }
}

/// `c` in `cs` into `out`: the length, or None if `cs` cannot hold it.
fn encode(cs: Charset, c: u32, out: &mut [u8; 4]) -> Option<usize> {
    let put16 = |out: &mut [u8; 4], at: usize, u: u32, order: Endian| {
        let u = u as u16;
        let bytes = match order {
            Endian::Big => u.to_be_bytes(),
            Endian::Little => u.to_le_bytes(),
        };
        out[at..at + 2].copy_from_slice(&bytes);
    };
    match cs {
        Charset::Utf8 => {
            let ch = char::from_u32(c)?;
            Some(ch.encode_utf8(out).len())
        }
        Charset::Utf16(order) => {
            let order = order.unwrap_or(NATIVE);
            if c >= 0x10000 {
                let c = c - 0x10000;
                put16(out, 0, 0xD800 + (c >> 10), order);
                put16(out, 2, 0xDC00 + (c & 0x3FF), order);
                Some(4)
            } else {
                put16(out, 0, c, order);
                Some(2)
            }
        }
        Charset::Ucs2(order) => {
            if c >= 0x10000 {
                return None;
            }
            put16(out, 0, c, order);
            Some(2)
        }
        Charset::Utf32(order) => {
            *out = match order.unwrap_or(NATIVE) {
                Endian::Big => c.to_be_bytes(),
                Endian::Little => c.to_le_bytes(),
            };
            Some(4)
        }
        Charset::Ascii => {
            out[0] = u8::try_from(c).ok().filter(|b| *b < 0x80)?;
            Some(1)
        }
        Charset::Latin1 => {
            out[0] = u8::try_from(c).ok()?;
            Some(1)
        }
        Charset::Latin9 => {
            if let Some(&(byte, _)) = LATIN9_DIFF.iter().find(|&&(_, ch)| ch == c) {
                out[0] = byte;
            } else {
                let b = u8::try_from(c).ok()?;
                if LATIN9_DIFF.iter().any(|&(byte, _)| byte == b) {
                    return None;
                }
                out[0] = b;
            }
            Some(1)
        }
        Charset::Cp1252 => {
            out[0] = match CP1252_HIGH.iter().position(|&u| u32::from(u) == c && u != 0) {
                Some(i) => 0x80 + i as u8,
                None => u8::try_from(c).ok().filter(|b| !(0x80..0xA0).contains(b))?,
            };
            Some(1)
        }
    }
}

/// Whether output in `cs` begins with a byte order mark.
fn marked(cs: Charset) -> bool {
    matches!(cs, Charset::Utf16(None) | Charset::Utf32(None))
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/iconv_open.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> iconv_t {
    let to = unsafe { CStr::from_ptr(tocode) }.to_bytes();
    let from = unsafe { CStr::from_ptr(fromcode) }.to_bytes();

    // "NAME//SUFFIX//SUFFIX"
    let mut to_parts = to.split(|&b| b == b'/').filter(|p| !p.is_empty());
    let to_name = to_parts.next().unwrap_or(b"");
    let mut unconvertible = Unconvertible::Fail;
    for suffix in to_parts {
        if suffix.eq_ignore_ascii_case(b"IGNORE") {
            unconvertible = Unconvertible::Ignore;
        } else if suffix.eq_ignore_ascii_case(b"TRANSLIT") && unconvertible == Unconvertible::Fail
        {
            unconvertible = Unconvertible::Translit;
        }
    }
    let from_name = from.split(|&b| b == b'/').next().unwrap_or(b"");

    let (Some(to), Some(from)) = (charset(to_name), charset(from_name)) else {
        ERRNO.set(EINVAL);
        return usize::MAX as iconv_t;
    };
    Box::into_raw(Box::new(Conv {
        from,
        to,
        unconvertible,
        from_order: None,
        to_mark: marked(to),
    }))
    .cast()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/iconv_close.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iconv_close(cd: iconv_t) -> c_int {
    if cd.is_null() || cd as usize == usize::MAX {
        ERRNO.set(EBADF);
        return -1;
    }
    drop(unsafe { Box::from_raw(cd.cast::<Conv>()) });
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/iconv.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iconv(
    cd: iconv_t,
    inbuf: *mut *mut c_char,
    inbytesleft: *mut size_t,
    outbuf: *mut *mut c_char,
    outbytesleft: *mut size_t,
) -> size_t {
    if cd.is_null() || cd as usize == usize::MAX {
        ERRNO.set(EBADF);
        return ERROR;
    }
    let conv = unsafe { &mut *cd.cast::<Conv>() };

    // No input: back to the initial state (no shift sequence to write).
    if inbuf.is_null() || unsafe { (*inbuf).is_null() } {
        conv.from_order = None;
        conv.to_mark = marked(conv.to);
        return 0;
    }

    let mut input = unsafe { *inbuf }.cast::<u8>().cast_const();
    let mut in_left = unsafe { *inbytesleft };
    let (mut output, mut out_left) = if outbuf.is_null() || unsafe { (*outbuf).is_null() } {
        (core::ptr::null_mut::<u8>(), 0)
    } else {
        (unsafe { *outbuf }.cast::<u8>(), unsafe { *outbytesleft })
    };

    let mut irreversible = 0;
    let mut error = 0;
    while in_left > 0 {
        let window = unsafe { core::slice::from_raw_parts(input, in_left.min(8)) };
        let (c, used) = match decode(conv.from, conv.from_order, window) {
            Decoded::Char(c, used) => (c, used),
            Decoded::Mark(order, used) => {
                conv.from_order = Some(order);
                input = unsafe { input.add(used) };
                in_left -= used;
                continue;
            }
            Decoded::Incomplete => {
                error = EINVAL;
                break;
            }
            Decoded::Invalid => {
                error = EILSEQ;
                break;
            }
        };

        let mut mark = [0_u8; 4];
        let mark_len = if conv.to_mark {
            encode(conv.to, 0xFEFF, &mut mark).unwrap_or(0)
        } else {
            0
        };
        let mut bytes = [0_u8; 4];
        let len = match encode(conv.to, c, &mut bytes) {
            Some(len) => len,
            None => match conv.unconvertible {
                Unconvertible::Fail => {
                    error = EILSEQ;
                    break;
                }
                Unconvertible::Ignore => {
                    irreversible += 1;
                    0
                }
                Unconvertible::Translit => {
                    irreversible += 1;
                    encode(conv.to, u32::from(b'?'), &mut bytes).unwrap_or(0)
                }
            },
        };
        // The mark goes out on its own, as glibc writes it.
        if mark_len > 0 {
            if mark_len > out_left {
                error = E2BIG;
                break;
            }
            unsafe {
                core::ptr::copy_nonoverlapping(mark.as_ptr(), output, mark_len);
                output = output.add(mark_len);
            }
            out_left -= mark_len;
            conv.to_mark = false;
        }
        if len > out_left {
            error = E2BIG;
            break;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), output, len);
            output = output.add(len);
        }
        out_left -= len;
        input = unsafe { input.add(used) };
        in_left -= used;
    }

    unsafe {
        *inbuf = input.cast_mut().cast();
        *inbytesleft = in_left;
        if !outbuf.is_null() && !(*outbuf).is_null() {
            *outbuf = output.cast();
            *outbytesleft = out_left;
        }
    }
    if error != 0 {
        ERRNO.set(error);
        return ERROR;
    }
    irreversible
}
