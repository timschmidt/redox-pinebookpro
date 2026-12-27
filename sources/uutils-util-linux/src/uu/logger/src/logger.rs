// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! logger: enter messages into the system log, through the C library's
//! syslog() (logd's /scheme/log on Redox, /dev/log on Linux).

use std::ffi::CString;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

use clap::{crate_version, Arg, ArgAction, Command};
use uucore::error::{UResult, USimpleError};

// The libc crate defines these per system and not for every one (Redox);
// the values are the same everywhere.
const LOG_CRON: libc::c_int = 9 << 3;
const LOG_AUTHPRIV: libc::c_int = 10 << 3;
const LOG_FTP: libc::c_int = 11 << 3;

const FACILITIES: &[(&str, libc::c_int)] = &[
    ("kern", libc::LOG_KERN),
    ("user", libc::LOG_USER),
    ("mail", libc::LOG_MAIL),
    ("daemon", libc::LOG_DAEMON),
    ("auth", libc::LOG_AUTH),
    ("security", libc::LOG_AUTH),
    ("syslog", libc::LOG_SYSLOG),
    ("lpr", libc::LOG_LPR),
    ("news", libc::LOG_NEWS),
    ("uucp", libc::LOG_UUCP),
    ("cron", LOG_CRON),
    ("authpriv", LOG_AUTHPRIV),
    ("ftp", LOG_FTP),
    ("local0", libc::LOG_LOCAL0),
    ("local1", libc::LOG_LOCAL1),
    ("local2", libc::LOG_LOCAL2),
    ("local3", libc::LOG_LOCAL3),
    ("local4", libc::LOG_LOCAL4),
    ("local5", libc::LOG_LOCAL5),
    ("local6", libc::LOG_LOCAL6),
    ("local7", libc::LOG_LOCAL7),
];

const LEVELS: &[(&str, libc::c_int)] = &[
    ("emerg", libc::LOG_EMERG),
    ("panic", libc::LOG_EMERG),
    ("alert", libc::LOG_ALERT),
    ("crit", libc::LOG_CRIT),
    ("err", libc::LOG_ERR),
    ("error", libc::LOG_ERR),
    ("warning", libc::LOG_WARNING),
    ("warn", libc::LOG_WARNING),
    ("notice", libc::LOG_NOTICE),
    ("info", libc::LOG_INFO),
    ("debug", libc::LOG_DEBUG),
];

fn lookup(table: &[(&str, libc::c_int)], name: &str) -> Option<libc::c_int> {
    table
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

/// Parses -p's FACILITY.LEVEL, FACILITY, LEVEL or a number.
fn parse_priority(spec: &str) -> Option<libc::c_int> {
    if let Ok(n) = spec.parse::<libc::c_int>() {
        return (0..=191).contains(&n).then_some(n);
    }
    match spec.split_once('.') {
        Some((fac, lvl)) => Some(lookup(FACILITIES, fac)? | lookup(LEVELS, lvl)?),
        None => lookup(LEVELS, spec)
            .map(|l| libc::LOG_USER | l)
            .or_else(|| lookup(FACILITIES, spec).map(|f| f | libc::LOG_NOTICE)),
    }
}

struct Log {
    priority: libc::c_int,
    tag: String,
    stderr: bool,
    no_act: bool,
}

impl Log {
    fn send(&self, message: &str) {
        if message.is_empty() {
            return;
        }
        if self.stderr {
            eprintln!("{}: {}", self.tag, message);
        }
        if self.no_act {
            return;
        }
        // NUL bytes cannot pass through syslog(): drop them.
        let msg = CString::new(message.replace('\0', "")).unwrap_or_default();
        unsafe {
            libc::syslog(self.priority, c"%s".as_ptr(), msg.as_ptr());
        }
    }
}

fn default_tag() -> String {
    std::env::var("LOGNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "logger".into())
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let matches = uu_app().try_get_matches_from(args)?;

    let priority = match matches.get_one::<String>("priority") {
        Some(p) => parse_priority(p)
            .ok_or_else(|| USimpleError::new(1, format!("unknown priority name: {p}")))?,
        None => libc::LOG_USER | libc::LOG_NOTICE,
    };
    let tag = matches
        .get_one::<String>("tag")
        .cloned()
        .unwrap_or_else(default_tag);
    let log = Log {
        priority,
        tag: tag.clone(),
        stderr: matches.get_flag("stderr"),
        no_act: matches.get_flag("no-act"),
    };

    // openlog keeps the identity pointer: it must outlive every syslog().
    let ident = CString::new(tag).unwrap_or_default();
    let mut options = 0;
    if matches.get_flag("id") {
        options |= libc::LOG_PID;
    }
    if !log.no_act {
        unsafe { libc::openlog(ident.as_ptr(), options, priority & !7) };
    }

    let message: Vec<&String> = matches
        .get_many::<String>("message")
        .map(|v| v.collect())
        .unwrap_or_default();
    if !message.is_empty() {
        let text: Vec<&str> = message.iter().map(|s| s.as_str()).collect();
        log.send(&text.join(" "));
    } else {
        let reader: Box<dyn BufRead> = match matches.get_one::<String>("file") {
            Some(path) if path != "-" => {
                Box::new(BufReader::new(File::open(path).map_err(|e| {
                    USimpleError::new(1, format!("file {path}: {e}"))
                })?))
            }
            _ => Box::new(BufReader::new(io::stdin())),
        };
        for line in reader.lines() {
            log.send(&line?);
        }
    }

    if !log.no_act {
        unsafe { libc::closelog() };
    }
    Ok(())
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about("Enter messages into the system log.")
        .override_usage("logger [options] [<message>]")
        .infer_long_args(true)
        .arg(
            Arg::new("id")
                .short('i')
                .action(ArgAction::SetTrue)
                .help("log the logger command's PID"),
        )
        .arg(
            Arg::new("file")
                .short('f')
                .long("file")
                .value_name("file")
                .help("log the contents of this file"),
        )
        .arg(
            Arg::new("priority")
                .short('p')
                .long("priority")
                .value_name("prio")
                .help("mark given message with this priority"),
        )
        .arg(
            Arg::new("stderr")
                .short('s')
                .long("stderr")
                .action(ArgAction::SetTrue)
                .help("output message to standard error as well"),
        )
        .arg(
            Arg::new("tag")
                .short('t')
                .long("tag")
                .value_name("tag")
                .help("mark every line with this tag"),
        )
        .arg(
            Arg::new("no-act")
                .long("no-act")
                .action(ArgAction::SetTrue)
                .help("do everything except write the log"),
        )
        .arg(
            Arg::new("message")
                .action(ArgAction::Append)
                .value_name("message")
                .trailing_var_arg(true),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities() {
        assert_eq!(parse_priority("user.notice"), Some(libc::LOG_USER | 5));
        assert_eq!(parse_priority("local3.err"), Some(libc::LOG_LOCAL3 | 3));
        assert_eq!(parse_priority("warning"), Some(libc::LOG_USER | 4));
        assert_eq!(parse_priority("daemon"), Some(libc::LOG_DAEMON | 5));
        assert_eq!(parse_priority("13"), Some(13));
        assert_eq!(parse_priority("user.bogus"), None);
        assert_eq!(parse_priority("999"), None);
    }
}
