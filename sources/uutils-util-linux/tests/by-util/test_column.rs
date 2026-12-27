// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

// spell-checker:ignore fillrows

use uutests::{at_and_ucmd, new_ucmd};

const LIST: &str = "a\nbb\nccc\ndddd\neeeee\nf\ng\nhhhhhhhhh\ni\n";

#[test]
fn test_fill_columns() {
    new_ucmd!()
        .args(&["-c", "40"])
        .pipe_in(LIST)
        .succeeds()
        .stdout_is("a\t\tf\nbb\t\tg\nccc\t\thhhhhhhhh\ndddd\t\ti\neeeee\n");
}

#[test]
fn test_fill_rows() {
    new_ucmd!()
        .args(&["-x", "-c", "40"])
        .pipe_in(LIST)
        .succeeds()
        .stdout_is("a\t\tbb\nccc\t\tdddd\neeeee\t\tf\ng\t\thhhhhhhhh\ni\n");
}

#[test]
fn test_use_spaces() {
    new_ucmd!()
        .args(&["-S", "1", "-c", "40"])
        .pipe_in(LIST)
        .succeeds()
        .stdout_is("a         dddd      g\nbb        eeeee     hhhhhhhhh\nccc       f         i\n");
}

#[test]
fn test_table() {
    new_ucmd!()
        .arg("-t")
        .pipe_in("a b  c\nxx  y z\n\nlong-entry 1 2 3\n")
        .succeeds()
        .stdout_is("a           b  c  \nxx          y  z  \nlong-entry  1  2  3\n");
}

#[test]
fn test_table_separators() {
    new_ucmd!()
        .args(&["-t", "-s:", "-o", "|"])
        .pipe_in("a:b::c\nxx:y:z\n")
        .succeeds()
        .stdout_is("a |b| |c\nxx|y|z|\n");
}

#[test]
fn test_table_columns() {
    new_ucmd!()
        .args(&["-t", "-N", "x,y,z", "-O", "z,x", "-R", "y"])
        .pipe_in("a b c\nd e f\n")
        .succeeds()
        .stdout_is("z  x  y\nc  a  b\nf  d  e\n");
    new_ucmd!()
        .args(&["-t", "-N", "x,y,z", "-H", "2", "-d"])
        .pipe_in("a b c\nd e f\n")
        .succeeds()
        .stdout_is("a  c\nd  f\n");
    new_ucmd!()
        .args(&["-t", "-R", "9"])
        .pipe_in("a b c\n")
        .fails()
        .code_is(1)
        .stderr_contains("undefined column name '9'");
}

#[test]
fn test_table_limit_and_empty_lines() {
    new_ucmd!()
        .args(&["-t", "-l", "2"])
        .pipe_in("a b c d\ne f g h i\n")
        .succeeds()
        .stdout_is("a  b c d\ne  f g h i\n");
    new_ucmd!()
        .args(&["-t", "-L"])
        .pipe_in("a b\n\nc d\n")
        .succeeds()
        .stdout_is("a  b\n   \nc  d\n");
}

#[test]
fn test_json() {
    new_ucmd!()
        .args(&["-J", "-N", "x,y"])
        .pipe_in("a\n\"q\" \\x\n")
        .succeeds()
        .stdout_is(
            "{\n   \"table\": [\n      {\n         \"x\": \"a\",\n         \"y\": null\n      \
             },{\n         \"x\": \"\\\"q\\\"\",\n         \"y\": \"\\\\x\"\n      }\n   ]\n}\n",
        );
    new_ucmd!().arg("-J").pipe_in("a\n").fails().code_is(1);
}

#[test]
fn test_files() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("one", "x\n");
    ucmd.args(&["one", "missing"])
        .fails()
        .code_is(1)
        .stdout_is("x\n")
        .stderr_contains("missing: No such file or directory");
}
