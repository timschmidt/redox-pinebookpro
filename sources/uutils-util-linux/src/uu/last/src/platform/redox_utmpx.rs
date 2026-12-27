// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! The part of uucore's utmpx API that last uses, for Redox: uucore
//! leaves utmpx out there (the libc crate has none), so the records
//! (relibc's struct utmpx, written by login) are read from the file.

pub use time;

const RECORD_SIZE: usize = 400;
const USER_PROCESS: i16 = 7;

/// A login record.
#[derive(Clone, Copy)]
pub struct Utmpx {
    ut_type: i16,
    pid: i32,
    line: [u8; 32],
    user: [u8; 32],
    host: [u8; 256],
    tv_sec: i64,
    tv_usec: i64,
}

pub enum UtmpxRecord {
    Traditional(Box<Utmpx>),
}

fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

impl Utmpx {
    /// Parses relibc's struct utmpx: ut_type (0), ut_pid (4), ut_line
    /// (8), ut_id (40), ut_user (44), ut_host (76), ut_exit (332),
    /// ut_session (336), ut_tv (344).
    fn parse(b: &[u8]) -> Self {
        let i16_at = |o: usize| i16::from_ne_bytes([b[o], b[o + 1]]);
        let i32_at = |o: usize| i32::from_ne_bytes(b[o..o + 4].try_into().unwrap());
        let i64_at = |o: usize| i64::from_ne_bytes(b[o..o + 8].try_into().unwrap());
        Self {
            ut_type: i16_at(0),
            pid: i32_at(4),
            line: b[8..40].try_into().unwrap(),
            user: b[44..76].try_into().unwrap(),
            host: b[76..332].try_into().unwrap(),
            tv_sec: i64_at(344),
            tv_usec: i64_at(352),
        }
    }

    /// The records of `path`, oldest first.
    pub fn iter_all_records_from(path: &str) -> impl Iterator<Item = UtmpxRecord> {
        let data = std::fs::read(path).unwrap_or_default();
        data.chunks_exact(RECORD_SIZE)
            .map(|b| UtmpxRecord::Traditional(Box::new(Self::parse(b))))
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub fn user(&self) -> String {
        text(&self.user)
    }

    pub fn tty_device(&self) -> String {
        text(&self.line)
    }

    pub fn host(&self) -> String {
        text(&self.host)
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn is_user_process(&self) -> bool {
        !self.user().is_empty() && self.ut_type == USER_PROCESS
    }

    pub fn login_time(&self) -> time::OffsetDateTime {
        let nanos = i128::from(self.tv_sec) * 1_000_000_000 + i128::from(self.tv_usec) * 1_000;
        let offset = time::OffsetDateTime::now_local()
            .map_or(time::UtcOffset::UTC, time::OffsetDateTime::offset);
        time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
            .to_offset(offset)
    }
}
