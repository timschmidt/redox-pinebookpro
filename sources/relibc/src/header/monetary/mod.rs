//! `monetary.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/monetary.h.html>.

use alloc::{format, vec::Vec};
use core::{ffi::VaList, slice};

use crate::{
    c_str::CStr,
    header::{
        bits_locale_t::locale_t,
        errno::{E2BIG, EINVAL},
        locale::{LC_GLOBAL_LOCALE, data::lconv, lconv_of, uselocale},
    },
    platform::{
        self,
        types::{c_char, size_t, ssize_t},
    },
};

/// CHAR_MAX: a value the locale leaves unspecified.
const UNSPECIFIED: c_char = c_char::MAX;

/// One conversion's flags, width and precisions.
struct Spec {
    fill: u8,
    group: bool,
    parens: bool,
    symbol: bool,
    left: bool,
    width: usize,
    left_prec: Option<usize>,
    right_prec: Option<usize>,
    international: bool,
}

/// The parts of the locale a conversion uses.
struct Monetary<'a> {
    symbol: &'a [u8],
    radix: &'a [u8],
    thousands_sep: &'a [u8],
    grouping: &'a [u8],
    positive_sign: &'a [u8],
    negative_sign: &'a [u8],
    frac_digits: c_char,
    p_cs_precedes: c_char,
    p_sep_by_space: c_char,
    p_sign_posn: c_char,
    n_cs_precedes: c_char,
    n_sep_by_space: c_char,
    n_sign_posn: c_char,
}

/// A c_char as a byte (c_char is signed on some targets).
fn uc(c: c_char) -> u8 {
    c as u8
}

fn bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(p) }.to_bytes()
    }
}

/// `int` unless it is unspecified.
fn or(int: c_char, local: c_char) -> c_char {
    if int == UNSPECIFIED { local } else { int }
}

impl<'a> Monetary<'a> {
    fn new(lc: &'a lconv, international: bool) -> Self {
        let mut m = Monetary {
            symbol: bytes(lc.currency_symbol),
            radix: bytes(lc.mon_decimal_point),
            thousands_sep: bytes(lc.mon_thousands_sep),
            grouping: bytes(lc.mon_grouping),
            positive_sign: bytes(lc.positive_sign),
            negative_sign: bytes(lc.negative_sign),
            frac_digits: lc.frac_digits,
            p_cs_precedes: lc.p_cs_precedes,
            p_sep_by_space: lc.p_sep_by_space,
            p_sign_posn: lc.p_sign_posn,
            n_cs_precedes: lc.n_cs_precedes,
            n_sep_by_space: lc.n_sep_by_space,
            n_sign_posn: lc.n_sign_posn,
        };
        if international {
            // int_curr_symbol is the ISO 4217 code and the character that
            // separates it from the value ("USD "): the separator is the
            // sep_by_space space.
            let int_symbol = bytes(lc.int_curr_symbol);
            let (code, spaced) = match int_symbol.strip_suffix(b" ") {
                Some(code) => (code, 1),
                None => (int_symbol, 0),
            };
            m.symbol = code;
            m.frac_digits = lc.int_frac_digits;
            m.p_cs_precedes = or(lc.int_p_cs_precedes, lc.p_cs_precedes);
            m.n_cs_precedes = or(lc.int_n_cs_precedes, lc.n_cs_precedes);
            m.p_sign_posn = or(lc.int_p_sign_posn, lc.p_sign_posn);
            m.n_sign_posn = or(lc.int_n_sign_posn, lc.n_sign_posn);
            m.p_sep_by_space = or(lc.int_p_sep_by_space, spaced);
            m.n_sep_by_space = or(lc.int_n_sep_by_space, spaced);
        }
        m
    }
}

/// The group sizes of `grouping` from the right: a 0 repeats the last,
/// CHAR_MAX (or the end with nothing before) ends grouping.
fn group_sizes(grouping: &[u8], digits: usize) -> Vec<usize> {
    let mut sizes = Vec::new();
    let mut covered = 0;
    let mut last = 0;
    let mut i = 0;
    while covered < digits {
        let g = match grouping.get(i) {
            Some(&0) | None => last,
            Some(&g) if g == uc(UNSPECIFIED) => return sizes,
            Some(&g) => usize::from(g),
        };
        if g == 0 {
            return sizes;
        }
        sizes.push(g);
        covered += g;
        last = g;
        i += 1;
    }
    sizes
}

/// `digits` with thousands separators.
fn grouped(digits: &[u8], m: &Monetary) -> Vec<u8> {
    let sizes = group_sizes(m.grouping, digits.len());
    // The groups from the right; what is left over is the leading group.
    let mut cuts = Vec::new();
    let mut end = digits.len();
    for size in sizes {
        if end <= size {
            break;
        }
        end -= size;
        cuts.push(end);
    }
    let mut out = Vec::with_capacity(digits.len() + cuts.len() * m.thousands_sep.len());
    for (i, &d) in digits.iter().enumerate() {
        if cuts.contains(&i) {
            out.extend_from_slice(m.thousands_sep);
        }
        out.push(d);
    }
    out
}

/// The sign, symbol and value of one sign of the number, laid out as the
/// locale says: (prefix, number, suffix).
fn layout(m: &Monetary, spec: &Spec, negative: bool) -> (Vec<u8>, Vec<u8>) {
    let (cs_precedes, sep, mut posn, sign) = if negative {
        let sign = if m.negative_sign.is_empty() {
            &b"-"[..]
        } else {
            m.negative_sign
        };
        (m.n_cs_precedes, m.n_sep_by_space, m.n_sign_posn, sign)
    } else {
        (m.p_cs_precedes, m.p_sep_by_space, m.p_sign_posn, m.positive_sign)
    };
    let symbol: &[u8] = if spec.symbol { m.symbol } else { b"" };
    let cs_precedes = cs_precedes != 0;
    // No symbol: nothing to separate from it.
    let sep = if symbol.is_empty() || sep == UNSPECIFIED { 0 } else { sep };
    if spec.parens {
        posn = if negative { 0 } else { 1 };
    }
    if posn == UNSPECIFIED || uc(posn) > 4 {
        posn = 1;
    }
    let sp1: &[u8] = if sep == 1 { b" " } else { b"" };
    let sp2: &[u8] = if sep == 2 { b" " } else { b"" };

    // Everything before the number, and everything after it.
    let mut pre = Vec::new();
    let mut post = Vec::new();
    match (posn, cs_precedes) {
        (0, true) => {
            pre.extend_from_slice(b"(");
            pre.extend_from_slice(symbol);
            pre.extend_from_slice(sp1);
            post.extend_from_slice(b")");
        }
        (0, false) => {
            pre.extend_from_slice(b"(");
            post.extend_from_slice(sp1);
            post.extend_from_slice(symbol);
            post.extend_from_slice(b")");
        }
        (1, true) => {
            pre.extend_from_slice(sign);
            pre.extend_from_slice(sp2);
            pre.extend_from_slice(symbol);
            pre.extend_from_slice(sp1);
        }
        (1, false) => {
            pre.extend_from_slice(sign);
            pre.extend_from_slice(sp2);
            post.extend_from_slice(sp1);
            post.extend_from_slice(symbol);
        }
        (2, true) => {
            pre.extend_from_slice(symbol);
            pre.extend_from_slice(sp1);
            post.extend_from_slice(sp2);
            post.extend_from_slice(sign);
        }
        (2, false) => {
            post.extend_from_slice(sp1);
            post.extend_from_slice(symbol);
            post.extend_from_slice(sp2);
            post.extend_from_slice(sign);
        }
        (3, true) => {
            pre.extend_from_slice(sign);
            pre.extend_from_slice(sp2);
            pre.extend_from_slice(symbol);
            pre.extend_from_slice(sp1);
        }
        (3, false) => {
            post.extend_from_slice(sp1);
            post.extend_from_slice(sign);
            post.extend_from_slice(sp2);
            post.extend_from_slice(symbol);
        }
        (_, true) => {
            pre.extend_from_slice(symbol);
            pre.extend_from_slice(sp2);
            pre.extend_from_slice(sign);
            pre.extend_from_slice(sp1);
        }
        (_, false) => {
            post.extend_from_slice(sp1);
            post.extend_from_slice(symbol);
            post.extend_from_slice(sp2);
            post.extend_from_slice(sign);
        }
    }
    (pre, post)
}

/// Formats one value.
fn convert(out: &mut Vec<u8>, spec: &Spec, value: f64, lc: &lconv) {
    let m = Monetary::new(lc, spec.international);
    let negative = value.is_sign_negative() && value != 0.0;
    let prec = spec.right_prec.unwrap_or(if m.frac_digits == UNSPECIFIED {
        2
    } else {
        usize::from(uc(m.frac_digits))
    });
    // Correctly rounded, half to even on the exact value, as printf.
    let text = format!("{:.*}", prec, value.abs());
    let (int_digits, frac) = match text.split_once('.') {
        Some((i, f)) => (i.as_bytes(), f.as_bytes()),
        None => (text.as_bytes(), &b""[..]),
    };
    let group = spec.group && !m.thousands_sep.is_empty() && !m.grouping.is_empty();
    let int_part = if group {
        grouped(int_digits, &m)
    } else {
        int_digits.to_vec()
    };

    let mut number = Vec::new();
    if let Some(left_prec) = spec.left_prec {
        // The fill makes room for left_prec digits, separators included
        // (the separators are not put among the fill).
        let room = if group {
            grouped(&alloc::vec![b'0'; left_prec], &m).len()
        } else {
            left_prec
        };
        number.resize(room.saturating_sub(int_part.len()), spec.fill);
    }
    number.extend_from_slice(&int_part);
    if prec > 0 {
        number.extend_from_slice(m.radix);
        number.extend_from_slice(frac);
    }

    let (mut pre, mut post) = layout(&m, spec, negative);
    if spec.left_prec.is_some() {
        // Positive and negative values line up: what comes before and
        // after the number is padded to the longer of the two (the POSIX
        // examples pad both; glibc only before). An empty negative_sign
        // (the POSIX locale) counts as empty here, as os-test expects,
        // though "-" is written.
        let (pos_pre, pos_post) = layout(&m, spec, false);
        let (neg_pre, neg_post) = if m.negative_sign.is_empty() && !spec.parens {
            (pos_pre.clone(), pos_post.clone())
        } else {
            layout(&m, spec, true)
        };
        let pre_len = pos_pre.len().max(neg_pre.len());
        let post_len = pos_post.len().max(neg_post.len());
        let mut padded = alloc::vec![b' '; pre_len.saturating_sub(pre.len())];
        padded.extend_from_slice(&pre);
        pre = padded;
        post.resize(post_len.max(post.len()), b' ');
    }

    let len = pre.len() + number.len() + post.len();
    let pad = spec.width.saturating_sub(len);
    if !spec.left {
        out.resize(out.len() + pad, b' ');
    }
    out.extend_from_slice(&pre);
    out.extend_from_slice(&number);
    out.extend_from_slice(&post);
    if spec.left {
        out.resize(out.len() + pad, b' ');
    }
}

fn number(format: &[u8], i: &mut usize) -> Option<usize> {
    let start = *i;
    while format.get(*i).is_some_and(u8::is_ascii_digit) {
        *i += 1;
    }
    if *i == start {
        return None;
    }
    core::str::from_utf8(&format[start..*i]).ok()?.parse().ok()
}

unsafe fn vstrfmon(
    s: *mut c_char,
    maxsize: size_t,
    lc: &lconv,
    format: *const c_char,
    mut args: VaList,
) -> ssize_t {
    let format = unsafe { CStr::from_ptr(format) }.to_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < format.len() {
        let c = format[i];
        i += 1;
        if c != b'%' {
            out.push(c);
            continue;
        }
        if format.get(i) == Some(&b'%') {
            out.push(b'%');
            i += 1;
            continue;
        }
        let mut spec = Spec {
            fill: b' ',
            group: true,
            parens: false,
            symbol: true,
            left: false,
            width: 0,
            left_prec: None,
            right_prec: None,
            international: false,
        };
        let mut signed = false;
        loop {
            match format.get(i) {
                Some(b'=') => {
                    let Some(&f) = format.get(i + 1) else {
                        platform::ERRNO.set(EINVAL);
                        return -1;
                    };
                    spec.fill = f;
                    i += 2;
                    continue;
                }
                Some(b'^') => spec.group = false,
                Some(b'+') => signed = true,
                Some(b'(') => spec.parens = true,
                Some(b'!') => spec.symbol = false,
                Some(b'-') => spec.left = true,
                _ => break,
            }
            i += 1;
        }
        if signed && spec.parens {
            platform::ERRNO.set(EINVAL);
            return -1;
        }
        spec.width = number(format, &mut i).unwrap_or(0);
        if format.get(i) == Some(&b'#') {
            i += 1;
            spec.left_prec = number(format, &mut i);
            if spec.left_prec.is_none() {
                platform::ERRNO.set(EINVAL);
                return -1;
            }
        }
        if format.get(i) == Some(&b'.') {
            i += 1;
            spec.right_prec = Some(number(format, &mut i).unwrap_or(0));
        }
        spec.international = match format.get(i) {
            Some(b'i') => true,
            Some(b'n') => false,
            _ => {
                platform::ERRNO.set(EINVAL);
                return -1;
            }
        };
        i += 1;
        let value = unsafe { args.next_arg::<f64>() };
        convert(&mut out, &spec, value, lc);
    }

    if out.len() >= maxsize {
        platform::ERRNO.set(E2BIG);
        return -1;
    }
    let dest = unsafe { slice::from_raw_parts_mut(s.cast::<u8>(), out.len() + 1) };
    dest[..out.len()].copy_from_slice(&out);
    dest[out.len()] = 0;
    ssize_t::try_from(out.len()).unwrap_or(-1)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/strfmon.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfmon(
    s: *mut c_char,
    maxsize: size_t,
    format: *const c_char,
    args: ...
) -> ssize_t {
    let lc = unsafe { &*lconv_of(uselocale(core::ptr::null_mut())) };
    unsafe { vstrfmon(s, maxsize, lc, format, args) }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/strfmon.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strfmon_l(
    s: *mut c_char,
    maxsize: size_t,
    locale: locale_t,
    format: *const c_char,
    args: ...
) -> ssize_t {
    let locale = if locale.is_null() {
        LC_GLOBAL_LOCALE
    } else {
        locale
    };
    let lc = unsafe { &*lconv_of(locale) };
    unsafe { vstrfmon(s, maxsize, lc, format, args) }
}
