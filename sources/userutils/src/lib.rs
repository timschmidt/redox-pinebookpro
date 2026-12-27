//! Redox OS user and group utilities.
//!
//! The `userutils` crate contains the utilities for dealing with users and groups in Redox OS.
//! They are heavily influenced by UNIX and are, when needed, tailored to specific Redox use cases.
//!
//! These implementations strive to be as simple as possible drawing particular
//! inspiration by BSD systems. They are indeed small, by choice.
//!
//! The included utilities are:
//!
//! - `id`: Displays user identity.
//! - `login`: Allows users to into the system.
//! - `passwd`: Allows users to modify their passwords.
//! - `su`: Allows users to substitute identity.
//! - `sudo`: Enables users to execute a command as another user.
//! - `whoami`: Display effective user ID.

use std::io::Result as IoResult;
use std::process::Command;

use libredox::call::{fchown, open};
use libredox::error::Result as SysResult;
use libredox::flag::{O_CLOEXEC, O_CREAT, O_DIRECTORY};
use redox_users::{All, AllGroups, Error, Result, User, auth};

pub mod utmp;

const DEFAULT_MODE: u16 = 0o700;

// Not the prettiest thing in the world, but some functionality here makes
// some of the utils much less gross
pub trait AllGroupsExt {
    fn add_user_to_groups(&mut self, login: &str, groups: Vec<&str>) -> Result<()>;
    fn remove_user_from_all_groups(&mut self, login: &str);
}

impl AllGroupsExt for AllGroups {
    // new_groups is a comma separated list of groupnames
    fn add_user_to_groups(&mut self, login: &str, new_groups: Vec<&str>) -> Result<()> {
        for groupname in new_groups {
            let group = match self.get_mut_by_name(groupname) {
                Some(group) => group,
                None => return Err(Error::UserNotFound),
            };
            group.users.push(login.to_string());
        }
        Ok(())
    }

    /// Remove a user from all groups of which they are a member
    fn remove_user_from_all_groups(&mut self, login: &str) {
        for group in self.iter_mut() {
            let op_pos = group.users.iter().position(|username| username == login);
            if let Some(indx) = op_pos {
                group.users.remove(indx);
            }
        }
    }
}

/// Runs a user's shell (`User::shell_cmd`) and waits for it.
///
/// Take the command and then drop the `AllUsers` it came from before
/// calling this: `AllUsers` keeps /etc/passwd and /etc/shadow open with a
/// shared lock, and holding that for the whole session made useradd,
/// usermod, passwd and chsh wait until the session ended.
///
/// # Examples
///
/// ```no_run
/// use redox_users::{All, AllUsers, Config};
///
/// let sys_users = AllUsers::basic(Config::default()).unwrap();
/// let command = sys_users.get_by_name("goyox86").unwrap().shell_cmd();
/// drop(sys_users);
/// userutils::spawn_shell(command).unwrap();
/// ```
pub fn spawn_shell(mut command: Command) -> IoResult<i32> {
    let mut child = command.spawn()?;
    match child.wait()?.code() {
        Some(code) => Ok(code),
        None => Ok(1),
    }
}

/// Runs a user's shell for a login session and waits for it, with login
/// records (utmpx) for its start and end. As with `spawn_shell`, drop the
/// `AllUsers` first.
pub fn spawn_login_shell(mut command: Command, user_name: &str) -> IoResult<i32> {
    let mut child = command.spawn()?;
    let line = utmp::terminal_line().unwrap_or_default();
    utmp::login(&line, user_name, child.id());
    let code = child.wait()?.code();
    utmp::logout(&line, child.id(), code);
    Ok(code.unwrap_or(1))
}

/// Creates a directory with 700 user:user permissions
pub fn create_user_dir<T>(user: &User<auth::Full>, dir: T) -> SysResult<()>
where
    T: AsRef<str> + std::convert::AsRef<[u8]>,
{
    let fd = open(dir, O_CREAT | O_DIRECTORY | O_CLOEXEC, DEFAULT_MODE)?;
    fchown(fd, user.uid as u32, user.gid as u32)?;
    Ok(())
}

/// The login shells, one absolute path per line of /etc/shells ('#'
/// starts a comment).
pub fn shells() -> Vec<String> {
    std::fs::read_to_string("/etc/shells")
        .unwrap_or_default()
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| line.starts_with('/'))
        .map(String::from)
        .collect()
}

/// Whether `shell` is a login shell of /etc/shells that a user may choose.
pub fn listed_shell(shell: &str) -> bool {
    shells().iter().any(|s| s == shell)
}
