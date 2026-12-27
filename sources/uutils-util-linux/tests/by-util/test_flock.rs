// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::fs::File;
use std::os::unix::io::AsRawFd;
use uutests::{at_and_ucmd, new_ucmd};

fn hold(path: &std::path::Path, op: libc::c_int) -> File {
    let f = File::create(path).unwrap();
    assert_eq!(unsafe { libc::flock(f.as_raw_fd(), op) }, 0);
    f
}

#[test]
fn test_runs_command_with_its_status() {
    let (at, mut ucmd) = at_and_ucmd!();
    ucmd.args(&["lk", "sh", "-c", "echo hi; exit 3"])
        .fails()
        .code_is(3)
        .stdout_is("hi\n");
    assert!(at.file_exists("lk"));
}

#[test]
fn test_command_string() {
    new_ucmd!()
        .args(&["lk", "-c", "echo a b"])
        .succeeds()
        .stdout_is("a b\n");
}

#[test]
fn test_nonblock_conflict() {
    let (at, mut ucmd) = at_and_ucmd!();
    let _held = hold(&at.plus("lk"), libc::LOCK_EX);
    ucmd.args(&["-n", "lk", "echo", "ran"])
        .fails()
        .code_is(1)
        .no_stdout();
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-n", "-E", "9", "lk", "true"])
        .fails()
        .code_is(9);
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-w", "0.1", "lk", "true"])
        .fails()
        .code_is(1);
}

#[test]
fn test_shared_locks_coexist() {
    let (at, mut ucmd) = at_and_ucmd!();
    let _held = hold(&at.plus("lk"), libc::LOCK_SH);
    ucmd.args(&["-s", "-n", "lk", "true"]).succeeds();
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-x", "-n", "lk", "true"])
        .fails()
        .code_is(1);
}

#[test]
fn test_usage_errors() {
    new_ucmd!().fails().code_is(64);
    new_ucmd!().args(&["lk"]).fails().code_is(64);
    new_ucmd!().args(&["lk", "-c"]).fails().code_is(64);
    new_ucmd!().args(&["-q", "lk", "true"]).fails().code_is(64);
    new_ucmd!()
        .args(&["/nonexistent/lk", "true"])
        .fails()
        .code_is(66);
    new_ucmd!()
        .args(&["lk", "no-such-command-here"])
        .fails()
        .code_is(69);
}
