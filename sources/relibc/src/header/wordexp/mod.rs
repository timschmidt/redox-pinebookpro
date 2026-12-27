//! `wordexp.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/wordexp.h.html>.
//!
//! The words are checked here (characters that have no place in a word,
//! command substitution under WRDE_NOCMD, unset variables under
//! WRDE_UNDEF), then expanded by the shell, `/bin/sh -c`, which prints the
//! fields: tilde, parameter and arithmetic expansion, command substitution,
//! field splitting, pathname expansion and quote removal are as the shell
//! does them.

use alloc::vec::Vec;
use core::{mem, ptr, slice};

use crate::{
    c_str::CStr,
    header::{
        stdio::{fread, pclose, popen},
        stdlib::{self, free, malloc, realloc},
    },
    platform::types::{c_char, c_int, c_void, size_t},
};

/// Reserve `we_offs` null pointers at the start of `we_wordv`.
pub const WRDE_DOOFFS: c_int = 1 << 0;
/// Append the words to those of an earlier call.
pub const WRDE_APPEND: c_int = 1 << 1;
/// Fail on command substitution.
pub const WRDE_NOCMD: c_int = 1 << 2;
/// The `wordexp_t` holds the words of an earlier call, to be freed.
pub const WRDE_REUSE: c_int = 1 << 3;
/// Do not hide the shell's error messages.
pub const WRDE_SHOWERR: c_int = 1 << 4;
/// Fail on an unset variable.
pub const WRDE_UNDEF: c_int = 1 << 5;

/// Out of memory.
pub const WRDE_NOSPACE: c_int = 1;
/// A character such as `|` or `;` where it has no place.
pub const WRDE_BADCHAR: c_int = 2;
/// An unset variable, under WRDE_UNDEF.
pub const WRDE_BADVAL: c_int = 3;
/// Command substitution, under WRDE_NOCMD.
pub const WRDE_CMDSUB: c_int = 4;
/// A syntax error, such as an unclosed quote.
pub const WRDE_SYNTAX: c_int = 5;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/wordexp.h.html>.
#[repr(C)]
pub struct wordexp_t {
    pub we_wordc: size_t,
    pub we_wordv: *mut *mut c_char,
    pub we_offs: size_t,
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn unset(name: &[u8]) -> bool {
    let mut c_name = Vec::with_capacity(name.len() + 1);
    c_name.extend_from_slice(name);
    c_name.push(0);
    unsafe { stdlib::getenv(c_name.as_ptr().cast()) }.is_null()
}

/// The index after the end of a quoted or substituted part of `s` that
/// starts at `i` (inside a command substitution, where only its end
/// matters).
fn skip_quoted(s: &[u8], mut i: usize, close: u8) -> usize {
    while i < s.len() {
        match s[i] {
            b'\\' if close != b'\'' => i += 2,
            c if c == close => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Checks the words before the shell sees them.
fn check(s: &[u8], flags: c_int) -> Result<(), c_int> {
    let mut i = 0;
    let mut double = false;
    // Depth of ${...}.
    let mut braces = 0_usize;
    while i < s.len() {
        let c = s[i];
        match c {
            b'\\' => {
                i += 2;
                continue;
            }
            b'\'' if !double => {
                i = skip_quoted(s, i + 1, b'\'');
                continue;
            }
            b'"' => double = !double,
            b'`' => {
                if flags & WRDE_NOCMD != 0 {
                    return Err(WRDE_CMDSUB);
                }
                i = skip_quoted(s, i + 1, b'`');
                continue;
            }
            b'$' => match s.get(i + 1) {
                Some(b'(') => {
                    let arithmetic = s.get(i + 2) == Some(&b'(');
                    if !arithmetic && flags & WRDE_NOCMD != 0 {
                        return Err(WRDE_CMDSUB);
                    }
                    // To the matching parenthesis; what is inside is the
                    // shell's to judge.
                    let mut depth = 0;
                    i += 1;
                    while i < s.len() {
                        match s[i] {
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            b'\\' => i += 1,
                            q @ (b'\'' | b'"' | b'`') => {
                                i = skip_quoted(s, i + 1, q);
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                Some(b'{') => {
                    let name_len = s[i + 2..].iter().take_while(|&&b| is_name(b)).count();
                    let name = &s[i + 2..i + 2 + name_len];
                    // ${NAME} alone; ${NAME:-word} and the like may name
                    // unset variables.
                    if flags & WRDE_UNDEF != 0
                        && s.get(i + 2 + name_len) == Some(&b'}')
                        && name.first().copied().is_some_and(is_name_start)
                        && unset(name)
                    {
                        return Err(WRDE_BADVAL);
                    }
                    braces += 1;
                    i += 2;
                    continue;
                }
                Some(&b) if is_name_start(b) => {
                    let name_len = s[i + 1..].iter().take_while(|&&b| is_name(b)).count();
                    if flags & WRDE_UNDEF != 0 && unset(&s[i + 1..i + 1 + name_len]) {
                        return Err(WRDE_BADVAL);
                    }
                    i += 1 + name_len;
                    continue;
                }
                _ => {}
            },
            b'}' if braces > 0 => braces -= 1,
            b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')' | b'{' | b'}' | b'\n'
                if !double && braces == 0 =>
            {
                return Err(WRDE_BADCHAR);
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

/// The fields the shell makes of `words`.
fn expand(words: &[u8], flags: c_int) -> Result<Vec<Vec<u8>>, c_int> {
    let mut script = Vec::with_capacity(words.len() + 128);
    if flags & WRDE_SHOWERR == 0 {
        script.extend_from_slice(b"exec 2>/dev/null; ");
    }
    if flags & WRDE_UNDEF != 0 {
        script.extend_from_slice(b"set -u; ");
    }
    // eval "set -- "'WORDS', the words single-quoted for the outer shell.
    script.extend_from_slice(b"eval \"set -- \"'");
    for &b in words {
        if b == b'\'' {
            script.extend_from_slice(b"'\\''");
        } else {
            script.push(b);
        }
    }
    script.extend_from_slice(b"' || exit 97; printf '%d\\0' $#; printf '%s\\0' \"$@\"");
    script.push(0);

    let pipe = unsafe { popen(script.as_ptr().cast(), c"re".as_ptr()) };
    if pipe.is_null() {
        return Err(WRDE_NOSPACE);
    }
    let mut output = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        let n = unsafe { fread(buf.as_mut_ptr().cast(), 1, buf.len(), pipe) };
        if n == 0 {
            break;
        }
        output.extend_from_slice(&buf[..n]);
    }
    let status = unsafe { pclose(pipe) };
    // WIFEXITED and WEXITSTATUS, which are C macros.
    if status == -1 || status & 0x7f != 0 {
        return Err(WRDE_SYNTAX);
    }
    match (status >> 8) & 0xff {
        0 => {}
        // The shell's exit for an unset variable under set -u.
        127 if flags & WRDE_UNDEF != 0 => return Err(WRDE_BADVAL),
        _ => return Err(WRDE_SYNTAX),
    }

    let mut parts = output.split(|&b| b == 0);
    let count: usize = parts
        .next()
        .and_then(|c| core::str::from_utf8(c).ok())
        .and_then(|c| c.parse().ok())
        .ok_or(WRDE_SYNTAX)?;
    let fields: Vec<Vec<u8>> = parts.take(count).map(<[u8]>::to_vec).collect();
    if fields.len() != count {
        return Err(WRDE_SYNTAX);
    }
    Ok(fields)
}

/// A malloc'd copy of `field`, NUL-terminated.
fn c_copy(field: &[u8]) -> Option<*mut c_char> {
    let p = unsafe { malloc(field.len() + 1) }.cast::<u8>();
    if p.is_null() {
        return None;
    }
    unsafe {
        ptr::copy_nonoverlapping(field.as_ptr(), p, field.len());
        *p.add(field.len()) = 0;
    }
    Some(p.cast())
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/wordexp.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wordexp(
    words: *const c_char,
    pwordexp: *mut wordexp_t,
    flags: c_int,
) -> c_int {
    let we = unsafe { &mut *pwordexp };
    if flags & WRDE_REUSE != 0 && flags & WRDE_APPEND == 0 {
        unsafe { wordfree(we) };
    }
    if flags & WRDE_APPEND == 0 {
        we.we_wordc = 0;
        we.we_wordv = ptr::null_mut();
        if flags & WRDE_DOOFFS == 0 {
            we.we_offs = 0;
        }
    }
    let words = unsafe { CStr::from_ptr(words) }.to_bytes();
    if let Err(e) = check(words, flags) {
        return e;
    }
    let fields = match expand(words, flags) {
        Ok(fields) => fields,
        Err(e) => return e,
    };

    let offs = if flags & WRDE_DOOFFS != 0 { we.we_offs } else { 0 };
    let old = if we.we_wordv.is_null() { 0 } else { we.we_wordc };
    let total = offs + old + fields.len() + 1;
    let Some(bytes) = total.checked_mul(mem::size_of::<*mut c_char>()) else {
        return WRDE_NOSPACE;
    };
    let fresh = we.we_wordv.is_null();
    let wordv = unsafe { realloc(we.we_wordv.cast(), bytes) }.cast::<*mut c_char>();
    if wordv.is_null() {
        return WRDE_NOSPACE;
    }
    let slots = unsafe { slice::from_raw_parts_mut(wordv, total) };
    if fresh {
        slots[..offs].fill(ptr::null_mut());
    }
    let mut n = old;
    for field in &fields {
        let Some(copy) = c_copy(field) else {
            slots[offs + n] = ptr::null_mut();
            we.we_wordv = wordv;
            we.we_wordc = n;
            return WRDE_NOSPACE;
        };
        slots[offs + n] = copy;
        n += 1;
    }
    slots[offs + n] = ptr::null_mut();
    we.we_wordv = wordv;
    we.we_wordc = n;
    0
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/wordfree.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wordfree(pwordexp: *mut wordexp_t) {
    let Some(we) = (unsafe { pwordexp.as_mut() }) else {
        return;
    };
    if we.we_wordv.is_null() {
        return;
    }
    for i in 0..we.we_wordc {
        unsafe { free((*we.we_wordv.add(we.we_offs + i)).cast::<c_void>()) };
    }
    unsafe { free(we.we_wordv.cast()) };
    we.we_wordv = ptr::null_mut();
    we.we_wordc = 0;
}
