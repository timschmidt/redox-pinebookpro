//! `locale.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/locale.h.html>.

use alloc::{boxed::Box, ffi::CString, string::String};
use core::{ptr, str::FromStr};

use crate::{
    c_str::CStr,
    casting::ByteLiteral,
    error::{Errno, ResultExtPtrMut},
    fs::File,
    header::{
        errno::{self, ENOENT},
        fcntl, stdlib,
        unistd::path::PathSearchIter,
    },
    io::Read,
    platform::types::{c_char, c_int},
};

// Can't use &str because of the mutability
static mut C_LOCALE: [c_char; 2] = [ByteLiteral::cast_cchar(b'C'), 0];

pub(crate) mod constants;
use constants::*;
pub(crate) mod data;
use data::*;

use super::bits_locale_t::locale_t;
/// constant struct to "C" or "POSIX" locale
/// mutable because POSIX demands a mutable pointer
static mut POSIX_LOCALE: lconv = posix_lconv();
pub const LC_GLOBAL_LOCALE: locale_t = -1isize as locale_t;
/// process-wide locale, used by setlocale() and localeconv()
static mut GLOBAL_LOCALE: *mut GlobalLocaleData = ptr::null_mut();
/// thread-wide locale, used by uselocale() and localeconv()
#[thread_local]
pub(crate) static mut THREAD_LOCALE: *mut LocaleData = ptr::null_mut();

/// Names without locale data that the environment gave and that are used as
/// C: they are accepted again, so a name saved from setlocale(..., NULL)
/// can be restored.
static ENV_ONLY_NAMES: spin::Mutex<alloc::vec::Vec<String>> = spin::Mutex::new(alloc::vec::Vec::new());

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/getlocalename_l.html>.
///
/// A locale object made by newlocale has one name for its categories.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getlocalename_l(category: c_int, locobj: locale_t) -> *const c_char {
    if !(0..LC_ALL).contains(&category) {
        return ptr::null();
    }
    if locobj == LC_GLOBAL_LOCALE {
        return match unsafe { GLOBAL_LOCALE.as_ref() }.and_then(|g| g.get_name(category)) {
            Some(name) => name.as_ptr(),
            None => c"C".as_ptr(),
        };
    }
    match unsafe { locobj.cast::<LocaleData>().as_ref() } {
        Some(data) => data.name.as_ptr(),
        None => ptr::null(),
    }
}

/// The lconv of `locale`; of the global locale for LC_GLOBAL_LOCALE.
pub(crate) unsafe fn lconv_of(locale: locale_t) -> *const lconv {
    if locale == LC_GLOBAL_LOCALE || locale.is_null() {
        if unsafe { GLOBAL_LOCALE.is_null() } {
            &raw const POSIX_LOCALE
        } else {
            unsafe { &raw const (*GLOBAL_LOCALE).data.lconv }
        }
    } else {
        unsafe { &raw const (*locale.cast::<LocaleData>()).lconv }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/localeconv.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn localeconv() -> *mut lconv {
    let current = unsafe { uselocale(ptr::null_mut()) };
    if current == LC_GLOBAL_LOCALE || current.is_null() {
        if !unsafe { GLOBAL_LOCALE.is_null() } {
            // safety: GLOBAL_LOCALE is never set to null again
            unsafe { &raw mut (*GLOBAL_LOCALE).data.lconv }
        } else {
            &raw mut POSIX_LOCALE
        }
    } else {
        let current = current.cast::<LocaleData>();
        unsafe { &raw mut (*current).lconv }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/setlocale.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setlocale(category: c_int, locale: *const c_char) -> *mut c_char {
    if unsafe { GLOBAL_LOCALE.is_null() } {
        let new_global = GlobalLocaleData::new();
        unsafe { GLOBAL_LOCALE = Box::into_raw(new_global) };
    };
    let Some(global) = (unsafe { GLOBAL_LOCALE.as_mut() }) else {
        return ptr::null_mut();
    };

    if locale.is_null() {
        let Some(name) = global.get_name(category) else {
            return ptr::null_mut();
        };
        return name.as_ptr().cast_mut();
    }

    let requested = unsafe { CStr::from_ptr(locale).to_str().unwrap_or("C") };
    // A composite name, as setlocale(LC_ALL, NULL) gives when the
    // categories differ: each category is set in turn.
    if category == LC_ALL && requested.contains('=') {
        for part in requested.split(';') {
            let Some((label, name)) = part.split_once('=') else {
                return ptr::null_mut();
            };
            let Some(&(cat, _)) = COMPOSITE_ORDER.iter().find(|(_, l)| *l == label) else {
                return ptr::null_mut();
            };
            let Ok(name) = CString::from_str(name) else {
                return ptr::null_mut();
            };
            if unsafe { setlocale(cat, name.as_ptr()) }.is_null() {
                return ptr::null_mut();
            }
        }
        return unsafe { setlocale(LC_ALL, ptr::null()) };
    }
    // "" names the locale the environment asks for. It was kept as "", so
    // setlocale(LC_CTYPE, NULL) said "" and programs could not tell the C
    // locale (CPython uses surrogateescape for stdio in it: test_sys
    // test_c_locale_surrogateescape).
    let from_env = requested.is_empty();
    let env_name;
    let name = if from_env {
        env_name = env_locale_name(category);
        env_name.as_str()
    } else {
        requested
    };

    let locale_file = if is_c_locale(name) {
        Ok(LocaleData::posix())
    } else {
        match load_locale_file(name) {
            // A locale the environment names but that has no data here is
            // used as C under its name (as musl does); failing made
            // setlocale(LC_ALL, "") fail wherever LANG is set.
            Err(_) if from_env => {
                let mut names = ENV_ONLY_NAMES.lock();
                if !names.iter().any(|n| n == name) {
                    names.push(String::from(name));
                }
                Ok(LocaleData::posix())
            }
            Err(_) if ENV_ONLY_NAMES.lock().iter().any(|n| n == name) => {
                Ok(LocaleData::posix())
            }
            other => other,
        }
    };

    match locale_file {
        Ok(loc_ptr) => {
            global.data.copy_category(&loc_ptr, category);
            let Some(name) = global.set_name(category, CString::from_str(name).unwrap()) else {
                return ptr::null_mut();
            };
            name.as_ptr().cast_mut()
        }
        Err(_) => ptr::null_mut(),
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/uselocale.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn uselocale(newloc: locale_t) -> locale_t {
    let old_loc = if unsafe { THREAD_LOCALE.is_null() } {
        LC_GLOBAL_LOCALE
    } else {
        (unsafe { THREAD_LOCALE }) as locale_t
    };

    if !newloc.is_null() {
        unsafe {
            THREAD_LOCALE = if newloc == LC_GLOBAL_LOCALE {
                ptr::null_mut()
            } else {
                newloc.cast::<LocaleData>()
            }
        };
    }

    old_loc
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/newlocale.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn newlocale(mask: c_int, locale: *const c_char, base: locale_t) -> locale_t {
    let name = unsafe { CStr::from_ptr(locale) }
        .to_string_lossy()
        .into_owned();
    // "" is the environment's locale, as for setlocale.
    let from_env = name.is_empty();
    let name = if from_env { env_locale_name(LC_ALL) } else { name };
    let name = name.as_str();
    let mut new_locale = if is_c_locale(name) {
        Ok(LocaleData::posix())
    } else {
        match load_locale_file(name) {
            Err(_) if from_env => Ok(LocaleData::posix()),
            other => other,
        }
    };
    if base != LC_GLOBAL_LOCALE {
        // borrowing here
        let base = base.cast_const().cast::<LocaleData>();
        if let Ok(new_locale) = new_locale.as_mut()
            && let Some(base) = unsafe { base.as_ref() }
        {
            // copy old values if not containing the mask
            if (mask & LC_NUMERIC_MASK) == 0 {
                new_locale.copy_category(base, LC_NUMERIC);
            }
            if (mask & LC_MONETARY_MASK) == 0 {
                new_locale.copy_category(base, LC_MONETARY);
            }
            // TODO: other categories?
        }
    }
    new_locale.or_errno_null_mut().cast()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/freelocale.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn freelocale(loc: locale_t) {
    if !loc.is_null() && loc != LC_GLOBAL_LOCALE {
        drop(unsafe { Box::from_raw(loc.cast::<LocaleData>()) });
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/duplocale.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn duplocale(loc: locale_t) -> locale_t {
    if loc.is_null() {
        // TODO: errno?
        loc
    } else if loc == LC_GLOBAL_LOCALE {
        Box::into_raw(LocaleData::posix()) as locale_t
    } else {
        // borrowing here
        let loc = loc.cast_const().cast::<LocaleData>();
        Box::into_raw(unsafe { Box::from((*loc).clone()) }) as locale_t
    }
}

/// The C locale, under its names (C.UTF-8 as glibc and musl have it built
/// in: CPython coerces the C locale to it).
fn is_c_locale(name: &str) -> bool {
    matches!(name, "C" | "POSIX")
        || name.eq_ignore_ascii_case("C.UTF-8")
        || name.eq_ignore_ascii_case("C.utf8")
}

/// The locale the environment sets for `category`: LC_ALL, then the
/// category's own variable, then LANG; C if none is set.
fn env_locale_name(category: c_int) -> String {
    let category_var = match category {
        LC_COLLATE => Some(c"LC_COLLATE"),
        LC_CTYPE => Some(c"LC_CTYPE"),
        LC_MESSAGES => Some(c"LC_MESSAGES"),
        LC_MONETARY => Some(c"LC_MONETARY"),
        LC_NUMERIC => Some(c"LC_NUMERIC"),
        LC_TIME => Some(c"LC_TIME"),
        _ => None,
    };
    for var in [Some(c"LC_ALL"), category_var, Some(c"LANG")].into_iter().flatten() {
        if let Some(value) = stdlib::getenv_cstr(var)
            && let Ok(value) = value.to_str()
            && !value.is_empty()
        {
            return value.into();
        }
    }
    "C".into()
}

pub(crate) fn load_locale_file(name: &str) -> Result<Box<LocaleData>, Errno> {
    let path_env = stdlib::getenv_cstr(c"LOCPATH").unwrap_or(c"/usr/share/i18n/locales/".into());
    if let Some(program_buf) = PathSearchIter::new(name.as_bytes(), &path_env).next() {
        // SAFETY: CStr::from_ptr().to_bytes() always stop at null, no need to check again
        let path_c = unsafe { CStr::from_bytes_with_nul_unchecked(program_buf.as_slice()) };
        let mut content = String::new();
        let mut file = File::open(path_c, fcntl::O_RDONLY)?;
        file.read_to_string(&mut content)
            .map_err(|_| Errno(errno::EIO))?;

        let def = PosixLocaleDef::parse(&content);
        return Ok(LocaleData::new(CString::from_str(name).unwrap(), def));
    }
    Err(Errno(ENOENT))
}

pub(crate) fn current_locale() -> &'static LocaleData {
    unsafe {
        if !THREAD_LOCALE.is_null() {
            return &*THREAD_LOCALE;
        }
        if GLOBAL_LOCALE.is_null() {
            let new_global = GlobalLocaleData::new();
            GLOBAL_LOCALE = Box::into_raw(new_global);
        }
        &(&*GLOBAL_LOCALE).data
    }
}
