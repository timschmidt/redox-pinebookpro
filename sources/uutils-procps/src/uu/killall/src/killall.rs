// This file is part of the uutils procps package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! killall: send a signal to processes by name (psmisc's interface).

use clap::{crate_version, Arg, ArgAction, Command};
use regex::RegexBuilder;
#[cfg(unix)]
use rustix::process::{kill_process, test_kill_process, Pid, Signal};
use std::io::{self, BufRead, Write};
use std::thread::sleep;
use std::time::Duration;
use uu_pgrep::process::{walk_process, ProcessInformation, RunState};
use uucore::error::{UResult, USimpleError};
use uucore::signals::{signal_by_name_or_value, ALL_SIGNALS};

/// The name killall matches: the program file name of the command line
/// (the kernel's short name when there is none).
fn process_name(p: &mut ProcessInformation) -> String {
    let first = p.cmdline.split_whitespace().next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or("");
    if base.is_empty() {
        p.name().unwrap_or_default()
    } else {
        base.to_string()
    }
}

/// Accepts the obsolete `-SIGNAL` form (`-9`, `-HUP`, `-SIGTERM`).
fn handle_obsolete(args: &mut [String]) {
    for arg in args.iter_mut().skip(1) {
        if let Some(signal) = arg.strip_prefix('-') {
            if signal.len() > 1 || signal.chars().all(|c| c.is_ascii_digit()) {
                let sig = signal.strip_prefix("SIG").unwrap_or(signal);
                if signal_by_name_or_value(sig).is_some() {
                    *arg = format!("--signal={sig}");
                }
            }
        }
    }
}

fn list_signals() {
    let names: Vec<&str> = ALL_SIGNALS
        .iter()
        .skip(1)
        .copied()
        .filter(|n| !n.is_empty())
        .collect();
    for line in names.chunks(16) {
        println!("{}", line.join(" "));
    }
}

#[cfg(unix)]
fn send(pid: usize, sig: Option<Signal>) -> io::Result<()> {
    let pid = Pid::from_raw(pid as i32).ok_or(io::ErrorKind::InvalidInput)?;
    match sig {
        Some(sig) => kill_process(pid, sig),
        None => test_kill_process(pid),
    }
    .map_err(|e| io::Error::from_raw_os_error(e.raw_os_error()))
}

/// Whether a process still runs: signal 0 still reaches a zombie (an
/// exited child its parent has not waited for yet), which counts as gone.
#[cfg(unix)]
fn alive(pid: usize) -> bool {
    send(pid, None).is_ok()
        && ProcessInformation::from_pid(pid)
            .and_then(|mut p| p.run_state())
            .is_ok_and(|state| !matches!(state, RunState::Zombie | RunState::Dead))
}

fn confirm(name: &str, pid: usize) -> bool {
    eprint!("Kill {name}({pid}) ? (y/N) ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).is_ok() && line.trim_start().starts_with(['y', 'Y'])
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let mut args = args.collect_ignore();
    handle_obsolete(&mut args);
    let matches = uu_app().try_get_matches_from(&args)?;

    if matches.get_flag("list") {
        list_signals();
        return Ok(());
    }

    let signal = match matches.get_one::<String>("signal") {
        Some(s) => {
            let s = s.strip_prefix("SIG").unwrap_or(s);
            signal_by_name_or_value(s)
                .ok_or_else(|| USimpleError::new(1, format!("{s}: unknown signal")))?
        }
        None => signal_by_name_or_value("TERM").unwrap(),
    };
    #[cfg(unix)]
    let sig = if signal == 0 {
        None
    } else {
        Some(
            Signal::from_named_raw(signal as i32)
                .ok_or_else(|| USimpleError::new(1, format!("{signal}: unknown signal")))?,
        )
    };
    let names: Vec<String> = matches
        .get_many::<String>("name")
        .map(|v| v.cloned().collect())
        .unwrap_or_default();
    if names.is_empty() {
        return Err(USimpleError::new(
            1,
            format!(
                "no process name given\nTry '{} --help' for more information.",
                uucore::util_name()
            ),
        ));
    }

    let ignore_case = matches.get_flag("ignore-case");
    let quiet = matches.get_flag("quiet");
    let verbose = matches.get_flag("verbose");
    let interactive = matches.get_flag("interactive");
    let use_regex = matches.get_flag("regexp");
    let user = match matches.get_one::<String>("user") {
        Some(u) => Some(match u.parse::<u32>() {
            Ok(uid) => uid,
            Err(_) => uucore::entries::usr2uid(u)
                .map_err(|_| USimpleError::new(1, format!("Cannot find user {u}")))?,
        }),
        None => None,
    };

    let patterns = names
        .iter()
        .map(|name| {
            let pattern = if use_regex {
                name.clone()
            } else {
                format!("^{}$", regex::escape(name))
            };
            RegexBuilder::new(&pattern)
                .case_insensitive(ignore_case)
                .build()
                .map_err(|e| USimpleError::new(1, format!("{name}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let our_pid = std::process::id() as usize;
    let mut processes: Vec<(String, ProcessInformation)> = walk_process()
        .filter(|p| p.pid != our_pid)
        .filter_map(|mut p| {
            if let Some(uid) = user {
                if p.euid().ok() != Some(uid) {
                    return None;
                }
            }
            Some((process_name(&mut p), p))
        })
        .collect();
    processes.sort_by_key(|(_, p)| p.pid);

    let mut killed_pids = Vec::new();
    let mut all_found = true;
    for (name, pattern) in names.iter().zip(&patterns) {
        let mut found = false;
        for (proc_name, p) in processes.iter().filter(|(n, _)| pattern.is_match(n)) {
            if killed_pids.contains(&p.pid) {
                found = true;
                continue;
            }
            if interactive && !confirm(proc_name, p.pid) {
                continue;
            }
            #[cfg(unix)]
            match send(p.pid, sig) {
                Ok(()) => {
                    found = true;
                    killed_pids.push(p.pid);
                    if verbose {
                        eprintln!("Killed {proc_name}({}) with signal {signal}", p.pid);
                    }
                }
                Err(e) => {
                    if !quiet {
                        eprintln!("{proc_name}({}): {e}", p.pid);
                    }
                }
            }
        }
        if !found {
            all_found = false;
            if !quiet {
                eprintln!("{name}: no process found");
            }
        }
    }

    #[cfg(unix)]
    if matches.get_flag("wait") && !killed_pids.is_empty() && sig.is_some() {
        // Like psmisc, give up when a signal no longer reaches a process
        // (it exited, or the pid is gone).
        while killed_pids.iter().any(|&pid| alive(pid)) {
            sleep(Duration::from_millis(100));
        }
    }
    if all_found {
        Ok(())
    } else {
        uucore::error::set_exit_code(1);
        Ok(())
    }
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about("Kills processes by name")
        .override_usage("killall [options] [-s SIGNAL | -SIGNAL] NAME...")
        .args_override_self(true)
        .arg(
            Arg::new("signal")
                .short('s')
                .long("signal")
                .value_name("SIGNAL")
                .help("send this signal instead of SIGTERM"),
        )
        .arg(
            Arg::new("exact")
                .short('e')
                .long("exact")
                .action(ArgAction::SetTrue)
                .help("require an exact match (always the case here)"),
        )
        .arg(
            Arg::new("ignore-case")
                .short('I')
                .long("ignore-case")
                .action(ArgAction::SetTrue)
                .help("case insensitive process name match"),
        )
        .arg(
            Arg::new("interactive")
                .short('i')
                .long("interactive")
                .action(ArgAction::SetTrue)
                .help("ask for confirmation before killing"),
        )
        .arg(
            Arg::new("list")
                .short('l')
                .long("list")
                .action(ArgAction::SetTrue)
                .help("list all known signal names"),
        )
        .arg(
            Arg::new("quiet")
                .short('q')
                .long("quiet")
                .action(ArgAction::SetTrue)
                .help("don't print complaints"),
        )
        .arg(
            Arg::new("regexp")
                .short('r')
                .long("regexp")
                .action(ArgAction::SetTrue)
                .help("interpret NAME as an extended regular expression"),
        )
        .arg(
            Arg::new("user")
                .short('u')
                .long("user")
                .value_name("USER")
                .help("kill only processes the user owns"),
        )
        .arg(
            Arg::new("verbose")
                .short('v')
                .long("verbose")
                .action(ArgAction::SetTrue)
                .help("report if the signal was successfully sent"),
        )
        .arg(
            Arg::new("wait")
                .short('w')
                .long("wait")
                .action(ArgAction::SetTrue)
                .help("wait for processes to die"),
        )
        .arg(
            Arg::new("name")
                .action(ArgAction::Append)
                .value_name("NAME"),
        )
}
