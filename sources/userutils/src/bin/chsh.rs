//! chsh: change a user's login shell.
//!
//! Root changes any user's shell to any absolute path (with a warning when
//! /etc/shells does not list it). Another user changes only their own, to a
//! shell /etc/shells lists, after giving their password: the sudo daemon
//! (/scheme/sudo/chsh) checks both and writes /etc/passwd.

use std::env;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::exit;

use libredox::errno::{EINVAL, EPERM};
use libredox::flag::O_CLOEXEC;
use redox_users::{All, AllUsers, Config, get_uid};
use termion::input::TermRead;

const USAGE: &str = "Usage:
 chsh [options] [<username>]

Change your login shell.

Options:
 -s, --shell <shell>  specify login shell
 -l, --list-shells    print list of shells and exit

 -h, --help           display this help";

fn fail(msg: &str) -> ! {
    eprintln!("chsh: {msg}");
    exit(1);
}

fn main() {
    let mut shell = None;
    let mut login = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--shell" => {
                shell = Some(args.next().unwrap_or_else(|| {
                    eprintln!("chsh: option requires an argument -- 's'\n{USAGE}");
                    exit(1)
                }))
            }
            _ if arg.starts_with("--shell=") => shell = Some(arg["--shell=".len()..].to_string()),
            _ if arg.starts_with("-s") && arg.len() > 2 => shell = Some(arg[2..].to_string()),
            "-l" | "--list-shells" => {
                for s in userutils::shells() {
                    println!("{s}");
                }
                return;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            _ if arg.starts_with('-') && arg != "-" => {
                eprintln!("chsh: unrecognized option '{arg}'\n{USAGE}");
                exit(1);
            }
            _ if login.is_none() => login = Some(arg),
            _ => {
                eprintln!("chsh: too many arguments\n{USAGE}");
                exit(1);
            }
        }
    }

    let uid = get_uid().unwrap_or_else(|e| fail(&e.to_string()));
    let users = AllUsers::basic(Config::default()).unwrap_or_else(|e| fail(&e.to_string()));
    let user = match &login {
        Some(name) => users
            .get_by_name(name)
            .unwrap_or_else(|| fail(&format!("user \"{name}\" does not exist."))),
        None => users
            .get_by_id(uid)
            .unwrap_or_else(|| fail(&format!("you (user {uid}) don't exist."))),
    };
    let (name, user_id, old_shell) = (user.user.clone(), user.uid, user.shell.clone());
    drop(users); // Unlock /etc/passwd
    if uid != 0 && user_id != uid {
        fail("running UID doesn't match UID of user we're altering, shell change denied");
    }

    println!("Changing shell for {name}.");
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    // Another user's password first, as util-linux chsh asks.
    let auth = if uid != 0 {
        let file = libredox::call::open("/scheme/sudo/chsh", O_CLOEXEC, 0)
            .unwrap_or_else(|e| fail(&format!("cannot reach the sudo daemon: {e}")));
        print!("Password: ");
        stdout.flush().ok();
        let password = stdin.lock().read_passwd(&mut stdout).ok().flatten().unwrap_or_default();
        println!();
        match libredox::call::write(file, password.as_bytes()) {
            Ok(_) => {}
            Err(e) if e.errno() == EPERM => fail("Authentication failure"),
            Err(e) => fail(&e.to_string()),
        }
        Some(file)
    } else {
        None
    };

    let shell = shell.unwrap_or_else(|| {
        print!("New shell [{old_shell}]: ");
        stdout.flush().ok();
        let mut line = String::new();
        BufRead::read_line(&mut stdin.lock(), &mut line).ok();
        let line = line.trim();
        if line.is_empty() { old_shell.clone() } else { line.to_string() }
    });

    if shell == old_shell {
        println!("Shell not changed.");
        return;
    }
    if !shell.starts_with('/') {
        fail("shell must be a full path name");
    }
    match std::fs::metadata(&shell) {
        Ok(meta) if meta.is_file() && meta.permissions().mode() & 0o111 != 0 => {}
        Ok(meta) if meta.is_file() => fail(&format!("\"{shell}\" is not executable")),
        _ => fail(&format!("\"{shell}\" does not exist")),
    }
    if !userutils::listed_shell(&shell) {
        if uid != 0 {
            fail(&format!("\"{shell}\" is not listed in /etc/shells."));
        }
        eprintln!("chsh: Warning: \"{shell}\" is not listed in /etc/shells.");
    }

    match auth {
        Some(file) => match libredox::call::write(file, shell.as_bytes()) {
            Ok(_) => {}
            Err(e) if e.errno() == EINVAL => {
                fail(&format!("\"{shell}\" is not listed in /etc/shells."))
            }
            Err(e) => fail(&e.to_string()),
        },
        None => {
            let mut users = AllUsers::authenticator(Config::default().writeable(true))
                .unwrap_or_else(|e| fail(&e.to_string()));
            let user = users
                .get_mut_by_name(&name)
                .unwrap_or_else(|| fail(&format!("user \"{name}\" does not exist.")));
            user.shell = shell.clone();
            users.save().unwrap_or_else(|e| fail(&e.to_string()));
        }
    }
    println!("Shell changed.");
}
