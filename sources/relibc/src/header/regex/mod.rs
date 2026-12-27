//! `regex.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/regex.h.html>.

use crate::{
    c_str::CStr,
    header::wctype::{iswctype, towlower, towupper, wctype},
    platform::types::{c_char, c_int, c_void, size_t, ssize_t},
};
use alloc::boxed::Box;
use core::ptr;

mod engine;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/regex.h.html>.
pub type regoff_t = ssize_t;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/regex.h.html>.
#[repr(C)]
pub struct regex_t {
    // Points to an engine::Regex
    ptr: *mut c_void,
    cflags: c_int,
    re_nsub: size_t,
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/regex.h.html>.
#[repr(C)]
pub struct regmatch_t {
    rm_so: regoff_t,
    rm_eo: regoff_t,
}

pub const REG_EXTENDED: c_int = 1;
pub const REG_ICASE: c_int = 2;
pub const REG_NOSUB: c_int = 4;
pub const REG_NEWLINE: c_int = 8;
pub const REG_NOTBOL: c_int = 16;
pub const REG_NOTEOL: c_int = 32;
pub const REG_MINIMAL: c_int = 64;

pub const REG_NOMATCH: c_int = 1;
pub const REG_BADPAT: c_int = 2;
pub const REG_ECOLLATE: c_int = 3;
pub const REG_ECTYPE: c_int = 4;
pub const REG_EESCAPE: c_int = 5;
pub const REG_ESUBREG: c_int = 6;
pub const REG_EBRACK: c_int = 7;
pub const REG_ENOSYS: c_int = 8;
pub const REG_EPAREN: c_int = 9;
pub const REG_EBRACE: c_int = 10;
pub const REG_BADBR: c_int = 11;
pub const REG_ERANGE: c_int = 12;
pub const REG_ESPACE: c_int = 13;
pub const REG_BADRPT: c_int = 14;

fn class(name: &[u8]) -> Option<usize> {
    let mut buf = [0_u8; 33];
    buf.get_mut(..name.len())?.copy_from_slice(name);
    let desc = unsafe { wctype(buf.as_ptr().cast()) };
    (desc != 0).then_some(desc as usize)
}

const ENV: engine::Env = engine::Env {
    lower: |c| towlower(c),
    upper: |c| towupper(c),
    class,
    in_class: |c, k| iswctype(c, k as _) != 0,
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/regcomp.html>.
#[unsafe(no_mangle)]
#[linkage = "weak"] // redefined in GIT
pub unsafe extern "C" fn regcomp(out: *mut regex_t, pat: *const c_char, cflags: c_int) -> c_int {
    let pat = unsafe { CStr::from_ptr(pat) }.to_bytes();
    let flags = engine::Flags {
        extended: cflags & REG_EXTENDED != 0,
        icase: cflags & REG_ICASE != 0,
        newline: cflags & REG_NEWLINE != 0,
    };
    match engine::compile(pat, flags, &ENV) {
        Ok(re) => {
            let re_nsub = re.nsub;
            unsafe {
                *out = regex_t {
                    ptr: Box::into_raw(Box::new(re)).cast::<c_void>(),
                    cflags,
                    re_nsub,
                }
            };
            0
        }
        Err(e) => {
            // Leave nothing for a stray regfree() to free.
            unsafe {
                *out = regex_t {
                    ptr: ptr::null_mut(),
                    cflags,
                    re_nsub: 0,
                }
            };
            use engine::Error::*;
            match e {
                Collate => REG_ECOLLATE,
                CType => REG_ECTYPE,
                Escape => REG_EESCAPE,
                SubReg => REG_ESUBREG,
                Brack => REG_EBRACK,
                Paren => REG_EPAREN,
                Brace => REG_EBRACE,
                BadBr => REG_BADBR,
                Range => REG_ERANGE,
                Space => REG_ESPACE,
                BadRpt => REG_BADRPT,
            }
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/regfree.html>.
#[unsafe(no_mangle)]
#[linkage = "weak"] // redefined in GIT
pub unsafe extern "C" fn regfree(regex: *mut regex_t) {
    let regex = unsafe { &mut *regex };
    if !regex.ptr.is_null() {
        drop(unsafe { Box::from_raw(regex.ptr.cast::<engine::Regex>()) });
        regex.ptr = ptr::null_mut();
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/regexec.html>.
#[unsafe(no_mangle)]
#[linkage = "weak"] // redefined in GIT
pub unsafe extern "C" fn regexec(
    regex: *const regex_t,
    input: *const c_char,
    nmatch: size_t,
    pmatch: *mut regmatch_t,
    eflags: c_int,
) -> c_int {
    let regex = unsafe { &*regex };
    if regex.ptr.is_null() {
        return REG_BADPAT;
    }
    let re = unsafe { &*regex.ptr.cast::<engine::Regex>() };
    let input = unsafe { CStr::from_ptr(input) }.to_bytes();

    // With REG_NOSUB, nmatch and pmatch are ignored.
    let nmatch = if regex.cflags & REG_NOSUB != 0 || pmatch.is_null() {
        0
    } else {
        nmatch
    };
    let Some(found) = re.exec(
        input,
        eflags & REG_NOTBOL != 0,
        eflags & REG_NOTEOL != 0,
        nmatch > 1,
    ) else {
        return REG_NOMATCH;
    };
    for i in 0..nmatch {
        let (so, eo) = match found.get(i) {
            Some(&Some((so, eo))) => (so as regoff_t, eo as regoff_t),
            _ => (-1, -1),
        };
        unsafe {
            *pmatch.add(i) = regmatch_t {
                rm_so: so,
                rm_eo: eo,
            }
        };
    }
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/regerror.html>.
#[unsafe(no_mangle)]
#[linkage = "weak"] // redefined in GIT
pub unsafe extern "C" fn regerror(
    code: c_int,
    _regex: *const regex_t,
    out: *mut c_char,
    max: size_t,
) -> size_t {
    let msg: &[u8] = match code {
        0 => b"Success",
        REG_NOMATCH => b"No match",
        REG_BADPAT => b"Invalid regular expression",
        REG_ECOLLATE => b"Invalid collating element",
        REG_ECTYPE => b"Invalid character class name",
        REG_EESCAPE => b"Trailing backslash",
        REG_ESUBREG => b"Invalid back reference",
        REG_EBRACK => b"Unmatched [ or [^",
        REG_ENOSYS => b"Unsupported operation",
        REG_EPAREN => b"Unmatched ( or \\(",
        REG_EBRACE => b"Unmatched \\{",
        REG_BADBR => b"Invalid content of \\{\\}",
        REG_ERANGE => b"Invalid range end",
        REG_ESPACE => b"Memory exhausted",
        REG_BADRPT => b"Invalid preceding regular expression",
        _ => b"Unknown error",
    };
    if max > 0 && !out.is_null() {
        let n = msg.len().min(max - 1);
        unsafe {
            ptr::copy_nonoverlapping(msg.as_ptr(), out.cast::<u8>(), n);
            *out.add(n) = 0;
        }
    }
    msg.len() + 1
}
