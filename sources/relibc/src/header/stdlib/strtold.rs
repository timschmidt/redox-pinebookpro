//! Correctly rounded string to long double conversion, for strtold (in C,
//! which has the long double type): the result is computed here as an
//! integer mantissa and a binary exponent, already rounded to long double
//! (LDBL_MANT_DIG bits, subnormals included), so that putting it together
//! with ldexpl is exact.

use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::platform::types::{c_char, c_int};

/// A non-negative integer, little-endian 32-bit limbs, no high zero limbs.
#[derive(Clone)]
struct Big(Vec<u32>);

impl Big {
    fn zero() -> Self {
        Big(Vec::new())
    }
    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }
    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }
    fn mul_add(&mut self, m: u32, a: u32) {
        let mut carry = u64::from(a);
        for limb in &mut self.0 {
            let v = u64::from(*limb) * u64::from(m) + carry;
            *limb = v as u32;
            carry = v >> 32;
        }
        if carry != 0 {
            self.0.push(carry as u32);
        }
    }
    fn bits(&self) -> u64 {
        match self.0.last() {
            None => 0,
            Some(&top) => (self.0.len() as u64 - 1) * 32 + u64::from(32 - top.leading_zeros()),
        }
    }
    fn bit(&self, i: u64) -> bool {
        let limb = (i / 32) as usize;
        limb < self.0.len() && self.0[limb] >> (i % 32) & 1 != 0
    }
    /// Any bit below bit `i` set.
    fn any_below(&self, i: u64) -> bool {
        let limb = (i / 32) as usize;
        let rest = (i % 32) as u32;
        self.0.iter().take(limb.min(self.0.len())).any(|&l| l != 0)
            || (limb < self.0.len() && rest > 0 && self.0[limb] & ((1 << rest) - 1) != 0)
    }
    fn shl(&self, n: u64) -> Big {
        let limbs = (n / 32) as usize;
        let bits = (n % 32) as u32;
        let mut out = alloc::vec![0; limbs];
        let mut carry = 0_u32;
        for &l in &self.0 {
            if bits == 0 {
                out.push(l);
            } else {
                out.push(l << bits | carry);
                carry = l >> (32 - bits);
            }
        }
        if carry != 0 {
            out.push(carry);
        }
        let mut b = Big(out);
        b.trim();
        b
    }
    fn cmp(&self, other: &Big) -> Ordering {
        self.0
            .len()
            .cmp(&other.0.len())
            .then_with(|| self.0.iter().rev().cmp(other.0.iter().rev()))
    }
    fn sub(&mut self, other: &Big) {
        let mut borrow = 0_i64;
        for i in 0..self.0.len() {
            let o = i64::from(other.0.get(i).copied().unwrap_or(0));
            let mut v = i64::from(self.0[i]) - o - borrow;
            borrow = 0;
            if v < 0 {
                v += 1 << 32;
                borrow = 1;
            }
            self.0[i] = v as u32;
        }
        self.trim();
    }
    /// `count` bits (at most 128) from bit `lo` up, as an integer.
    fn extract(&self, lo: u64, count: u64) -> u128 {
        let mut v = 0_u128;
        for i in (0..count).rev() {
            v = v << 1 | u128::from(self.bit(lo + i));
        }
        v
    }
}

/// `value = mantissa * 2^exp`, the mantissa below 2^113.
#[repr(C)]
pub struct LdParts {
    pub hi: u64,
    pub lo: u64,
    pub exp: c_int,
    pub neg: c_int,
    pub erange: c_int,
}

const FINITE: c_int = 0;
const INFINITE: c_int = 1;
const NAN: c_int = 2;

/// Round `x * 2^e` (plus a little more than nothing if `sticky`) to
/// `mant` bits, exponents down to `min_exp - mant` (subnormals).
fn round(x: &Big, e: i64, sticky: bool, mant: i64, min_exp: i64, max_exp: i64, out: &mut LdParts) -> c_int {
    if x.is_zero() {
        out.erange = c_int::from(sticky);
        return FINITE;
    }
    let lead = x.bits() as i64 - 1 + e;
    let lowest = (lead - mant + 1).max(min_exp - mant);
    // Bits below `lowest` are rounded off.
    let cut = lowest - e; // index in x of the lowest kept bit
    let (mut m, inexact) = if cut <= 0 {
        (x.extract(0, x.bits()) << (-cut) as u32, sticky)
    } else {
        let cut = cut as u64;
        let kept = x.bits().saturating_sub(cut);
        let mut m = x.extract(cut, kept);
        let half = x.bit(cut - 1);
        let below = x.any_below(cut - 1) || sticky;
        if half && (below || m & 1 == 1) {
            m += 1;
        }
        (m, half || below)
    };
    let mut exp = lowest;
    if m >> mant != 0 {
        // Rounding carried into a new bit.
        m >>= 1;
        exp += 1;
    }
    // The exponent of the leading bit: at most max_exp - 1.
    if m != 0 && exp + (127 - i64::from(m.leading_zeros())) > max_exp - 1 {
        out.erange = 1;
        return INFINITE;
    }
    // Subnormal (or rounded to zero): inexact is an underflow.
    if m == 0 || (m >> (mant - 1) == 0 && inexact) {
        out.erange = 1;
    }
    out.hi = (m >> 64) as u64;
    out.lo = m as u64;
    out.exp = exp as c_int;
    FINITE
}

fn lower(c: u8) -> u8 {
    c.to_ascii_lowercase()
}

/// Parse a number as strtod does; see the module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn relibc_strtold_parts(
    nptr: *const c_char,
    endptr: *mut *mut c_char,
    mant_dig: c_int,
    min_exp: c_int,
    max_exp: c_int,
    out: *mut LdParts,
) -> c_int {
    let s = unsafe { crate::c_str::CStr::from_ptr(nptr) }.to_bytes();
    let out = unsafe { &mut *out };
    *out = LdParts { hi: 0, lo: 0, exp: 0, neg: 0, erange: 0 };
    let (mant, min_exp, max_exp) = (i64::from(mant_dig), i64::from(min_exp), i64::from(max_exp));
    let set_end = |n: usize| {
        if !endptr.is_null() {
            unsafe { *endptr = nptr.add(n).cast_mut() };
        }
    };
    let at = |i: usize| s.get(i).copied().unwrap_or(0);

    let mut i = 0;
    while matches!(at(i), b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r') {
        i += 1;
    }
    if at(i) == b'-' || at(i) == b'+' {
        out.neg = c_int::from(at(i) == b'-');
        i += 1;
    }
    let word = |i: usize, w: &[u8]| w.iter().enumerate().all(|(k, &c)| lower(at(i + k)) == c);
    if word(i, b"inf") {
        set_end(if word(i, b"infinity") { i + 8 } else { i + 3 });
        return INFINITE;
    }
    if word(i, b"nan") {
        let mut j = i + 3;
        if at(j) == b'(' {
            let mut k = j + 1;
            while at(k).is_ascii_alphanumeric() || at(k) == b'_' {
                k += 1;
            }
            if at(k) == b')' {
                j = k + 1;
            }
        }
        set_end(j);
        return NAN;
    }

    let hex = at(i) == b'0'
        && lower(at(i + 1)) == b'x'
        && (at(i + 2).is_ascii_hexdigit() || (at(i + 2) == b'.' && at(i + 3).is_ascii_hexdigit()));
    if hex {
        i += 2;
    }
    let digit = |c: u8| -> Option<u32> {
        if hex { (c as char).to_digit(16) } else { (c as char).to_digit(10) }
    };

    // Digits, with the exponent of the last one kept; digits past what
    // could matter only make it inexact.
    const MAX_DIGITS: usize = 1000;
    let mut m = Big::zero();
    let mut ndigits = 0; // significant digits kept
    let mut scale: i64 = 0; // digits kept after the point (negative: dropped before)
    let mut dropped_nonzero = false;
    let mut any = false;
    let mut point = false;
    loop {
        let c = at(i);
        if c == b'.' && !point {
            point = true;
            i += 1;
            continue;
        }
        let Some(d) = digit(c) else { break };
        any = true;
        i += 1;
        if ndigits < MAX_DIGITS {
            if d != 0 || ndigits > 0 {
                m.mul_add(if hex { 16 } else { 10 }, d);
                ndigits += 1;
            }
            if point {
                scale += 1;
            }
        } else {
            dropped_nonzero |= d != 0;
            if !point {
                scale -= 1;
            }
        }
    }
    if !any {
        set_end(0);
        return FINITE;
    }
    // The exponent part, if well formed.
    let mut exp10: i64 = 0;
    let e_char = if hex { b'p' } else { b'e' };
    if lower(at(i)) == e_char {
        let mut j = i + 1;
        let neg = at(j) == b'-';
        if at(j) == b'-' || at(j) == b'+' {
            j += 1;
        }
        if at(j).is_ascii_digit() {
            while at(j).is_ascii_digit() {
                exp10 = (exp10 * 10 + i64::from(at(j) - b'0')).min(1 << 40);
                j += 1;
            }
            if neg {
                exp10 = -exp10;
            }
            i = j;
        }
    }
    set_end(i);
    if m.is_zero() {
        return FINITE;
    }

    if hex {
        // value = m * 16^-scale * 2^exp
        let e = exp10 - 4 * scale;
        return round(&m, e, dropped_nonzero, mant, min_exp, max_exp, out);
    }

    // value = m * 10^e10
    let e10 = exp10 - scale;
    let magnitude = e10 + ndigits as i64; // value is below 10^magnitude
    if magnitude > 5000 {
        out.erange = 1;
        return INFINITE;
    }
    if magnitude < -5100 {
        out.erange = 1;
        return FINITE;
    }
    if e10 >= 0 {
        for _ in 0..e10 {
            m.mul_add(10, 0);
        }
        return round(&m, 0, dropped_nonzero, mant, min_exp, max_exp, out);
    }
    // m / 10^-e10, with enough quotient bits to round.
    let mut d = Big(alloc::vec![1]);
    for _ in 0..-e10 {
        d.mul_add(10, 0);
    }
    let shift = (d.bits() as i64 - m.bits() as i64 + mant + 3).max(0) as u64;
    let mut r = m.shl(shift);
    let mut q = Big::zero();
    let qbits = (r.bits() as i64 - d.bits() as i64 + 1).max(0) as u64;
    q.0 = alloc::vec![0; (qbits / 32 + 1) as usize];
    for b in (0..qbits).rev() {
        let t = d.shl(b);
        if r.cmp(&t) != Ordering::Less {
            r.sub(&t);
            q.0[(b / 32) as usize] |= 1 << (b % 32);
        }
    }
    q.trim();
    round(&q, -(shift as i64), dropped_nonzero || !r.is_zero(), mant, min_exp, max_exp, out)
}
