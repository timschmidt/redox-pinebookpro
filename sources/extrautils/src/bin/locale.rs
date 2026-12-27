//! locale: the current locale's names, the locales there are, and the
//! values of locale keywords (POSIX locale(1); output as glibc's).
//!
//!     locale                  LANG, LC_* and LC_ALL as programs see them
//!     locale -a               the locales setlocale() takes
//!     locale -m               the character maps
//!     locale [-ck] NAME...    keyword values; a category name gives all of
//!                             its keywords (-c: name the category, -k:
//!                             keyword="value")

#[cfg(not(target_os = "redox"))]
extern crate libc;

use std::collections::BTreeSet;
use std::env;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::process::exit;

/// struct lconv in POSIX (and relibc and glibc) order. The libc crate
/// declares Redox's in another order, so its fields come out wrong.
#[repr(C)]
struct Lconv {
    decimal_point: *const c_char,
    thousands_sep: *const c_char,
    grouping: *const c_char,
    int_curr_symbol: *const c_char,
    currency_symbol: *const c_char,
    mon_decimal_point: *const c_char,
    mon_thousands_sep: *const c_char,
    mon_grouping: *const c_char,
    positive_sign: *const c_char,
    negative_sign: *const c_char,
    int_frac_digits: c_char,
    frac_digits: c_char,
    p_cs_precedes: c_char,
    p_sep_by_space: c_char,
    n_cs_precedes: c_char,
    n_sep_by_space: c_char,
    p_sign_posn: c_char,
    n_sign_posn: c_char,
    int_p_cs_precedes: c_char,
    int_p_sep_by_space: c_char,
    int_n_cs_precedes: c_char,
    int_n_sep_by_space: c_char,
    int_p_sign_posn: c_char,
    int_n_sign_posn: c_char,
}

extern "C" {
    fn setlocale(category: c_int, locale: *const c_char) -> *mut c_char;
    fn localeconv() -> *const Lconv;
    fn nl_langinfo(item: NlItem) -> *const c_char;
}

#[cfg(target_os = "redox")]
mod items {
    pub type NlItem = usize;
    pub const CODESET: NlItem = 0;
    pub const D_T_FMT: NlItem = 1;
    pub const D_FMT: NlItem = 2;
    pub const T_FMT: NlItem = 3;
    pub const T_FMT_AMPM: NlItem = 4;
    pub const AM_STR: NlItem = 5;
    pub const PM_STR: NlItem = 6;
    pub const DAY_1: NlItem = 7;
    pub const ABDAY_1: NlItem = 14;
    pub const MON_1: NlItem = 21;
    pub const ABMON_1: NlItem = 33;
    pub const ERA: NlItem = 45;
    pub const ERA_D_FMT: NlItem = 46;
    pub const ERA_D_T_FMT: NlItem = 47;
    pub const ERA_T_FMT: NlItem = 48;
    pub const ALT_DIGITS: NlItem = 49;
    pub const YESEXPR: NlItem = 52;
    pub const NOEXPR: NlItem = 53;
    pub const YESSTR: NlItem = 54;
    pub const NOSTR: NlItem = 55;
    pub const CRNCYSTR: NlItem = 56;
    pub const LC_COLLATE: i32 = 0;
    pub const LC_CTYPE: i32 = 1;
    pub const LC_MESSAGES: i32 = 2;
    pub const LC_MONETARY: i32 = 3;
    pub const LC_NUMERIC: i32 = 4;
    pub const LC_TIME: i32 = 5;
    pub const LC_ALL: i32 = 6;
}

#[cfg(not(target_os = "redox"))]
mod items {
    pub type NlItem = ::libc::nl_item;
    pub use ::libc::{
        ABDAY_1, ABMON_1, ALT_DIGITS, AM_STR, CODESET, CRNCYSTR, DAY_1, D_FMT, D_T_FMT, ERA,
        ERA_D_FMT, ERA_D_T_FMT, ERA_T_FMT, LC_ALL, LC_COLLATE, LC_CTYPE, LC_MESSAGES,
        LC_MONETARY, LC_NUMERIC, LC_TIME, MON_1, NOEXPR, NOSTR, PM_STR, T_FMT, T_FMT_AMPM,
        YESEXPR, YESSTR,
    };
}

use items::*;

/// The categories, in the order glibc's locale prints them.
const CATEGORIES: [(&str, i32); 6] = [
    ("LC_CTYPE", LC_CTYPE),
    ("LC_NUMERIC", LC_NUMERIC),
    ("LC_TIME", LC_TIME),
    ("LC_COLLATE", LC_COLLATE),
    ("LC_MONETARY", LC_MONETARY),
    ("LC_MESSAGES", LC_MESSAGES),
];

enum Value {
    Str(String),
    Num(i64),
    /// Several strings, printed with ';' between them.
    List(Vec<String>),
    /// A grouping: numbers with ';' between them, printed unquoted.
    Grouping(String),
}

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

fn langinfo(item: NlItem) -> String {
    cstr(unsafe { nl_langinfo(item) })
}

fn langinfo_list(first: NlItem, count: usize) -> Value {
    Value::List((0..count).map(|i| langinfo(first + i as NlItem)).collect())
}

/// An lconv char field: CHAR_MAX ("not available") is -1, as glibc prints it.
fn num(c: c_char) -> Value {
    Value::Num(if c == c_char::MAX { -1 } else { c as i64 })
}

/// A grouping string: its sizes up to a 0 (repeat the last) or CHAR_MAX (no
/// more grouping); an empty one is -1.
fn grouping(p: *const c_char) -> Value {
    let bytes = if p.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(p) }.to_bytes()
    };
    let mut sizes = Vec::new();
    for &b in bytes {
        if b as c_char == c_char::MAX {
            sizes.push("-1".to_string());
            break;
        }
        sizes.push(b.to_string());
    }
    if sizes.is_empty() {
        sizes.push("-1".to_string());
    }
    Value::Grouping(sizes.join(";"))
}

/// The keywords of each category, in glibc's order.
fn keywords(category: i32) -> &'static [&'static str] {
    match category {
        c if c == LC_CTYPE => &["charmap"],
        c if c == LC_NUMERIC => &["decimal_point", "thousands_sep", "grouping"],
        c if c == LC_TIME => &[
            "abday",
            "day",
            "abmon",
            "mon",
            "am_pm",
            "d_t_fmt",
            "d_fmt",
            "t_fmt",
            "t_fmt_ampm",
            "era",
            "era_d_fmt",
            "alt_digits",
            "era_d_t_fmt",
            "era_t_fmt",
        ],
        c if c == LC_MONETARY => &[
            "int_curr_symbol",
            "currency_symbol",
            "mon_decimal_point",
            "mon_thousands_sep",
            "mon_grouping",
            "positive_sign",
            "negative_sign",
            "int_frac_digits",
            "frac_digits",
            "p_cs_precedes",
            "p_sep_by_space",
            "n_cs_precedes",
            "n_sep_by_space",
            "p_sign_posn",
            "n_sign_posn",
            "int_p_cs_precedes",
            "int_p_sep_by_space",
            "int_n_cs_precedes",
            "int_n_sep_by_space",
            "int_p_sign_posn",
            "int_n_sign_posn",
            "crncystr",
        ],
        c if c == LC_MESSAGES => &["yesexpr", "noexpr", "yesstr", "nostr"],
        _ => &[],
    }
}

fn keyword(name: &str) -> Option<Value> {
    let lc = unsafe { &*localeconv() };
    Some(match name {
        "charmap" => Value::Str(langinfo(CODESET)),
        "decimal_point" => Value::Str(cstr(lc.decimal_point)),
        "thousands_sep" => Value::Str(cstr(lc.thousands_sep)),
        "grouping" => grouping(lc.grouping),
        "abday" => langinfo_list(ABDAY_1, 7),
        "day" => langinfo_list(DAY_1, 7),
        "abmon" => langinfo_list(ABMON_1, 12),
        "mon" => langinfo_list(MON_1, 12),
        "am_pm" => Value::List(vec![langinfo(AM_STR), langinfo(PM_STR)]),
        "d_t_fmt" => Value::Str(langinfo(D_T_FMT)),
        "d_fmt" => Value::Str(langinfo(D_FMT)),
        "t_fmt" => Value::Str(langinfo(T_FMT)),
        "t_fmt_ampm" => Value::Str(langinfo(T_FMT_AMPM)),
        "era" => Value::Str(langinfo(ERA)),
        "era_d_fmt" => Value::Str(langinfo(ERA_D_FMT)),
        "alt_digits" => Value::Str(langinfo(ALT_DIGITS)),
        "era_d_t_fmt" => Value::Str(langinfo(ERA_D_T_FMT)),
        "era_t_fmt" => Value::Str(langinfo(ERA_T_FMT)),
        "int_curr_symbol" => Value::Str(cstr(lc.int_curr_symbol)),
        "currency_symbol" => Value::Str(cstr(lc.currency_symbol)),
        "mon_decimal_point" => Value::Str(cstr(lc.mon_decimal_point)),
        "mon_thousands_sep" => Value::Str(cstr(lc.mon_thousands_sep)),
        "mon_grouping" => grouping(lc.mon_grouping),
        "positive_sign" => Value::Str(cstr(lc.positive_sign)),
        "negative_sign" => Value::Str(cstr(lc.negative_sign)),
        "int_frac_digits" => num(lc.int_frac_digits),
        "frac_digits" => num(lc.frac_digits),
        "p_cs_precedes" => num(lc.p_cs_precedes),
        "p_sep_by_space" => num(lc.p_sep_by_space),
        "n_cs_precedes" => num(lc.n_cs_precedes),
        "n_sep_by_space" => num(lc.n_sep_by_space),
        "p_sign_posn" => num(lc.p_sign_posn),
        "n_sign_posn" => num(lc.n_sign_posn),
        "int_p_cs_precedes" => num(lc.int_p_cs_precedes),
        "int_p_sep_by_space" => num(lc.int_p_sep_by_space),
        "int_n_cs_precedes" => num(lc.int_n_cs_precedes),
        "int_n_sep_by_space" => num(lc.int_n_sep_by_space),
        "int_p_sign_posn" => num(lc.int_p_sign_posn),
        "int_n_sign_posn" => num(lc.int_n_sign_posn),
        "crncystr" => Value::Str(langinfo(CRNCYSTR)),
        "yesexpr" => Value::Str(langinfo(YESEXPR)),
        "noexpr" => Value::Str(langinfo(NOEXPR)),
        "yesstr" => Value::Str(langinfo(YESSTR)),
        "nostr" => Value::Str(langinfo(NOSTR)),
        _ => return None,
    })
}

fn print_keyword(name: &str, value: &Value, with_name: bool) {
    let text = match value {
        Value::Str(s) => s.clone(),
        Value::Num(n) => n.to_string(),
        Value::List(l) => l.join(";"),
        Value::Grouping(g) => g.clone(),
    };
    if !with_name {
        println!("{text}");
    } else if matches!(value, Value::Num(_) | Value::Grouping(_)) {
        println!("{name}={text}");
    } else {
        println!("{name}=\"{text}\"");
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// LANG, each category and LC_ALL: a category variable that is set is
/// printed as is, one that comes from LC_ALL or LANG in quotes.
fn print_names() {
    println!("LANG={}", var("LANG").unwrap_or_default());
    let all = var("LC_ALL");
    for (name, _) in CATEGORIES {
        match (&all, var(name)) {
            (None, Some(value)) => println!("{name}={value}"),
            _ => {
                let value = all
                    .clone()
                    .or_else(|| var("LANG"))
                    .unwrap_or_else(|| "POSIX".to_string());
                println!("{name}=\"{value}\"");
            }
        }
    }
    println!("LC_ALL={}", all.unwrap_or_default());
}

/// The locales: C, C.UTF-8 and POSIX, which are built in, and the locale
/// definition files in $LOCPATH (or /usr/share/i18n/locales), which
/// setlocale() loads by name.
fn print_locales() {
    let mut names: BTreeSet<String> = ["C", "C.UTF-8", "POSIX"].iter().map(|s| s.to_string()).collect();
    let path = var("LOCPATH").unwrap_or_else(|| "/usr/share/i18n/locales/".to_string());
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file()) {
                    names.insert(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    for name in names {
        println!("{name}");
    }
}

fn usage() -> ! {
    eprintln!("usage: locale [-a | -m]\n       locale [-ck] NAME...");
    exit(1);
}

fn main() {
    let (mut all, mut maps, mut cat_names, mut kw_names) = (false, false, false, false);
    let mut names = Vec::new();
    let mut options_done = false;
    for arg in env::args().skip(1) {
        if options_done || !arg.starts_with('-') || arg == "-" {
            names.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => options_done = true,
            "--all-locales" => all = true,
            "--charmaps" => maps = true,
            "--category-name" => cat_names = true,
            "--keyword-name" => kw_names = true,
            "--help" => {
                println!(
                    "Usage: locale [-a | -m]\n   or: locale [-ck] NAME...\n\n\
                     With no NAME, print the locale each category uses.\n\n  \
                     -a, --all-locales     the locales there are\n  \
                     -m, --charmaps        the character maps there are\n  \
                     -c, --category-name   print the category of each NAME\n  \
                     -k, --keyword-name    print NAME=\"value\"\n\n\
                     A NAME is a keyword (charmap, decimal_point, d_fmt, ...) or a\n\
                     category (LC_TIME, ...), which gives all of its keywords."
                );
                return;
            }
            _ if arg.starts_with("--") => {
                eprintln!("locale: unrecognized option '{arg}'");
                usage();
            }
            _ => {
                for c in arg[1..].chars() {
                    match c {
                        'a' => all = true,
                        'm' => maps = true,
                        'c' => cat_names = true,
                        'k' => kw_names = true,
                        _ => {
                            eprintln!("locale: invalid option -- '{c}'");
                            usage();
                        }
                    }
                }
            }
        }
    }

    if all {
        print_locales();
        return;
    }
    if maps {
        // relibc's multibyte functions are UTF-8 only.
        println!("UTF-8");
        return;
    }

    let empty = CString::default();
    unsafe { setlocale(LC_ALL, empty.as_ptr()) };

    if names.is_empty() {
        print_names();
        return;
    }

    let mut status = 0;
    for name in &names {
        if let Some(&(cat_name, category)) = CATEGORIES.iter().find(|(n, _)| n == name) {
            if cat_names {
                println!("{cat_name}");
            }
            for kw in keywords(category) {
                if let Some(value) = keyword(kw) {
                    print_keyword(kw, &value, kw_names);
                }
            }
        } else if let Some(value) = keyword(name) {
            if cat_names {
                let category = CATEGORIES
                    .iter()
                    .find(|(_, c)| keywords(*c).contains(&name.as_str()))
                    .map_or("", |(n, _)| n);
                println!("{category}");
            }
            print_keyword(name, &value, kw_names);
        } else {
            eprintln!("locale: unknown name \"{name}\"");
            status = 1;
        }
    }
    exit(status);
}
