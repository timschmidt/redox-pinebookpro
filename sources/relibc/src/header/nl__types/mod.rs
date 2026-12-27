//! `nl_types.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/nl_types.h.html>.
//!
//! Catalogs are in the format gencat writes (as NetBSD's and musl's),
//! big endian: a header of magic 0xff88ff89, the number of sets, the size of
//! the rest, and the offsets (in the rest) of the message headers and the
//! texts; then the sets (number, message count, index of the first
//! message header), sorted; the message headers (number, length, offset of
//! the NUL-terminated text), sorted within a set; the texts.

use alloc::{boxed::Box, string::String, vec::Vec};
use core::{ptr, str};

use crate::{
    c_str::CStr,
    fs::File,
    header::{
        errno::{EBADF, ENOENT, ENOMSG},
        fcntl::{O_CLOEXEC, O_RDONLY},
        locale::{constants::LC_MESSAGES, setlocale},
        stdlib,
    },
    io::Read,
    platform::{
        self,
        types::{c_char, c_int, c_void},
    },
};

/// A catalog descriptor.
pub type nl_catd = *mut c_void;

/// The default set.
pub const NL_SETD: c_int = 1;
/// catopen looks the catalog up by the LC_MESSAGES locale, not $LANG.
pub const NL_CAT_LOCALE: c_int = 1;

const MAGIC: u32 = 0xff88_ff89;
const HEADER: usize = 20;

/// Where catalogs are looked for without $NLSPATH.
const DEFAULT_NLSPATH: &str =
    "/usr/share/locale/%L/LC_MESSAGES/%N.cat:/usr/share/locale/%l/LC_MESSAGES/%N.cat";

struct Catalog {
    data: Vec<u8>,
}

impl Catalog {
    fn word(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_be_bytes(b))
    }

    fn parse(data: Vec<u8>) -> Option<Self> {
        let catalog = Catalog { data };
        if catalog.word(0)? != MAGIC {
            return None;
        }
        let rest = catalog.word(8)? as usize;
        (HEADER.checked_add(rest)? == catalog.data.len()).then_some(catalog)
    }

    /// The text of message `msg_id` in set `set_id`.
    fn get(&self, set_id: u32, msg_id: u32) -> Option<*const c_char> {
        let sets = self.word(4)? as usize;
        let headers = HEADER + self.word(12)? as usize;
        let texts = HEADER + self.word(16)? as usize;
        let set = binary_search(sets, |i| self.word(HEADER + i * 12), set_id)?;
        let set_at = HEADER + set * 12;
        let count = self.word(set_at + 4)? as usize;
        let first = self.word(set_at + 8)? as usize;
        let msg = binary_search(count, |i| self.word(headers + (first + i) * 12), msg_id)?;
        let msg_at = headers + (first + msg) * 12;
        let offset = texts + self.word(msg_at + 8)? as usize;
        // The text must end inside the catalog.
        self.data.get(offset..)?.iter().position(|&b| b == 0)?;
        Some(self.data[offset..].as_ptr().cast())
    }
}

/// The index of `wanted` among `count` sorted keys.
fn binary_search(count: usize, key: impl Fn(usize) -> Option<u32>, wanted: u32) -> Option<usize> {
    let (mut lo, mut hi) = (0, count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        match key(mid)?.cmp(&wanted) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return Some(mid),
        }
    }
    None
}

fn load(path: &[u8]) -> Result<Catalog, c_int> {
    let mut c_path = Vec::with_capacity(path.len() + 1);
    c_path.extend_from_slice(path);
    c_path.push(0);
    let c_path = CStr::from_bytes_with_nul(&c_path).map_err(|_| ENOENT)?;
    let mut file = File::open(c_path, O_RDONLY | O_CLOEXEC).map_err(|e| e.0)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(|_| platform::ERRNO.get())?;
    Catalog::parse(data).ok_or(ENOENT)
}

/// The locale name catopen looks a catalog up by.
fn locale_name(oflag: c_int) -> String {
    let name = if oflag == NL_CAT_LOCALE {
        let n = unsafe { setlocale(LC_MESSAGES, ptr::null()) };
        if n.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(n) }.to_bytes())
        }
    } else {
        stdlib::getenv_cstr(c"LANG").map(|l| l.to_bytes())
    };
    String::from(name.and_then(|n| str::from_utf8(n).ok()).unwrap_or("C"))
}

/// `template` from $NLSPATH with its % sequences replaced.
fn expand(template: &str, name: &str, locale: &str) -> Vec<u8> {
    // "language_territory.codeset"
    let (lang_terr, codeset) = locale.split_once('.').unwrap_or((locale, ""));
    let codeset = codeset.split('@').next().unwrap_or("");
    let (language, territory) = lang_terr.split_once('_').unwrap_or((lang_terr, ""));
    let territory = territory.split('@').next().unwrap_or("");
    let mut out = Vec::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            let mut b = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        match chars.next() {
            Some('N') => out.extend_from_slice(name.as_bytes()),
            Some('L') => out.extend_from_slice(locale.as_bytes()),
            Some('l') => out.extend_from_slice(language.as_bytes()),
            Some('t') => out.extend_from_slice(territory.as_bytes()),
            Some('c') => out.extend_from_slice(codeset.as_bytes()),
            Some('%') => out.push(b'%'),
            Some(other) => {
                out.push(b'%');
                let mut b = [0; 4];
                out.extend_from_slice(other.encode_utf8(&mut b).as_bytes());
            }
            None => out.push(b'%'),
        }
    }
    out
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/catopen.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn catopen(name: *const c_char, oflag: c_int) -> nl_catd {
    let failed = usize::MAX as *mut c_void;
    if name.is_null() {
        platform::ERRNO.set(ENOENT);
        return failed;
    }
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let result = if name.contains(&b'/') {
        load(name)
    } else {
        let Ok(name) = str::from_utf8(name) else {
            platform::ERRNO.set(ENOENT);
            return failed;
        };
        let locale = locale_name(oflag);
        let nlspath = stdlib::getenv_cstr(c"NLSPATH")
            .and_then(|p| str::from_utf8(p.to_bytes()).ok().map(String::from))
            .unwrap_or_else(|| String::from(DEFAULT_NLSPATH));
        let mut result = Err(ENOENT);
        for template in nlspath.split(':') {
            // An empty template is the name itself, in the current directory.
            let path = if template.is_empty() {
                Vec::from(name.as_bytes())
            } else {
                expand(template, name, &locale)
            };
            result = load(&path);
            if result.is_ok() {
                break;
            }
        }
        result
    };
    match result {
        Ok(catalog) => Box::into_raw(Box::new(catalog)).cast(),
        Err(errno) => {
            platform::ERRNO.set(errno);
            failed
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/catgets.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn catgets(
    catd: nl_catd,
    set_id: c_int,
    msg_id: c_int,
    s: *const c_char,
) -> *mut c_char {
    if catd.is_null() || catd as usize == usize::MAX {
        platform::ERRNO.set(EBADF);
        return s.cast_mut();
    }
    let catalog = unsafe { &*catd.cast::<Catalog>() };
    let found = match (u32::try_from(set_id), u32::try_from(msg_id)) {
        (Ok(set), Ok(msg)) => catalog.get(set, msg),
        _ => None,
    };
    match found {
        Some(text) => text.cast_mut(),
        None => {
            platform::ERRNO.set(ENOMSG);
            s.cast_mut()
        }
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/catclose.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn catclose(catd: nl_catd) -> c_int {
    if catd.is_null() || catd as usize == usize::MAX {
        platform::ERRNO.set(EBADF);
        return -1;
    }
    drop(unsafe { Box::from_raw(catd.cast::<Catalog>()) });
    0
}
