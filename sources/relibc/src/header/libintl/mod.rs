//! `libintl.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/libintl.h.html>.
//!
//! Messages come from GNU .mo catalogs at
//! `DIR/LANG/CATEGORY/DOMAIN.mo`, DIR as bindtextdomain set it
//! (/usr/share/locale by default) and LANG from the category's locale (as
//! setlocale has it, or the languages of `$LANGUAGE` instead; `de_DE.UTF-8`
//! is tried as itself, `de_DE` and `de`). In the C or POSIX locale every
//! function gives back its own argument. The locale_t of the `_l`
//! functions is not consulted yet: they use the global locale.

use alloc::{
    boxed::Box,
    collections::BTreeMap,
    string::{String, ToString},
    vec::Vec,
};
use core::{ptr, str};

use crate::{
    c_str::CStr,
    fs::File,
    header::{
        bits_locale_t::locale_t,
        fcntl::O_RDONLY,
        locale::{
            setlocale,
            constants::{LC_COLLATE, LC_CTYPE, LC_MESSAGES, LC_MONETARY, LC_NUMERIC, LC_TIME},
        },
        stdlib,
    },
    io::Read,
    platform::types::{c_char, c_int, c_ulong},
};
use spin::Mutex;

const DEFAULT_DOMAIN: &str = "messages";
const DEFAULT_DIR: &str = "/usr/share/locale";

/// A loaded catalog. Never freed: translations point into `data`.
struct Catalog {
    data: Vec<u8>,
    big_endian: bool,
    count: usize,
    originals: usize,
    translations: usize,
    plural: Option<String>,
}

struct State {
    domain: &'static [u8],
    /// Domain -> directory, NUL-terminated (never freed: returned to callers).
    dirs: BTreeMap<Vec<u8>, &'static [u8]>,
    codesets: BTreeMap<Vec<u8>, &'static [u8]>,
    /// Path -> catalog (None: none there).
    catalogs: BTreeMap<String, Option<&'static Catalog>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    domain: b"messages\0",
    dirs: BTreeMap::new(),
    codesets: BTreeMap::new(),
    catalogs: BTreeMap::new(),
});

/// `s` NUL-terminated and kept for the life of the process.
fn leak_cstr(s: &[u8]) -> &'static [u8] {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s);
    v.push(0);
    Box::leak(v.into_boxed_slice())
}

fn bytes<'a>(s: *const c_char) -> Option<&'a [u8]> {
    if s.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(s) }.to_bytes())
    }
}

impl Catalog {
    fn parse(data: Vec<u8>) -> Option<Self> {
        let magic = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
        let big_endian = match magic {
            0x9504_12de => false,
            0xde12_0495 => true,
            _ => return None,
        };
        let mut catalog = Catalog {
            data,
            big_endian,
            count: 0,
            originals: 0,
            translations: 0,
            plural: None,
        };
        catalog.count = catalog.word(8)? as usize;
        catalog.originals = catalog.word(12)? as usize;
        catalog.translations = catalog.word(16)? as usize;
        catalog.plural = catalog.header_plural();
        Some(catalog)
    }

    fn word(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at + 4)?.try_into().ok()?;
        Some(if self.big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    /// String `i` of the table at `table`: its offset and bytes.
    fn string(&self, table: usize, i: usize) -> Option<(usize, &[u8])> {
        let len = self.word(table + i * 8)? as usize;
        let off = self.word(table + i * 8 + 4)? as usize;
        Some((off, self.data.get(off..off.checked_add(len)?)?))
    }

    /// The translation of `msgid` (its offset and bytes, plural forms
    /// separated by NULs).
    fn lookup(&self, msgid: &[u8]) -> Option<(usize, &[u8])> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let (_, original) = self.string(self.originals, mid)?;
            // Plural entries are "singular\0plural"; the singular is the key.
            let key = original.split(|&b| b == 0).next().unwrap_or(b"");
            match key.cmp(msgid) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return self.string(self.translations, mid),
            }
        }
        None
    }

    fn header_plural(&self) -> Option<String> {
        let (_, header) = self.lookup(b"")?;
        let header = str::from_utf8(header).ok()?;
        let line = header
            .lines()
            .find(|l| l.len() > 13 && l[..13].eq_ignore_ascii_case("plural-forms:"))?;
        let expr = line.split("plural=").nth(1)?;
        Some(expr.trim_end_matches(|c: char| c == ';' || c.is_whitespace()).to_string())
    }
}

/// The plural form index of `n`, by the catalog's `plural=` expression
/// (C syntax), or `n != 1`.
fn plural_index(expr: Option<&str>, n: u64) -> u64 {
    match expr.and_then(|e| Plural { s: e.as_bytes(), pos: 0, n }.parse()) {
        Some(v) => v,
        None => u64::from(n != 1),
    }
}

struct Plural<'a> {
    s: &'a [u8],
    pos: usize,
    n: u64,
}

impl Plural<'_> {
    fn parse(mut self) -> Option<u64> {
        let v = self.ternary()?;
        self.skip();
        (self.pos == self.s.len()).then_some(v)
    }

    fn skip(&mut self) {
        while self.s.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip();
        if self.s[self.pos..].starts_with(token.as_bytes()) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }

    fn ternary(&mut self) -> Option<u64> {
        let cond = self.or()?;
        if self.eat("?") {
            let a = self.ternary()?;
            if !self.eat(":") {
                return None;
            }
            let b = self.ternary()?;
            Some(if cond != 0 { a } else { b })
        } else {
            Some(cond)
        }
    }

    fn or(&mut self) -> Option<u64> {
        let mut v = self.and()?;
        while self.eat("||") {
            let r = self.and()?;
            v = u64::from(v != 0 || r != 0);
        }
        Some(v)
    }

    fn and(&mut self) -> Option<u64> {
        let mut v = self.equality()?;
        while self.eat("&&") {
            let r = self.equality()?;
            v = u64::from(v != 0 && r != 0);
        }
        Some(v)
    }

    fn equality(&mut self) -> Option<u64> {
        let mut v = self.relation()?;
        loop {
            if self.eat("==") {
                v = u64::from(v == self.relation()?);
            } else if self.eat("!=") {
                v = u64::from(v != self.relation()?);
            } else {
                return Some(v);
            }
        }
    }

    fn relation(&mut self) -> Option<u64> {
        let mut v = self.additive()?;
        loop {
            if self.eat("<=") {
                v = u64::from(v <= self.additive()?);
            } else if self.eat(">=") {
                v = u64::from(v >= self.additive()?);
            } else if self.eat("<") {
                v = u64::from(v < self.additive()?);
            } else if self.eat(">") {
                v = u64::from(v > self.additive()?);
            } else {
                return Some(v);
            }
        }
    }

    fn additive(&mut self) -> Option<u64> {
        let mut v = self.multiplicative()?;
        loop {
            if self.eat("+") {
                v = v.wrapping_add(self.multiplicative()?);
            } else if self.eat("-") {
                v = v.wrapping_sub(self.multiplicative()?);
            } else {
                return Some(v);
            }
        }
    }

    fn multiplicative(&mut self) -> Option<u64> {
        let mut v = self.unary()?;
        loop {
            if self.eat("*") {
                v = v.wrapping_mul(self.unary()?);
            } else if self.eat("/") {
                v = v.checked_div(self.unary()?).unwrap_or(0);
            } else if self.eat("%") {
                v = v.checked_rem(self.unary()?).unwrap_or(0);
            } else {
                return Some(v);
            }
        }
    }

    fn unary(&mut self) -> Option<u64> {
        if self.eat("!") {
            return Some(u64::from(self.unary()? == 0));
        }
        if self.eat("(") {
            let v = self.ternary()?;
            return self.eat(")").then_some(v);
        }
        if self.eat("n") {
            return Some(self.n);
        }
        self.skip();
        let start = self.pos;
        while self.s.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        str::from_utf8(&self.s[start..self.pos]).ok()?.parse().ok()
    }
}

fn category_name(category: c_int) -> Option<&'static str> {
    Some(match category {
        LC_MESSAGES => "LC_MESSAGES",
        LC_CTYPE => "LC_CTYPE",
        LC_NUMERIC => "LC_NUMERIC",
        LC_TIME => "LC_TIME",
        LC_COLLATE => "LC_COLLATE",
        LC_MONETARY => "LC_MONETARY",
        _ => return None,
    })
}

fn is_c_locale(name: &str) -> bool {
    name.is_empty() || name == "C" || name == "POSIX" || name.starts_with("C.")
}

/// The languages to look in for `category`, most wanted first.
fn languages(category: c_int) -> Vec<String> {
    let name = unsafe { setlocale(category, ptr::null()) };
    let name = bytes(name)
        .and_then(|b| str::from_utf8(b).ok())
        .unwrap_or("C")
        .to_string();
    if is_c_locale(&name) {
        return Vec::new();
    }
    // $LANGUAGE, when set, replaces the locale's language (as in glibc).
    let mut wanted: Vec<String> = Vec::new();
    if let Some(list) = stdlib::getenv_cstr(c"LANGUAGE") {
        if let Ok(list) = str::from_utf8(list.to_bytes()) {
            wanted.extend(list.split(':').filter(|l| !l.is_empty()).map(String::from));
        }
    }
    if wanted.is_empty() {
        wanted.push(name);
    }

    // "ll_CC.codeset@mod": itself, then without the codeset, then "ll".
    let mut out = Vec::new();
    for lang in wanted {
        let without_codeset = match (lang.find('.'), lang.find('@')) {
            (Some(dot), Some(at)) if dot < at => {
                let mut s = String::from(&lang[..dot]);
                s.push_str(&lang[at..]);
                s
            }
            (Some(dot), None) => String::from(&lang[..dot]),
            _ => lang.clone(),
        };
        let base = lang
            .split(|c| c == '_' || c == '.' || c == '@')
            .next()
            .unwrap_or("")
            .to_string();
        for candidate in [lang, without_codeset, base] {
            if !candidate.is_empty() && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn load(path: &str) -> Option<Catalog> {
    let mut c_path = Vec::with_capacity(path.len() + 1);
    c_path.extend_from_slice(path.as_bytes());
    c_path.push(0);
    let c_path = CStr::from_bytes_with_nul(&c_path).ok()?;
    let mut file = File::open(c_path, O_RDONLY).ok()?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    Catalog::parse(data)
}

/// The message `msgid` (or its plural form for `n`) of `domain` in
/// `category`, or None for no translation.
fn translate(
    domain: Option<&[u8]>,
    msgid: &[u8],
    plural: Option<u64>,
    category: c_int,
) -> Option<*mut c_char> {
    let languages = languages(category);
    let category = category_name(category)?;
    if languages.is_empty() {
        return None;
    }
    let mut state = STATE.lock();
    let domain = match domain {
        Some(d) if !d.is_empty() => d,
        _ => state.domain.strip_suffix(b"\0").unwrap_or(b""),
    };
    let domain = str::from_utf8(domain).ok()?.to_string();
    let dir = match state.dirs.get(domain.as_bytes()) {
        Some(dir) => str::from_utf8(dir.strip_suffix(b"\0").unwrap_or(dir)).ok()?,
        None => DEFAULT_DIR,
    }
    .to_string();

    for lang in languages {
        let path = alloc::format!("{dir}/{lang}/{category}/{domain}.mo");
        let catalog = *state
            .catalogs
            .entry(path.clone())
            .or_insert_with(|| load(&path).map(|c| &*Box::leak(Box::new(c))));
        let Some(catalog) = catalog else {
            continue;
        };
        let Some((off, translation)) = catalog.lookup(msgid) else {
            continue;
        };
        let index = plural.map_or(0, |n| plural_index(catalog.plural.as_deref(), n));
        let mut start = off;
        for (i, form) in translation.split(|&b| b == 0).enumerate() {
            if i as u64 == index {
                return Some(catalog.data[start..].as_ptr().cast::<c_char>().cast_mut());
            }
            start += form.len() + 1;
        }
        // No such form: the original strings.
        return None;
    }
    None
}

fn message(
    domain: *const c_char,
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: Option<c_ulong>,
    category: c_int,
) -> *mut c_char {
    let Some(id) = bytes(msgid) else {
        return ptr::null_mut();
    };
    let plural = n.map(u64::from);
    if let Some(t) = translate(bytes(domain), id, plural, category) {
        return t;
    }
    match n {
        Some(n) if n != 1 => msgid_plural.cast_mut(),
        _ => msgid.cast_mut(),
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettext(msgid: *const c_char) -> *mut c_char {
    message(ptr::null(), msgid, ptr::null(), None, LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dgettext(domainname: *const c_char, msgid: *const c_char) -> *mut c_char {
    message(domainname, msgid, ptr::null(), None, LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcgettext(
    domainname: *const c_char,
    msgid: *const c_char,
    category: c_int,
) -> *mut c_char {
    message(domainname, msgid, ptr::null(), None, category)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ngettext(
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
) -> *mut c_char {
    message(ptr::null(), msgid, msgid_plural, Some(n), LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dngettext(
    domainname: *const c_char,
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
) -> *mut c_char {
    message(domainname, msgid, msgid_plural, Some(n), LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcngettext(
    domainname: *const c_char,
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
    category: c_int,
) -> *mut c_char {
    message(domainname, msgid, msgid_plural, Some(n), category)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettext_l(msgid: *const c_char, _locale: locale_t) -> *mut c_char {
    message(ptr::null(), msgid, ptr::null(), None, LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dgettext_l(
    domainname: *const c_char,
    msgid: *const c_char,
    _locale: locale_t,
) -> *mut c_char {
    message(domainname, msgid, ptr::null(), None, LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcgettext_l(
    domainname: *const c_char,
    msgid: *const c_char,
    category: c_int,
    _locale: locale_t,
) -> *mut c_char {
    message(domainname, msgid, ptr::null(), None, category)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ngettext_l(
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
    _locale: locale_t,
) -> *mut c_char {
    message(ptr::null(), msgid, msgid_plural, Some(n), LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dngettext_l(
    domainname: *const c_char,
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
    _locale: locale_t,
) -> *mut c_char {
    message(domainname, msgid, msgid_plural, Some(n), LC_MESSAGES)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/gettext.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcngettext_l(
    domainname: *const c_char,
    msgid: *const c_char,
    msgid_plural: *const c_char,
    n: c_ulong,
    category: c_int,
    _locale: locale_t,
) -> *mut c_char {
    message(domainname, msgid, msgid_plural, Some(n), category)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/textdomain.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn textdomain(domainname: *const c_char) -> *mut c_char {
    let mut state = STATE.lock();
    match bytes(domainname) {
        None => {}
        Some(b"") => state.domain = leak_cstr(DEFAULT_DOMAIN.as_bytes()),
        Some(name) => {
            if state.domain.strip_suffix(b"\0") != Some(name) {
                state.domain = leak_cstr(name);
            }
        }
    }
    state.domain.as_ptr().cast::<c_char>().cast_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/bindtextdomain.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bindtextdomain(
    domainname: *const c_char,
    dirname: *const c_char,
) -> *mut c_char {
    let Some(domain) = bytes(domainname).filter(|d| !d.is_empty()) else {
        return ptr::null_mut();
    };
    let mut state = STATE.lock();
    if let Some(dir) = bytes(dirname) {
        let dir = leak_cstr(dir);
        state.dirs.insert(domain.to_vec(), dir);
    }
    match state.dirs.get(domain) {
        Some(dir) => dir.as_ptr().cast::<c_char>().cast_mut(),
        None => c"/usr/share/locale".as_ptr().cast_mut(),
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/bind_textdomain_codeset.html>.
///
/// The codeset is kept; messages are given as the catalog has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind_textdomain_codeset(
    domainname: *const c_char,
    codeset: *const c_char,
) -> *mut c_char {
    let Some(domain) = bytes(domainname).filter(|d| !d.is_empty()) else {
        return ptr::null_mut();
    };
    let mut state = STATE.lock();
    if let Some(codeset) = bytes(codeset) {
        let codeset = leak_cstr(codeset);
        state.codesets.insert(domain.to_vec(), codeset);
    }
    match state.codesets.get(domain) {
        Some(codeset) => codeset.as_ptr().cast::<c_char>().cast_mut(),
        None => ptr::null_mut(),
    }
}
