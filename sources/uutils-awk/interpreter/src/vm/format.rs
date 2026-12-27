// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! `printf`/`sprintf` formatting, and number to string conversion through
//! `CONVFMT`/`OFMT`. Strings are handled as bytes (the C locale).

use std::cell::RefCell;

use super::types::Value;

#[derive(Debug)]
pub(crate) enum FormatError {
    NotEnoughArgs,
}

thread_local! {
    static CONVFMT: RefCell<Vec<u8>> = RefCell::new(b"%.6g".to_vec());
    static OFMT: RefCell<Vec<u8>> = RefCell::new(b"%.6g".to_vec());
}

pub(crate) fn set_convfmt(fmt: &[u8]) {
    CONVFMT.with_borrow_mut(|f| fmt.clone_into(f));
}

pub(crate) fn set_ofmt(fmt: &[u8]) {
    OFMT.with_borrow_mut(|f| fmt.clone_into(f));
}

/// Writes a non-integral number as a string, through `CONVFMT`.
pub(crate) fn write_convfmt(x: f64, out: &mut Vec<u8>) {
    CONVFMT.with_borrow(|fmt| write_num_with(fmt, x, out));
}

/// Writes a non-integral number for output, through `OFMT`.
pub(crate) fn write_ofmt(x: f64, out: &mut Vec<u8>) {
    OFMT.with_borrow(|fmt| write_num_with(fmt, x, out));
}

fn write_num_with(fmt: &[u8], x: f64, out: &mut Vec<u8>) {
    if !x.is_finite() {
        out.extend_from_slice(special(x));
    } else if fmt == b"%.6g" {
        let spec = Spec { prec: Some(6), ..Spec::default() };
        float_g(&spec, x, false, out);
    } else {
        let arg = [Value::new_num(x)];
        if sprintf(fmt, &arg, out).is_err() {
            float_g(&Spec { prec: Some(6), ..Spec::default() }, x, false, out);
        }
    }
}

/// `+inf`, `-inf`, `+nan` or `-nan`, as gawk writes them in every format.
pub(crate) const fn special(x: f64) -> &'static [u8] {
    match (x.is_nan(), x.is_sign_negative()) {
        (true, true) => b"-nan",
        (true, false) => b"+nan",
        (false, true) => b"-inf",
        (false, false) => b"+inf",
    }
}

#[derive(Default, Clone, Copy)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

/// Formats `args` by `fmt` into `out`.
pub(crate) fn sprintf(fmt: &[u8], args: &[Value], out: &mut Vec<u8>) -> Result<(), FormatError> {
    let mut next_arg = 0usize;
    let mut i = 0;
    while i < fmt.len() {
        let Some(pct) = memchr::memchr(b'%', &fmt[i..]) else {
            out.extend_from_slice(&fmt[i..]);
            break;
        };
        out.extend_from_slice(&fmt[i..i + pct]);
        let start = i + pct;
        i = start + 1;

        let mut spec = Spec::default();
        // `%N$`: argument N, a gawk extension.
        let mut positional = None;
        if let Some((n, len)) = digits(&fmt[i..])
            && fmt.get(i + len) == Some(&b'$')
            && n > 0
        {
            positional = Some(n - 1);
            i += len + 1;
        }
        let mut take_arg = |pos: Option<usize>| -> Result<&Value, FormatError> {
            let idx = pos.unwrap_or_else(|| {
                next_arg += 1;
                next_arg - 1
            });
            args.get(idx).ok_or(FormatError::NotEnoughArgs)
        };

        while let Some(&c) = fmt.get(i) {
            match c {
                b'-' => spec.left = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alt = true,
                b'0' => spec.zero = true,
                b'\'' => {}
                _ => break,
            }
            i += 1;
        }
        if fmt.get(i) == Some(&b'*') {
            i += 1;
            let w = take_arg(None)?.to_num();
            if w < 0.0 {
                spec.left = true;
            }
            spec.width = w.abs().min(1e9) as usize;
        } else if let Some((n, len)) = digits(&fmt[i..]) {
            spec.width = n;
            i += len;
        }
        if fmt.get(i) == Some(&b'.') {
            i += 1;
            if fmt.get(i) == Some(&b'*') {
                i += 1;
                let p = take_arg(None)?.to_num();
                spec.prec = (p >= 0.0).then(|| p.min(1e9) as usize);
            } else {
                let (n, len) = digits(&fmt[i..]).unwrap_or((0, 0));
                spec.prec = Some(n);
                i += len;
            }
        }
        while let Some(b'h' | b'l' | b'L') = fmt.get(i) {
            i += 1;
        }
        let Some(&conv) = fmt.get(i) else {
            out.extend_from_slice(&fmt[start..]);
            break;
        };
        i += 1;

        match conv {
            b'%' => out.push(b'%'),
            b'd' | b'i' => {
                let x = take_arg(positional)?.to_num();
                int_signed(&spec, x, out);
            }
            b'o' | b'x' | b'X' | b'u' => {
                let x = take_arg(positional)?.to_num();
                int_unsigned(&spec, x, conv, out);
            }
            b'c' => {
                let v = take_arg(positional)?;
                let byte = if v.is_numeric() {
                    v.to_num() as i64 as u8
                } else {
                    v.to_bytes().first().copied().unwrap_or(0)
                };
                pad(&spec, &[], &[byte], false, out);
            }
            b's' => {
                let v = take_arg(positional)?;
                let bytes = v.to_bytes();
                let s = match spec.prec {
                    Some(p) if p < bytes.len() => &bytes[..p],
                    _ => &bytes[..],
                };
                pad(&spec, &[], s, false, out);
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                let x = take_arg(positional)?.to_num();
                float(&spec, x, conv, out);
            }
            _ => out.extend_from_slice(&fmt[start..i]),
        }
    }
    Ok(())
}

fn digits(s: &[u8]) -> Option<(usize, usize)> {
    let len = s.iter().take_while(|c| c.is_ascii_digit()).count();
    if len == 0 {
        return None;
    }
    let n = s[..len].iter().fold(0usize, |n, &d| {
        n.saturating_mul(10).saturating_add((d - b'0') as usize)
    });
    Some((n, len))
}

/// Writes `prefix` (sign, `0x`) and `body` padded to the width; `zeros` pads
/// with zeros between them instead of spaces.
fn pad(spec: &Spec, prefix: &[u8], body: &[u8], zeros: bool, out: &mut Vec<u8>) {
    let len = prefix.len() + body.len();
    let fill = spec.width.saturating_sub(len);
    if spec.left {
        out.extend_from_slice(prefix);
        out.extend_from_slice(body);
        out.resize(out.len() + fill, b' ');
    } else if zeros {
        out.extend_from_slice(prefix);
        out.resize(out.len() + fill, b'0');
        out.extend_from_slice(body);
    } else {
        out.resize(out.len() + fill, b' ');
        out.extend_from_slice(prefix);
        out.extend_from_slice(body);
    }
}

const fn sign_prefix(spec: &Spec, negative: bool) -> &'static [u8] {
    if negative {
        b"-"
    } else if spec.plus {
        b"+"
    } else if spec.space {
        b" "
    } else {
        b""
    }
}

fn special_padded(spec: &Spec, x: f64, out: &mut Vec<u8>) {
    pad(spec, &[], special(x), false, out);
}

/// Applies an integer precision (minimum digit count).
fn int_body(spec: &Spec, digits: String) -> Vec<u8> {
    match spec.prec {
        Some(0) if digits == "0" => Vec::new(),
        Some(p) if p > digits.len() => {
            let mut v = vec![b'0'; p - digits.len()];
            v.extend_from_slice(digits.as_bytes());
            v
        }
        _ => digits.into_bytes(),
    }
}

fn int_signed(spec: &Spec, x: f64, out: &mut Vec<u8>) {
    if !x.is_finite() {
        return special_padded(spec, x, out);
    }
    let t = x.trunc();
    let negative = t < 0.0;
    let digits = if t.abs() < 9.2e18 {
        (t.abs() as i64).to_string()
    } else {
        format!("{:.0}", t.abs())
    };
    let body = int_body(spec, digits);
    let zeros = spec.zero && spec.prec.is_none();
    pad(spec, sign_prefix(spec, negative), &body, zeros, out);
}

fn int_unsigned(spec: &Spec, x: f64, conv: u8, out: &mut Vec<u8>) {
    if !x.is_finite() {
        return special_padded(spec, x, out);
    }
    let t = x.trunc();
    let n = if (-9.2e18..0.0).contains(&t) {
        (t as i64) as u64
    } else if (0.0..1.8446744073709552e19).contains(&t) {
        t as u64
    } else {
        // Out of range: gawk falls back to `%g`.
        let g = Spec { prec: None, ..*spec };
        return float(&g, x, b'g', out);
    };
    let digits = match conv {
        b'o' => format!("{n:o}"),
        b'x' => format!("{n:x}"),
        b'X' => format!("{n:X}"),
        _ => n.to_string(),
    };
    let mut body = int_body(spec, digits);
    let mut prefix: &[u8] = b"";
    if spec.alt {
        match conv {
            b'o' if body.first() != Some(&b'0') => body.insert(0, b'0'),
            b'x' if n != 0 => prefix = b"0x",
            b'X' if n != 0 => prefix = b"0X",
            _ => {}
        }
    }
    let zeros = spec.zero && spec.prec.is_none();
    pad(spec, prefix, &body, zeros, out);
}

fn float(spec: &Spec, x: f64, conv: u8, out: &mut Vec<u8>) {
    if !x.is_finite() {
        return special_padded(spec, x, out);
    }
    let mut body = Vec::new();
    let upper = conv.is_ascii_uppercase();
    match conv.to_ascii_lowercase() {
        b'f' => float_f(spec.prec.unwrap_or(6), spec.alt, x.abs(), &mut body),
        b'e' => float_e(spec.prec.unwrap_or(6), spec.alt, x.abs(), upper, &mut body),
        b'g' => float_g(spec, x.abs(), upper, &mut body),
        _ => float_a(spec.prec, x.abs(), upper, &mut body),
    }
    let prefix = sign_prefix(spec, x.is_sign_negative());
    pad(spec, prefix, &body, spec.zero, out);
}

fn float_f(prec: usize, alt: bool, x: f64, out: &mut Vec<u8>) {
    out.extend_from_slice(format!("{x:.prec$}").as_bytes());
    if alt && prec == 0 {
        out.push(b'.');
    }
}

/// `%e` of a non-negative `x`.
fn float_e(prec: usize, alt: bool, x: f64, upper: bool, out: &mut Vec<u8>) {
    let s = format!("{x:.prec$e}");
    let (mantissa, exp) = s.split_once('e').expect("`{:e}` always has an exponent");
    let exp: i32 = exp.parse().expect("`{:e}` exponent is an integer");
    out.extend_from_slice(mantissa.as_bytes());
    if alt && prec == 0 {
        out.push(b'.');
    }
    out.push(if upper { b'E' } else { b'e' });
    out.push(if exp < 0 { b'-' } else { b'+' });
    let e = exp.unsigned_abs();
    if e < 10 {
        out.push(b'0');
    }
    out.extend_from_slice(e.to_string().as_bytes());
}

/// `%g` of `x`; the sign is written only when called for a whole number
/// conversion (a negative `x`).
fn float_g(spec: &Spec, x: f64, upper: bool, out: &mut Vec<u8>) {
    if x.is_sign_negative() {
        out.push(b'-');
    }
    let x = x.abs();
    let p = match spec.prec {
        Some(0) => 1,
        Some(p) => p,
        None => 6,
    };
    let exp = if x == 0.0 {
        0
    } else {
        let s = format!("{:.*e}", p - 1, x);
        s.split_once('e').unwrap().1.parse::<i32>().unwrap()
    };
    let start = out.len();
    if (exp as i64) < p as i64 && exp >= -4 {
        float_f((p as i64 - 1 - exp as i64) as usize, spec.alt, x, out);
        if !spec.alt {
            strip_zeros(out, start, out.len());
        }
    } else {
        float_e(p - 1, spec.alt, x, upper, out);
        if !spec.alt {
            let e = out[start..]
                .iter()
                .rposition(|&c| c == b'e' || c == b'E')
                .unwrap()
                + start;
            let exp_part = out.split_off(e);
            strip_zeros(out, start, e);
            out.extend_from_slice(&exp_part);
        }
    }
}

/// Strips trailing fraction zeros (and a bare point) from `out[start..end]`,
/// which must end the buffer.
fn strip_zeros(out: &mut Vec<u8>, start: usize, end: usize) {
    debug_assert_eq!(end, out.len());
    if !out[start..end].contains(&b'.') {
        return;
    }
    while out.last() == Some(&b'0') {
        out.pop();
    }
    if out.last() == Some(&b'.') {
        out.pop();
    }
}

/// `%a`: hexadecimal floating point, as glibc writes it.
fn float_a(prec: Option<usize>, x: f64, upper: bool, out: &mut Vec<u8>) {
    let bits = x.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let mut mant = bits & ((1u64 << 52) - 1);
    let (mut lead, exp) = match (raw_exp, mant) {
        (0, 0) => (0u64, 0),
        (0, _) => (0, -1022),
        _ => (1, raw_exp - 1023),
    };
    let mut ndigits = 13usize;
    if let Some(p) = prec
        && p < 13
    {
        let shift = (13 - p) * 4;
        let full = (lead << 52) | mant;
        let half = 1u64 << (shift - 1);
        let rem = full & ((1u64 << shift) - 1);
        let mut kept = full >> shift;
        if rem > half || (rem == half && kept & 1 == 1) {
            kept += 1;
        }
        let full = kept << shift;
        lead = full >> 52;
        mant = full & ((1u64 << 52) - 1);
        ndigits = p;
    }
    let mut hex = format!("{mant:013x}");
    hex.truncate(ndigits);
    if prec.is_none() {
        while hex.ends_with('0') {
            hex.pop();
        }
    } else if let Some(p) = prec {
        while hex.len() < p {
            hex.push('0');
        }
    }
    let mut s = format!("0x{lead}");
    if !hex.is_empty() {
        s.push('.');
        s.push_str(&hex);
    }
    s.push_str(&format!(
        "p{}{}",
        if exp < 0 { '-' } else { '+' },
        exp.unsigned_abs()
    ));
    if upper {
        s = s.to_ascii_uppercase();
    }
    out.extend_from_slice(s.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(fmt: &str, args: &[Value]) -> String {
        let mut out = Vec::new();
        sprintf(fmt.as_bytes(), args, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }
    fn n(x: f64) -> Value<'static> {
        Value::new_num(x)
    }
    fn s(x: &'static str) -> Value<'static> {
        Value::new_str(x.as_bytes())
    }

    // Expected strings below are LC_ALL=C gawk 5.3.2 output.
    #[test]
    fn integers() {
        let a = [3.9, -3.9, 42., 42., 42., 42., 42., 7., 7., 7.].map(n);
        assert_eq!(
            f(
                "[%d][%i][%5d][%-5d][%05d][%+d][% d][%.3d][%5.3d][%-05d]",
                &a
            ),
            "[3][-3][   42][42   ][00042][+42][ 42][007][  007][7    ]"
        );
        let a = [8., 8., 255., 255., 255., 255., 42., -1.].map(n);
        assert_eq!(
            f("[%o][%#o][%x][%#x][%X][%#X][%u][%u]", &a),
            "[10][010][ff][0xff][FF][0XFF][42][18446744073709551615]"
        );
        let a = [
            2f64.powi(64),
            2f64.powi(64),
            -(2f64.powi(63)) - 4096.,
            5.,
            8.,
            0.,
        ]
        .map(n);
        assert_eq!(
            f("[%u][%x][%d][%.3x][%#.3o][%#x]", &a),
            "[1.84467e+19][1.84467e+19][-9223372036854779904][005][010][0]"
        );
        let a = [2f64.powi(53) + 1., 2f64.powi(60), -8.].map(n);
        assert_eq!(
            f("[%d][%x][%o]", &a),
            "[9007199254740992][1000000000000000][1777777777777777777770]"
        );
    }

    #[test]
    fn floats() {
        let a = [
            3.14159, 3.14159, 3.14159, 3.14159, -3.14159, 2., 3., 2.5, 3.5,
        ]
        .map(n);
        assert_eq!(
            f(
                "[%f][%.2f][%10.3f][%-10.1f][%010.2f][%+.1f][%#.0f][%.0f][%.0f]",
                &a
            ),
            "[3.141590][3.14][     3.142][3.1       ][-000003.14][+2.0][3.][2][4]"
        );
        let a = [12345.678, 0.000123, 1e100, -1.5, 5., 5.].map(n);
        assert_eq!(
            f("[%e][%.2e][%E][%12.3e][%.0e][%#.0e]", &a),
            "[1.234568e+04][1.23e-04][1.000000E+100][  -1.500e+00][5e+00][5.e+00]"
        );
        let a = [
            100000., 1000000., 0.0001, 0.00001, 123.456, 1e-10, 3.14159, 1., 0., 1e15, 123.,
        ]
        .map(n);
        assert_eq!(
            f("[%g][%g][%g][%g][%g][%G][%.3g][%#g][%g][%g][%.0g]", &a),
            "[100000][1e+06][0.0001][1e-05][123.456][1E-10][3.14][1.00000][0][1e+15][1e+02]"
        );
        assert_eq!(
            f("[%f][%g][%d][%e]", &[n(-0.0), n(-0.0), n(-0.0), n(-0.0)]),
            "[-0.000000][-0][0][-0.000000e+00]"
        );
        assert_eq!(f("[%05.1f]", &[n(-2.5)]), "[-02.5]");
    }

    #[test]
    fn specials() {
        let inf = f64::INFINITY;
        assert_eq!(
            f("[%d][%f][%e][%x]", &[n(inf), n(-inf), n(inf), n(-inf)]),
            "[+inf][-inf][+inf][-inf]"
        );
    }

    #[test]
    fn hex_floats() {
        let a = [1. / 3., 255., 0., 1e-320, 1.].map(n);
        assert_eq!(
            f("[%.3a][%A][%a][%a][%a]", &a),
            "[0x1.555p-2][0X1.FEP+7][0x0p+0][0x0.00000000007e8p-1022][0x1p+0]"
        );
    }

    #[test]
    fn strings_and_chars() {
        let a = [s("abc"), s("abc"), s("abc"), s("abc"), s("abc")];
        assert_eq!(
            f("[%s][%10s][%-10s][%.2s][%5.1s]", &a),
            "[abc][       abc][abc       ][ab][    a]"
        );
        assert_eq!(
            f("[%c][%c][%5c]", &[n(65.), s("hello"), s("x")]),
            "[A][h][    x]"
        );
        assert_eq!(f("[%c][%c]", &[s(""), n(256.)]), "[\0][\0]");
        assert_eq!(f("[%05s][%05c]", &[s("ab"), s("x")]), "[   ab][    x]");
    }

    #[test]
    fn stars_positional_and_literals() {
        let a = [
            n(5.),
            n(1.),
            n(4.),
            n(2.),
            n(2.),
            n(3.14159),
            n(6.),
            n(2.),
            s("abcdef"),
        ];
        assert_eq!(
            f("[%*d][%-*d][%.*f][%*.*s]", &a),
            "[    1][2   ][3.14][    ab]"
        );
        assert_eq!(f("%1$s %2$s %1$s", &[s("a"), s("b")]), "a b a");
        assert_eq!(f("[%%][%5%][%z][%]", &[]), "[%][%][%z][%]");
        assert!(sprintf(b"%s %s", &[s("x")], &mut Vec::new()).is_err());
    }
}
