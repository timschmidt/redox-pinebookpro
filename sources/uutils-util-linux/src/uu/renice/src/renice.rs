// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

// spell-checker:ignore (words) pgrp POSIXLY

use clap::{crate_version, Arg, ArgAction, Command};
use std::ffi::OsString;
#[cfg(not(unix))]
use uucore::error::USimpleError;
use uucore::error::{UResult, UUsageError};
use uucore::{format_usage, show_error};

const ABOUT: &str = "Alter the priority of running processes";
const USAGE: &str = "{} [-n|--priority|--relative] <priority> [-p|--pid] <pid>...
{} [-n|--priority|--relative] <priority> -g|--pgrp <pgid>...
{} [-n|--priority|--relative] <priority> -u|--user <user>...";

/// What the identifiers name, as for getpriority(2).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Which {
    Process,
    Group,
    User,
}

impl Which {
    fn description(self) -> &'static str {
        match self {
            Self::Process => "process ID",
            Self::Group => "process group ID",
            Self::User => "user ID",
        }
    }
}

/// How the given priority applies.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Absolute,
    Relative,
}

#[derive(Debug, PartialEq)]
struct Request {
    priority: i32,
    mode: Mode,
    targets: Vec<(Which, String)>,
}

/// Parse util-linux renice's arguments: the priority (bare, or after -n,
/// --priority or --relative) comes first; -p, -g and -u then say what the
/// following identifiers are, and may be repeated.
fn parse(args: &[String]) -> UResult<Request> {
    let mut args = args.iter();
    let mut mode = Mode::Absolute;
    let priority = match args.next().map(String::as_str) {
        None => return Err(UUsageError::new(1, "not enough arguments")),
        Some(opt @ ("-n" | "--priority" | "--relative")) => {
            if opt == "--relative" || (opt == "-n" && std::env::var_os("POSIXLY_CORRECT").is_some())
            {
                mode = Mode::Relative;
            }
            match args.next() {
                Some(value) => value.as_str(),
                None => return Err(UUsageError::new(1, "not enough arguments")),
            }
        }
        Some(value) => value,
    };
    let priority = priority
        .parse::<i32>()
        .map_err(|_| UUsageError::new(1, format!("invalid priority '{priority}'")))?;

    let mut which = Which::Process;
    let mut targets = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-p" | "--pid" => which = Which::Process,
            "-g" | "--pgrp" => which = Which::Group,
            "-u" | "--user" => which = Which::User,
            id => targets.push((which, id.to_string())),
        }
    }
    if targets.is_empty() {
        return Err(UUsageError::new(1, "not enough arguments"));
    }
    Ok(Request {
        priority,
        mode,
        targets,
    })
}

#[cfg(unix)]
fn prio_which(which: Which) -> libc::c_int {
    (match which {
        Which::Process => libc::PRIO_PROCESS,
        Which::Group => libc::PRIO_PGRP,
        Which::User => libc::PRIO_USER,
    }) as libc::c_int
}

/// The current priority of `who`: getpriority(2) may return -1 as a value,
/// so failure is told by errno.
#[cfg(unix)]
fn get_priority(which: Which, who: u32) -> std::io::Result<i32> {
    set_errno(0);
    // The casts suit the platforms' different `which` and `who` types.
    #[allow(clippy::useless_conversion)]
    let value = unsafe { libc::getpriority(prio_which(which) as _, who as _) };
    let err = std::io::Error::last_os_error();
    if value == -1 && err.raw_os_error().unwrap_or(0) != 0 {
        return Err(err);
    }
    Ok(value)
}

#[cfg(unix)]
fn set_priority(which: Which, who: u32, priority: i32) -> std::io::Result<()> {
    #[allow(clippy::useless_conversion)]
    if unsafe { libc::setpriority(prio_which(which) as _, who as _, priority) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "redox"))]
fn set_errno(value: i32) {
    unsafe { *libc::__errno_location() = value };
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "redox"))
))]
fn set_errno(value: i32) {
    unsafe { *libc::__error() = value };
}

/// The numeric id `id` names: a number, or for -u also a user name.
#[cfg(unix)]
fn resolve(which: Which, id: &str) -> Result<u32, String> {
    if which == Which::User {
        if let Ok(uid) = uucore::entries::usr2uid(id) {
            return Ok(uid);
        }
        return id.parse().map_err(|_| format!("unknown user {id}"));
    }
    id.parse()
        .map_err(|_| format!("bad {} value: {id}", which.description()))
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let args: Vec<OsString> = args.collect();
    // --help and --version only; everything else is parsed by hand, since
    // -p, -g and -u change how the identifiers after them are read.
    if args
        .iter()
        .skip(1)
        .any(|a| matches!(a.to_str(), Some("-h" | "--help" | "-V" | "--version")))
    {
        uu_app().try_get_matches_from(&args)?;
    }
    let args: Vec<String> = args
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let request = parse(&args)?;
    run(&request)
}

#[cfg(unix)]
fn run(request: &Request) -> UResult<()> {
    let mut failed = false;
    for (which, id) in &request.targets {
        let who = match resolve(*which, id) {
            Ok(who) => who,
            Err(message) => {
                show_error!("{message}");
                failed = true;
                continue;
            }
        };
        let old = match get_priority(*which, who) {
            Ok(old) => old,
            Err(e) => {
                show_error!(
                    "failed to get priority for {who} ({}): {}",
                    which.description(),
                    uucore::error::strip_errno(&e)
                );
                failed = true;
                continue;
            }
        };
        let new = match request.mode {
            Mode::Absolute => request.priority,
            Mode::Relative => old.saturating_add(request.priority),
        };
        let result = set_priority(*which, who, new).and_then(|()| get_priority(*which, who));
        match result {
            Ok(new) => println!(
                "{who} ({}) old priority {old}, new priority {new}",
                which.description()
            ),
            Err(e) => {
                show_error!(
                    "failed to set priority for {who} ({}): {}",
                    which.description(),
                    uucore::error::strip_errno(&e)
                );
                failed = true;
            }
        }
    }
    if failed {
        uucore::error::set_exit_code(1);
    }
    Ok(())
}

#[cfg(not(unix))]
fn run(_request: &Request) -> UResult<()> {
    Err(USimpleError::new(
        1,
        "renice is not supported on this platform",
    ))
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(format_usage(USAGE))
        .arg(
            Arg::new("priority")
                .short('n')
                .help(
                    "specify the nice value; with POSIXLY_CORRECT in the environment it is \
                     relative to the current priority, otherwise absolute",
                )
                .action(ArgAction::Set),
        )
        .arg(
            Arg::new("absolute")
                .long("priority")
                .help("specify the absolute nice value")
                .action(ArgAction::Set),
        )
        .arg(
            Arg::new("relative")
                .long("relative")
                .help("specify the relative nice value")
                .action(ArgAction::Set),
        )
        .arg(
            Arg::new("pid")
                .short('p')
                .long("pid")
                .help("interpret arguments as process ID (default)")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("pgrp")
                .short('g')
                .long("pgrp")
                .help("interpret arguments as process group ID")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("user")
                .short('u')
                .long("user")
                .help("interpret arguments as username or user ID")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("ids")
                .value_name("ID")
                .num_args(0..)
                .allow_hyphen_values(true),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn forms_of_the_priority() {
        let r = parse(&args(&["-n", "5", "-p", "12"])).unwrap();
        assert_eq!((r.priority, r.mode), (5, Mode::Absolute));
        let r = parse(&args(&["--relative", "-2", "12"])).unwrap();
        assert_eq!((r.priority, r.mode), (-2, Mode::Relative));
        let r = parse(&args(&["9", "12"])).unwrap();
        assert_eq!((r.priority, r.mode), (9, Mode::Absolute));
        let r = parse(&args(&["-3", "12"])).unwrap();
        assert_eq!(r.priority, -3);
    }

    #[test]
    fn which_applies_to_the_following_ids() {
        let r = parse(&args(&[
            "1", "10", "-g", "20", "21", "-u", "root", "-p", "30",
        ]))
        .unwrap();
        assert_eq!(
            r.targets,
            vec![
                (Which::Process, "10".into()),
                (Which::Group, "20".into()),
                (Which::Group, "21".into()),
                (Which::User, "root".into()),
                (Which::Process, "30".into()),
            ]
        );
    }

    #[test]
    fn errors() {
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["-n"])).is_err());
        assert!(parse(&args(&["-n", "x", "1"])).is_err());
        assert!(parse(&args(&["5"])).is_err());
    }
}
