// `strftime` implementation.
//
// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/strftime.html>.

use alloc::{string::String, vec::Vec};
use core::fmt;

use super::tm;
use crate::{
    c_str::CStr,
    casting::{CCharPtrToU8, U8PtrToCCharPtr},
    platform::{
        self, WriteByte,
        types::{c_char, c_int, size_t},
    },
};

// We use the langinfo constants
use crate::header::langinfo::{
    ABDAY_1,
    ABMON_1,
    AM_STR,
    DAY_1,
    MON_1,
    PM_STR,
    // TODO : other constants if needed
    nl_item,
    nl_langinfo,
};

/// A helper that calls `nl_langinfo(item)` and converts the returned pointer
/// into a `&str`. If it fails or is null, returns an empty string "".
unsafe fn langinfo_to_str(item: nl_item) -> &'static str {
    use core::ffi::CStr;

    let ptr = unsafe { nl_langinfo(item) };
    if ptr.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().unwrap_or_default()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/strftime.html>.
///
/// Formats time data according to the given `format` string.
///
/// Use `langinfo` for locale-based day/month names,
/// but still hard-codes other aspects of the "C" locale (like numeric/date
/// formats) and ignores `%E` / `%O` variations.
pub unsafe fn strftime<W: WriteByte>(w: &mut W, format: *const c_char, t: *const tm) -> size_t {
    /// Helper that actually parses the format string and writes output.
    pub unsafe fn inner_strftime<W: WriteByte>(
        w: &mut W,
        mut format: *const c_char,
        t: *const tm,
    ) -> bool {
        macro_rules! w {
            (byte $b:expr) => {{
                if w.write_u8($b).is_err() {
                    return false;
                }
            }};
            (char $chr:expr) => {{
                if w.write_char($chr).is_err() {
                    return false;
                }
            }};
            (recurse $fmt:expr) => {{
                let mut tmp = String::with_capacity($fmt.len() + 1);
                tmp.push_str($fmt);
                tmp.push('\0');

                if unsafe { !inner_strftime(w, U8PtrToCCharPtr::cast_mut(tmp.as_ptr()), t) } {
                    return false;
                }
            }};
            ($str:expr) => {{
                if w.write_str($str).is_err() {
                    return false;
                }
            }};
            ($fmt:expr, $($args:expr),+) => {{
                // Could use write!() if we didn't need the exact count
                if write!(w, $fmt, $($args),+).is_err() {
                    return false;
                }
            }};
        }

        while unsafe { *format } != 0 {
            // If the character isn't '%', just copy it out.
            if unsafe { CCharPtrToU8::from_const(format) } != b'%' {
                w!(byte unsafe { CCharPtrToU8::from_const(format) });
                format = unsafe { format.add(1) };
                continue;
            }

            // Skip '%'
            format = unsafe { format.add(1) };

            // An optional flag and minimum field width (POSIX '0' and '+',
            // GNU '_', '-' and '^'), as in "%4Y" or "%+6Y": the conversion
            // is formatted on its own and then padded. They were rejected
            // (strftime returned 0).
            // A '+' with no width or conversion letter after it is the
            // date(1) conversion %+ (as on BSD and musl), not a flag.
            let mut flag = 0;
            if let c @ (b'_' | b'-' | b'0' | b'+' | b'^' | b'#') =
                unsafe { CCharPtrToU8::from_const(format) }
            {
                let next = unsafe { CCharPtrToU8::from_const(format.add(1)) };
                if c != b'+' || next.is_ascii_alphanumeric() {
                    flag = c;
                    format = unsafe { format.add(1) };
                }
            }
            let mut width = None;
            while let c @ b'0'..=b'9' = unsafe { CCharPtrToU8::from_const(format) } {
                width = Some(width.unwrap_or(0usize).saturating_mul(10) + usize::from(c - b'0'));
                format = unsafe { format.add(1) };
            }
            if flag != 0 || width.is_some() {
                let mut spec = String::from("%");
                let mut c = unsafe { CCharPtrToU8::from_const(format) };
                if c == b'E' || c == b'O' {
                    spec.push(char::from(c));
                    format = unsafe { format.add(1) };
                    c = unsafe { CCharPtrToU8::from_const(format) };
                }
                if c == 0 {
                    return false;
                }
                spec.push(char::from(c));
                spec.push('\0');
                let mut buf = ByteBuf(Vec::new());
                if unsafe { !inner_strftime(&mut buf, U8PtrToCCharPtr::cast_mut(spec.as_ptr()), t) } {
                    return false;
                }
                for b in pad_field(buf.0, flag, width, c) {
                    w!(byte b);
                }
                format = unsafe { format.add(1) };
                continue;
            }

            // POSIX says '%E' and '%O' can modify numeric formats for locales,
            // but we ignore them in this minimal "C" locale approach.
            if unsafe { CCharPtrToU8::from_const(format) } == b'E'
                || unsafe { CCharPtrToU8::from_const(format) } == b'O'
            {
                format = unsafe { format.add(1) };
            }

            match unsafe { CCharPtrToU8::from_const(format) } {
                // Literal '%'
                b'%' => w!(byte b'%'),

                // Newline and tab expansions
                b'n' => w!(byte b'\n'),
                b't' => w!(byte b'\t'),

                // Abbreviated weekday name: %a
                b'a' => {
                    // `ABDAY_1 + tm_wday` is the correct langinfo ID for abbreviated weekdays
                    let s = unsafe { langinfo_to_str(ABDAY_1 + (*t).tm_wday as usize) };
                    w!(s);
                }

                // Full weekday name: %A
                b'A' => {
                    // `DAY_1 + tm_wday` is the correct langinfo ID for full weekdays
                    let s = unsafe { langinfo_to_str(DAY_1 + (*t).tm_wday as usize) };
                    w!(s);
                }

                // Abbreviated month name: %b or %h
                b'b' | b'h' => {
                    let s = unsafe { langinfo_to_str(ABMON_1 + (*t).tm_mon as usize) };
                    w!(s);
                }

                // Full month name: %B
                b'B' => {
                    let s = unsafe { langinfo_to_str(MON_1 + (*t).tm_mon as usize) };
                    w!(s);
                }

                // Century: %C
                // (It was 21 for 2001-2099: tm_year / 100 rounded up, + 19.)
                b'C' => w!("{:02}", (unsafe { (*t).tm_year } + 1900).div_euclid(100)),

                // Day of month: %d
                b'd' => w!("{:02}", unsafe { (*t).tm_mday }),

                // %D => same as %m/%d/%y
                b'D' => w!(recurse "%m/%d/%y"),

                // Day of month, space-padded: %e
                b'e' => w!("{:2}", unsafe { (*t).tm_mday }),

                // ISO 8601 date: %F => %Y-%m-%d
                b'F' => w!(recurse "%Y-%m-%d"),

                // Hour (00-23): %H
                b'H' => w!("{:02}", unsafe { (*t).tm_hour }),

                // Hour (01-12): %I
                b'I' => w!("{:02}", (unsafe { (*t).tm_hour } + 12 - 1) % 12 + 1),

                // Day of year: %j
                b'j' => w!("{:03}", unsafe { (*t).tm_yday } + 1),

                // etc.
                b'k' => w!("{:2}", unsafe { (*t).tm_hour }),
                b'l' => w!("{:2}", (unsafe { (*t).tm_hour } + 12 - 1) % 12 + 1),
                b'm' => w!("{:02}", unsafe { (*t).tm_mon } + 1),
                b'M' => w!("{:02}", unsafe { (*t).tm_min }),

                // AM/PM (uppercase): %p
                b'p' => {
                    // Get "AM" / "PM" from langinfo
                    if unsafe { (*t).tm_hour } < 12 {
                        w!(unsafe { langinfo_to_str(AM_STR) });
                    } else {
                        w!(unsafe { langinfo_to_str(PM_STR) });
                    }
                }

                // am/pm (lowercase): %P
                b'P' => {
                    // Convert the AM_STR / PM_STR to lowercase
                    if unsafe { (*t).tm_hour } < 12 {
                        let am = unsafe { langinfo_to_str(AM_STR) }.to_ascii_lowercase();
                        w!(&am);
                    } else {
                        let pm = unsafe { langinfo_to_str(PM_STR) }.to_ascii_lowercase();
                        w!(&pm);
                    }
                }

                // 12-hour clock with seconds + AM/PM: %r => %I:%M:%S %p
                b'r' => w!(recurse "%I:%M:%S %p"),

                // 24-hour clock without seconds: %R => %H:%M
                b'R' => w!(recurse "%H:%M"),

                // Seconds since the Epoch: %s => calls mktime() to convert tm to time_t
                b's' => w!("{}", unsafe { super::mktime(t.cast_mut()) }),

                // Seconds (00-60): %S (unchanged)
                b'S' => w!("{:02}", unsafe { (*t).tm_sec }),

                // 24-hour clock with seconds: %T => %H:%M:%S
                b'T' => w!(recurse "%H:%M:%S"),

                // Weekday (1-7, Monday=1): %u
                b'u' => w!("{}", (unsafe { (*t).tm_wday } + 7 - 1) % 7 + 1),

                // Sunday-based week of year: %U
                b'U' => w!(
                    "{:02}",
                    (unsafe { (*t).tm_yday } + 7 - unsafe { (*t).tm_wday }) / 7
                ),

                // ISO-8601 week of year
                b'V' => w!("{:02}", iso_week(unsafe { &*t }).1),

                // ISO-8601 week-based year: %G, and its last two digits: %g
                b'G' => w!("{}", iso_week(unsafe { &*t }).0),
                b'g' => w!("{:02}", iso_week(unsafe { &*t }).0.rem_euclid(100)),

                // Weekday (0-6, Sunday=0): %w
                b'w' => w!("{}", unsafe { (*t).tm_wday }),

                // Monday-based week of year: %W
                b'W' => w!(
                    "{:02}",
                    (unsafe { (*t).tm_yday } + 7 - (unsafe { (*t).tm_wday } + 6) % 7) / 7
                ),

                // Date and time in the C locale: %c
                b'c' => w!(recurse "%a %b %e %H:%M:%S %Y"),

                // US format date: %m/%d/%y.
                b'x' => w!(recurse "%m/%d/%y"),

                // US format time: %H:%M:%S
                b'X' => w!(recurse "%T"),

                // Last two digits of year: %y
                // The year's last two digits, 00 to 99 also before 1900
                // (tm_year % 100 gave "-1" for 1899).
                b'y' => w!("{:02}", (unsafe { (*t).tm_year } + 1900).rem_euclid(100)),

                // Full year: %Y
                b'Y' => w!("{}", unsafe { (*t).tm_year } + 1900),

                // Timezone offset: %z
                b'z' => {
                    let offset = unsafe { (*t).tm_gmtoff };
                    let (sign, offset) = if offset < 0 {
                        ('-', -offset)
                    } else {
                        ('+', offset)
                    };
                    let mins = offset.div_euclid(60);
                    let min = mins.rem_euclid(60);
                    let hour = mins.div_euclid(60);
                    w!("{}{:02}{:02}", sign, hour, min)
                }

                // Timezone name: %Z
                b'Z' => w!(
                    "{}",
                    unsafe { CStr::from_ptr((*t).tm_zone) }.to_str().unwrap()
                ),

                // Date+time+TZ: %+
                b'+' => w!(recurse "%a %b %d %T %Z %Y"),

                // Unrecognized format specifier => fail
                _ => return false,
            }

            // Move past the format specifier
            format = unsafe { format.add(1) };
        }
        true
    }

    // Wrap the writer in a CountingWriter to return how many bytes were written.
    let mut cw = platform::CountingWriter::new(w);
    if unsafe { !inner_strftime(&mut cw, format, t) } {
        return 0;
    }
    cw.written
}

struct ByteBuf(Vec<u8>);

impl fmt::Write for ByteBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

impl WriteByte for ByteBuf {
    fn write_u8(&mut self, byte: u8) -> fmt::Result {
        self.0.push(byte);
        Ok(())
    }
}

/// Applies a strftime flag and minimum width to one formatted conversion.
fn pad_field(mut s: Vec<u8>, flag: u8, width: Option<usize>, conv: u8) -> Vec<u8> {
    let negative = s.first() == Some(&b'-');
    let digits = &s[usize::from(negative)..];
    let numeric = !digits.is_empty() && digits.iter().all(|b| b.is_ascii_digit() || *b == b' ');

    // '-' and '_': no padding, or spaces in place of zeros.
    if numeric && (flag == b'-' || flag == b'_') {
        let len = s.len();
        let start = usize::from(negative);
        let first = s[start..]
            .iter()
            .position(|&b| b != b'0' && b != b' ')
            .map_or(s.len() - 1, |i| start + i);
        s.drain(start..first);
        if flag == b'_' {
            let pad = len - s.len();
            s.splice(0..0, core::iter::repeat_n(b' ', pad));
        }
    }
    if flag == b'^' {
        s.make_ascii_uppercase();
    }
    let Some(width) = width else {
        return s;
    };
    if flag == b'-' {
        return s;
    }

    // '+': a year wider than its usual digits gets a sign.
    let year_digits = match conv {
        b'Y' | b'G' => Some(4),
        b'C' => Some(2),
        b'F' => Some(10),
        _ => None,
    };
    if flag == b'+'
        && !negative
        && year_digits.is_some_and(|usual| width.max(s.len()) > usual)
    {
        let mut out = Vec::with_capacity(width.max(s.len() + 1));
        out.push(b'+');
        out.extend(core::iter::repeat_n(b'0', width.saturating_sub(s.len() + 1)));
        out.extend_from_slice(&s);
        return out;
    }
    if s.len() >= width {
        return s;
    }
    let fill = match flag {
        b'_' => b' ',
        b'0' | b'+' => b'0',
        _ if numeric || year_digits.is_some() => b'0',
        _ => b' ',
    };
    let at = if fill == b'0' && negative { 1 } else { 0 };
    let pad = width - s.len();
    s.splice(at..at, core::iter::repeat_n(fill, pad));
    s
}

/// Number of ISO 8601 weeks (52 or 53) in the calendar year `year`.
///
/// ## Source
/// https://en.wikipedia.org/wiki/ISO_week_date
fn weeks_per_year(year: c_int) -> c_int {
    let p = |y: c_int| (y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)).rem_euclid(7);
    if p(year) == 4 || p(year - 1) == 3 { 53 } else { 52 }
}

/// ISO 8601 week-based year and week number (1-53) of `time`.
fn iso_week(time: &tm) -> (c_int, c_int) {
    let year = time.tm_year + 1900;
    // Monday = 0 .. Sunday = 6
    let wday = (time.tm_wday + 6).rem_euclid(7);
    let week = (time.tm_yday - wday + 10).div_euclid(7);
    if week < 1 {
        (year - 1, weeks_per_year(year - 1))
    } else if week > weeks_per_year(year) {
        (year + 1, 1)
    } else {
        (year, week)
    }
}
