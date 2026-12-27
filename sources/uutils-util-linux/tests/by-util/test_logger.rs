// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use uutests::new_ucmd;

#[test]
fn test_stderr_no_act() {
    new_ucmd!()
        .args(&["--no-act", "-s", "-t", "uutest", "hello", "world"])
        .succeeds()
        .no_stdout()
        .stderr_is("uutest: hello world\n");
}

#[test]
fn test_stdin_lines() {
    new_ucmd!()
        .args(&["--no-act", "-s", "-t", "t"])
        .pipe_in("one\n\ntwo\n")
        .succeeds()
        .stderr_is("t: one\nt: two\n");
}

#[test]
fn test_bad_priority() {
    new_ucmd!()
        .args(&["--no-act", "-p", "user.bogus", "x"])
        .fails()
        .code_is(1)
        .stderr_contains("unknown priority name");
}
