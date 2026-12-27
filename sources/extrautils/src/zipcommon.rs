//! Shared by zip and unzip: time conversions (zip entries keep MS-DOS
//! times, which are local time) and the wildcard matcher for names.

#![allow(dead_code)]

/// Unix time of a local date and time.
pub fn local_to_unix(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    // SAFETY: tm is plain data; mktime only reads and normalizes it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = year - 1900;
        tm.tm_mon = month as i32 - 1;
        tm.tm_mday = day as i32;
        tm.tm_hour = hour as i32;
        tm.tm_min = minute as i32;
        tm.tm_sec = second as i32;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm) as i64
    }
}

/// Local (year, month, day, hour, minute, second) of a Unix time.
pub fn unix_to_local(t: i64) -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: localtime_r fills in tm.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = t as libc::time_t;
        libc::localtime_r(&t, &mut tm);
        (
            tm.tm_year + 1900,
            tm.tm_mon as u32 + 1,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
            tm.tm_sec as u32,
        )
    }
}

/// Shell-style pattern match: `*`, `?` and `[...]` (with `!`/`^` negation
/// and ranges); `*` also matches `/`, as in Info-ZIP.
pub fn wildmatch(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|i| wildmatch(rest, &name[i..])),
        Some((b'?', rest)) => !name.is_empty() && wildmatch(rest, &name[1..]),
        Some((b'[', rest)) => {
            let Some((&c, name_rest)) = name.split_first() else {
                return false;
            };
            let (negate, mut set) = match rest.first() {
                Some(b'!') | Some(b'^') => (true, &rest[1..]),
                _ => (false, rest),
            };
            let mut matched = false;
            let mut first = true;
            loop {
                match set {
                    [] => return false, // no closing ]
                    [b']', tail @ ..] if !first => {
                        set = tail;
                        break;
                    }
                    [lo, b'-', hi, tail @ ..] if *hi != b']' => {
                        matched |= *lo <= c && c <= *hi;
                        set = tail;
                    }
                    [x, tail @ ..] => {
                        matched |= *x == c;
                        set = tail;
                    }
                }
                first = false;
            }
            matched != negate && wildmatch(set, name_rest)
        }
        Some((&p, rest)) => name.first() == Some(&p) && wildmatch(rest, &name[1..]),
    }
}

/// Dies quietly on a closed pipe (`unzip -l x.zip | head`) like C tools
/// do, rather than panicking in println!.
pub fn default_sigpipe() {
    // SAFETY: restores the default disposition of one signal.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
