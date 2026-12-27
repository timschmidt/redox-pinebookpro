//! `uchar.h` implementation.
//!
//! See ISO C11 7.28. Multibyte characters are UTF-8, as for `wchar.h`.

use crate::{
    header::{
        errno::EILSEQ,
        wchar::{mbrtowc, mbstate_t, wcrtomb},
    },
    platform::{
        ERRNO,
        types::{c_char, c_uint, size_t, wchar_t},
    },
};
use core::ptr;

#[allow(non_camel_case_types)]
pub type char16_t = u16;
#[allow(non_camel_case_types)]
pub type char32_t = u32;

const ILSEQ: size_t = usize::MAX;
/// mbrtoc16: the second half of a surrogate pair, from the state.
const FROM_STATE: size_t = usize::MAX - 2;

/// The state a NULL `ps` stands for, one per function as C11 asks.
fn state(ps: *mut mbstate_t, internal: *mut mbstate_t) -> *mut c_uint {
    let ps = if ps.is_null() { internal } else { ps };
    ps.cast::<c_uint>()
}

/// See ISO C11 7.28.1.3.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrtoc32(
    pc32: *mut char32_t,
    s: *const c_char,
    n: size_t,
    ps: *mut mbstate_t,
) -> size_t {
    static mut INTERNAL: mbstate_t = mbstate_t::ZERO;
    let ps = if ps.is_null() { &raw mut INTERNAL } else { ps };
    let mut wc: wchar_t = 0;
    let r = unsafe { mbrtowc(&raw mut wc, s, n, ps) };
    if r <= n && !s.is_null() && !pc32.is_null() {
        unsafe { *pc32 = wc as char32_t };
    }
    r
}

/// See ISO C11 7.28.1.4.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn c32rtomb(s: *mut c_char, c32: char32_t, ps: *mut mbstate_t) -> size_t {
    static mut INTERNAL: mbstate_t = mbstate_t::ZERO;
    let ps = if ps.is_null() { &raw mut INTERNAL } else { ps };
    if c32 > 0x10FFFF || (0xD800..0xE000).contains(&c32) {
        ERRNO.set(EILSEQ);
        return ILSEQ;
    }
    unsafe { wcrtomb(s, c32 as wchar_t, ps) }
}

/// See ISO C11 7.28.1.1. A character outside the BMP gives its high
/// surrogate, and the next call its low one (returning (size_t)-3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mbrtoc16(
    pc16: *mut char16_t,
    s: *const c_char,
    n: size_t,
    ps: *mut mbstate_t,
) -> size_t {
    static mut INTERNAL: mbstate_t = mbstate_t::ZERO;
    let pending = state(ps, &raw mut INTERNAL);
    let (s, n) = if s.is_null() {
        (c"".as_ptr(), 1)
    } else {
        (s, n)
    };

    let low = unsafe { *pending };
    if low != 0 {
        unsafe { *pending = 0 };
        if !pc16.is_null() {
            unsafe { *pc16 = low as char16_t };
        }
        return FROM_STATE;
    }

    let mut c: char32_t = 0;
    let r = unsafe { mbrtoc32(&raw mut c, s, n, ptr::null_mut()) };
    if r > n {
        return r;
    }
    let unit = if c >= 0x10000 {
        let c = c - 0x10000;
        unsafe { *pending = 0xDC00 + (c & 0x3FF) };
        0xD800 + (c >> 10)
    } else {
        c
    };
    if !pc16.is_null() {
        unsafe { *pc16 = unit as char16_t };
    }
    r
}

/// See ISO C11 7.28.1.2. A high surrogate is kept in the state (0 bytes
/// written) until its low surrogate comes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn c16rtomb(s: *mut c_char, c16: char16_t, ps: *mut mbstate_t) -> size_t {
    static mut INTERNAL: mbstate_t = mbstate_t::ZERO;
    let pending = state(ps, &raw mut INTERNAL);
    if s.is_null() {
        // As c16rtomb(buf, 0, ps): back to the initial state.
        unsafe { *pending = 0 };
        return 1;
    }

    let high = unsafe { *pending };
    let c16 = c_uint::from(c16);
    let c32 = match (high, c16) {
        (0, 0xD800..=0xDBFF) => {
            unsafe { *pending = c16 };
            return 0;
        }
        (0xD800..=0xDBFF, 0xDC00..=0xDFFF) => {
            unsafe { *pending = 0 };
            0x10000 + ((high - 0xD800) << 10) + (c16 - 0xDC00)
        }
        (0, c) if !(0xDC00..=0xDFFF).contains(&c) => c,
        _ => {
            unsafe { *pending = 0 };
            ERRNO.set(EILSEQ);
            return ILSEQ;
        }
    };
    unsafe { c32rtomb(s, c32, ptr::null_mut()) }
}
