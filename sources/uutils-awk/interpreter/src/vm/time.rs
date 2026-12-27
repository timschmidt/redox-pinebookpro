// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! `systime`, `mktime` and `strftime`, on the C library's time zone handling.

use std::{
    mem::MaybeUninit,
    time::{SystemTime, UNIX_EPOCH},
};

unsafe extern "C" {
    fn tzset();
}

/// `PROCINFO["strftime"]`: the format `strftime()` uses without arguments.
pub(crate) const DEFAULT_FORMAT: &[u8] = b"%a %b %e %H:%M:%S %Z %Y";

pub(crate) fn systime() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// `mktime("YYYY MM DD HH MM SS [DST]")`: seconds since the epoch, or -1.
/// Out-of-range fields are normalized, as by the C `mktime`.
pub(crate) fn mktime(spec: &[u8], utc: bool) -> i64 {
    let mut fields = [0i64; 7];
    let mut n = 0;
    for word in spec
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty())
    {
        if n == fields.len() {
            return -1;
        }
        let Some(v) = std::str::from_utf8(word)
            .ok()
            .and_then(|w| w.parse::<i64>().ok())
        else {
            return -1;
        };
        fields[n] = v;
        n += 1;
    }
    if n < 6 {
        return -1;
    }
    let dst = if n == 7 { fields[6] } else { -1 };
    let as_int = |v: i64| libc::c_int::try_from(v).ok();
    let (Some(year), Some(month), Some(mday), Some(hour), Some(minute), Some(second), Some(isdst)) = (
        as_int(fields[0] - 1900),
        as_int(fields[1] - 1),
        as_int(fields[2]),
        as_int(fields[3]),
        as_int(fields[4]),
        as_int(fields[5]),
        as_int(dst),
    ) else {
        return -1;
    };
    if utc {
        return days_from_civil(i64::from(year) + 1900, i64::from(month) + 1, 1).map_or(
            -1,
            |days| {
                (days + i64::from(mday) - 1) * 86400
                    + i64::from(hour) * 3600
                    + i64::from(minute) * 60
                    + i64::from(second)
            },
        );
    }
    // SAFETY: an all-zero `tm` is valid; the fields used are set below.
    let mut tm: libc::tm = unsafe { MaybeUninit::zeroed().assume_init() };
    tm.tm_year = year;
    tm.tm_mon = month;
    tm.tm_mday = mday;
    tm.tm_hour = hour;
    tm.tm_min = minute;
    tm.tm_sec = second;
    tm.tm_isdst = isdst;
    // SAFETY: `tm` is a valid, initialized `struct tm`.
    #[allow(clippy::useless_conversion)]
    i64::from(unsafe { libc::mktime(&raw mut tm) })
}

/// Days since 1970-01-01 of a proleptic Gregorian date; the month may be out
/// of range (it carries into the year).
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let year = year.checked_add((month - 1).div_euclid(12))?;
    let month = (month - 1).rem_euclid(12) + 1;
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?.checked_add(doe - 719_468)
}

/// `strftime(format, timestamp, utc)`. Empty if the time cannot be
/// represented.
pub(crate) fn strftime(format: &[u8], timestamp: i64, utc: bool) -> Vec<u8> {
    // `time_t` may be narrower than 64 bits.
    #[allow(clippy::unnecessary_cast)]
    let t = timestamp as libc::time_t;
    #[allow(clippy::unnecessary_cast)]
    if t as i64 != timestamp {
        return Vec::new();
    }
    // SAFETY: an all-zero `tm` is valid; it is filled in below.
    let mut tm: libc::tm = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: both pointers are valid for the call.
    let ok = unsafe {
        if utc {
            !libc::gmtime_r(&raw const t, &raw mut tm).is_null()
        } else {
            tzset();
            !libc::localtime_r(&raw const t, &raw mut tm).is_null()
        }
    };
    if !ok || format.is_empty() {
        return Vec::new();
    }
    let Ok(cformat) = std::ffi::CString::new(format) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; 256.max(format.len() * 8)];
    loop {
        // SAFETY: `buf` is writable for its length; the format is
        // NUL-terminated; `tm` is initialized.
        let n = unsafe {
            libc::strftime(
                buf.as_mut_ptr().cast(),
                buf.len(),
                cformat.as_ptr(),
                &raw const tm,
            )
        };
        // 0 is also the length of an empty result: give up past 64 KiB.
        if n > 0 || buf.len() >= 65536 {
            buf.truncate(n);
            return buf;
        }
        buf.resize(buf.len() * 4, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        assert_eq!(mktime(b"1970 01 01 00 00 00", true), 0);
        assert_eq!(mktime(b"2024 1 1 0 0 0", true), 1_704_067_200);
        assert_eq!(mktime(b"2024 13 01 00 00 00", true), 1_735_689_600);
        assert_eq!(mktime(b"2000 03 01 00 00 -1", true), 951_868_799);
        assert_eq!(mktime(b"bad", true), -1);
        assert_eq!(mktime(b"2024 1 1 0 0", true), -1);
        assert_eq!(
            strftime(b"%Y-%m-%d %H:%M:%S", 86400 * 365, true),
            b"1971-01-01 00:00:00"
        );
        assert_eq!(strftime(b"", 0, true), b"");
    }
}
