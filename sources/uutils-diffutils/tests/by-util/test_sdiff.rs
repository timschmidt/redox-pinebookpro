// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

// The expected outputs are GNU sdiff 3.12's.

use uutests::{at_and_ts, new_ucmd};

const LEFT: &str = "a\nb\nb2\nc\nd\ne\nf\n";
const RIGHT: &str = "a\nB\nc\nd\nE\nf\ng\n";

const SIDE_BY_SIDE: &str = "a\t\t\ta\nb\t\t   |\tB\nb2\t\t   <\nc\t\t\tc\nd\t\t\td\n\
                            e\t\t   |\tE\nf\t\t\tf\n\t\t   >\tg\n";

#[test]
fn side_by_side_without_output() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-w", "40", "L", "R"])
        .run()
        .code_is(1)
        .stdout_is(SIDE_BY_SIDE)
        .no_stderr();
}

#[test]
fn sdiff_options_are_translated() {
    // -W is diff's -w (ignore all white space), -w the width.
    let (at, ts) = at_and_ts!();
    at.write("L", "a b\n");
    at.write("R", "ab\n");
    ts.ucmd()
        .args(&["-W", "-w", "20", "L", "R"])
        .succeeds()
        .stdout_is("a b\tab\n");
}

#[test]
fn merge_left_and_right() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-w", "40", "-o", "out", "L", "R"])
        .pipe_in("l\nr\nr\n")
        .run()
        .code_is(1)
        .stdout_is(
            "a\t\t\ta\nb\t\t   |\tB\nb2\t\t   <\n%c\t\t\tc\nd\t\t\td\n\
             e\t\t   |\tE\n%f\t\t\tf\n\t\t   >\tg\n%",
        )
        .no_stderr();
    assert_eq!(at.read("out"), "a\nb\nb2\nc\nd\nE\nf\ng\n");
}

#[test]
fn merge_silent_verbose_and_quit() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-w", "40", "-s", "-o", "out", "L", "R"])
        .pipe_in("v\nr\nl\nq\n")
        .run()
        .code_is(2)
        .stdout_is(
            "b\t\t   |\tB\nb2\t\t   <\n%%c\t\t\tc\nd\t\t\td\n\
             e\t\t   |\tE\n%f\t\t\tf\n\t\t   >\tg\n%",
        );
    assert_eq!(at.read("out"), "a\nB\nc\nd\ne\nf\n");
}

#[test]
fn merge_end_of_input_is_quit() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-o", "out", "L", "R"])
        .pipe_in("l\n")
        .run()
        .code_is(2);
    assert_eq!(at.read("out"), "a\nb\nb2\nc\nd\n");
}

#[test]
#[cfg(unix)]
fn merge_edit_with_headers_and_help() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-w", "40", "-o", "out", "L", "R"])
        .env("EDITOR", "cat")
        .pipe_in("ed\nx\ne\n2\n")
        .run()
        .code_is(1)
        .stdout_is(
            "a\t\t\ta\nb\t\t   |\tB\nb2\t\t   <\n%--- L 2,3\nb\nb2\n+++ R 2\nB\n\
             c\t\t\tc\nd\t\t\td\ne\t\t   |\tE\n%%f\t\t\tf\n\t\t   >\tg\n%",
        )
        .stderr_contains("ed:\tEdit then use both versions, each decorated with a header.\n");
    assert_eq!(
        at.read("out"),
        "a\n--- L 2,3\nb\nb2\n+++ R 2\nB\nc\nd\nf\ng\n"
    );
}

#[test]
#[cfg(unix)]
fn merge_editor_failure() {
    let (at, ts) = at_and_ts!();
    at.write("L", LEFT);
    at.write("R", RIGHT);
    ts.ucmd()
        .args(&["-o", "out", "L", "R"])
        .env("EDITOR", "false")
        .pipe_in("eb\n")
        .run()
        .code_is(2)
        .stderr_contains("subsidiary program \u{2018}false\u{2019} failed (exit status 1)");
    assert_eq!(at.read("out"), "a\n");
}

#[test]
fn identical_files_merge() {
    let (at, ts) = at_and_ts!();
    at.write("A", "x\ny\n");
    ts.ucmd()
        .args(&["-o", "out", "A", "A"])
        .succeeds()
        .stdout_is("x\t\t\t\t\t\t\t\tx\ny\t\t\t\t\t\t\t\ty\n");
    assert_eq!(at.read("out"), "x\ny\n");
}

#[test]
fn directories_with_output() {
    let (at, ts) = at_and_ts!();
    at.mkdir("d");
    ts.ucmd()
        .args(&["-o", "out", "d", "d"])
        .run()
        .code_is(2)
        .stderr_contains("both files to be compared are directories");
}

#[test]
fn operand_errors() {
    new_ucmd!()
        .arg("a")
        .run()
        .code_is(2)
        .stderr_contains("missing operand after \u{2018}a\u{2019}");
    new_ucmd!()
        .args(&["a", "b", "c"])
        .run()
        .code_is(2)
        .stderr_contains("extra operand \u{2018}c\u{2019}");
}
