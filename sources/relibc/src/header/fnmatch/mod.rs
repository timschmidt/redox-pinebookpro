//! `fnmatch.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/fnmatch.h.html>.

use crate::{
    c_str::CStr,
    header::wctype::{iswctype, towlower, towupper, wctype},
    platform::types::{c_char, c_int},
};

mod matcher;

pub const FNM_NOMATCH: c_int = 1;

/// Disable backslash escaping.
pub const FNM_NOESCAPE: c_int = 1;
/// Backslash in the input string only matches backlash in pattern.
pub const FNM_PATHNAME: c_int = 2;
/// Leading period in input string only matches period in pattern.
pub const FNM_PERIOD: c_int = 4;
/// Compare input string and pattern in a case-insensitive manner.
pub const FNM_CASEFOLD: c_int = 8;
/// Equivalent to `FNM_CASEFOLD`.
pub const FNM_IGNORECASE: c_int = FNM_CASEFOLD;
// TODO: FNM_EXTMATCH (Non-POSIX)

fn class(name: &[u8], c: u32) -> Option<bool> {
    let mut buf = [0_u8; 33];
    buf.get_mut(..name.len())?.copy_from_slice(name);
    let desc = unsafe { wctype(buf.as_ptr().cast()) };
    (desc != 0).then(|| iswctype(c, desc) != 0)
}

const ENV: matcher::Env = matcher::Env {
    lower: |c| towlower(c),
    upper: |c| towupper(c),
    class,
};

const _: () = assert!(
    FNM_NOESCAPE == matcher::FNM_NOESCAPE
        && FNM_PATHNAME == matcher::FNM_PATHNAME
        && FNM_PERIOD == matcher::FNM_PERIOD
        && FNM_CASEFOLD == matcher::FNM_CASEFOLD
);

#[unsafe(no_mangle)]
#[linkage = "weak"] // often redefined in GNU programs
pub unsafe extern "C" fn fnmatch(
    pattern: *const c_char,
    input: *const c_char,
    flags: c_int,
) -> c_int {
    let pattern = unsafe { CStr::from_ptr(pattern) }.to_bytes();
    let input = unsafe { CStr::from_ptr(input) }.to_bytes();
    if matcher::fnmatch(pattern, input, flags, &ENV) {
        0
    } else {
        FNM_NOMATCH
    }
}
