//! getdate: a date from the templates of `$DATEMSK`.

use alloc::{string::String, vec::Vec};
use core::ptr;

use crate::{
    c_str::CStr,
    fs::File,
    header::{fcntl::O_RDONLY, stdlib},
    io::Read,
    platform::types::{c_char, c_int, time_t},
    raw_cell::RawCell,
};

use super::{blank_tm, getdate_err, localtime_r, mktime, strptime::strptime, time, tm};

/// The struct tm getdate returns.
static GETDATE_TM: RawCell<tm> = RawCell::new(blank_tm());

/// A field strptime did not set.
const UNSET: c_int = c_int::MIN;

fn fail(code: c_int) -> *mut tm {
    unsafe { getdate_err = code };
    ptr::null_mut()
}

/// The templates of the file `$DATEMSK` names.
fn templates() -> Result<Vec<String>, c_int> {
    let Some(path) = stdlib::getenv_cstr(c"DATEMSK") else {
        return Err(1);
    };
    if path.to_bytes().is_empty() {
        return Err(1);
    }
    // Its status first, as glibc: a file that is not there is 3.
    let mut st = crate::header::sys_stat::stat::default();
    if unsafe { crate::header::sys_stat::stat(path.as_ptr(), &mut st) } < 0 {
        return Err(3);
    }
    if st.st_mode & crate::header::sys_stat::S_IFMT != crate::header::sys_stat::S_IFREG {
        return Err(4);
    }
    let mut file = File::open(path, O_RDONLY).map_err(|_| 2)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(|_| 5)?;
    let text = String::from_utf8(data).map_err(|_| 5)?;
    Ok(text
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/getdate.html>.
///
/// The first template that strptime matches with the whole string (but
/// trailing blanks) gives the fields; the rest are as POSIX says: no date
/// is today, or tomorrow when the time has passed; a weekday alone is the
/// next such day (today included); a month without a year is this year or,
/// when it has passed, next year; a missing day of the month is the first;
/// no time at all is the current time, and a missing part of one is 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getdate(string: *const c_char) -> *mut tm {
    if string.is_null() {
        return fail(8);
    }
    let templates = match templates() {
        Ok(t) => t,
        Err(code) => return fail(code),
    };

    let mut found = None;
    for template in templates {
        let mut fmt = template.into_bytes();
        fmt.push(0);
        let mut t = tm {
            tm_sec: UNSET,
            tm_min: UNSET,
            tm_hour: UNSET,
            tm_mday: UNSET,
            tm_mon: UNSET,
            tm_year: UNSET,
            tm_wday: UNSET,
            tm_yday: UNSET,
            ..blank_tm()
        };
        let end = unsafe { strptime(string, fmt.as_ptr().cast(), &mut t) };
        if end.is_null() {
            continue;
        }
        let rest = unsafe { CStr::from_ptr(end) }.to_bytes();
        if rest.iter().all(u8::is_ascii_whitespace) {
            found = Some(t);
            break;
        }
    }
    let Some(mut t) = found else {
        return fail(7);
    };

    let now_secs: time_t = unsafe { time(ptr::null_mut()) };
    let mut now = blank_tm();
    unsafe { localtime_r(&now_secs, &mut now) };

    let set = |v: c_int| v != UNSET;
    let has_date = set(t.tm_year) || set(t.tm_mon) || set(t.tm_mday);
    let has_time = set(t.tm_hour) || set(t.tm_min) || set(t.tm_sec);

    if has_time {
        for f in [&mut t.tm_hour, &mut t.tm_min, &mut t.tm_sec] {
            if *f == UNSET {
                *f = 0;
            }
        }
    } else {
        t.tm_hour = now.tm_hour;
        t.tm_min = now.tm_min;
        t.tm_sec = now.tm_sec;
    }

    if !has_date {
        t.tm_year = now.tm_year;
        t.tm_mon = now.tm_mon;
        t.tm_mday = now.tm_mday;
        if set(t.tm_wday) {
            // The next such weekday, today included.
            t.tm_mday += (t.tm_wday - now.tm_wday).rem_euclid(7);
        } else if has_time
            && (t.tm_hour, t.tm_min, t.tm_sec) <= (now.tm_hour, now.tm_min, now.tm_sec)
        {
            t.tm_mday += 1;
        }
    } else {
        if !set(t.tm_year) {
            t.tm_year = now.tm_year;
            if set(t.tm_mon) && t.tm_mon < now.tm_mon {
                t.tm_year += 1;
            }
        }
        if !set(t.tm_mon) {
            t.tm_mon = if set(t.tm_mday) { now.tm_mon } else { 0 };
        }
        if !set(t.tm_mday) {
            t.tm_mday = 1;
        }
    }

    let (year, mon, mday, hour, min, sec) = (t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec);
    t.tm_wday = 0;
    t.tm_yday = 0;
    t.tm_isdst = -1;
    if unsafe { mktime(&mut t) } == -1 {
        return fail(8);
    }
    // A date that mktime had to carry over (31 February) is invalid, but
    // for the days added above.
    if has_date && (t.tm_year, t.tm_mon, t.tm_mday) != (year, mon, mday)
        || has_time && (t.tm_hour, t.tm_min, t.tm_sec) != (hour, min, sec)
    {
        return fail(8);
    }
    let out = GETDATE_TM.as_mut_ptr();
    unsafe { *out = t };
    out
}
