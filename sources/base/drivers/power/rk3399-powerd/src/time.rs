//! Minimal proleptic Gregorian calendar conversions (UTC).

use std::fmt;

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix time of 00:00:00 UTC on the given date. Days past the end of a
/// month simply carry into the next month.
pub fn civil_to_epoch(y: i64, m: u32, d: u32) -> i64 {
    days_from_civil(y, m, d) * 86400
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

impl DateTime {
    pub fn from_epoch(t: i64) -> Self {
        let days = t.div_euclid(86400);
        let secs = t.rem_euclid(86400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year,
            month,
            day,
            hour: (secs / 3600) as u32,
            min: ((secs % 3600) / 60) as u32,
            sec: (secs % 60) as u32,
        }
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hour, self.min, self.sec
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        assert_eq!(civil_to_epoch(1970, 1, 1), 0);
        assert_eq!(civil_to_epoch(2000, 3, 1), 951_868_800);
        // Nov 31 carries into Dec 1.
        assert_eq!(civil_to_epoch(2026, 11, 31), civil_to_epoch(2026, 12, 1));
        let t = civil_to_epoch(2026, 12, 9) + 12 * 3600 + 34 * 60 + 56;
        assert_eq!(DateTime::from_epoch(t).to_string(), "2026-12-09T12:34:56Z");
        assert_eq!(
            DateTime::from_epoch(951_782_400).to_string(),
            "2000-02-29T00:00:00Z"
        );
    }
}
