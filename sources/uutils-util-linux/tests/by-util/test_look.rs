// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use uutests::new_ucmd;

const WORDS: &str = "Apple\napple\napplesauce\napply\nbanana\ndon't\ndonut\n";

#[test]
fn test_prefix() {
    let ts = uutests::util::TestScenario::new(uutests::util_name!());
    ts.fixtures.write("w", WORDS);
    ts.ucmd()
        .args(&["appl", "w"])
        .succeeds()
        .stdout_is("apple\napplesauce\napply\n");
}

#[test]
fn test_not_found() {
    let ts = uutests::util::TestScenario::new(uutests::util_name!());
    ts.fixtures.write("w", WORDS);
    ts.ucmd()
        .args(&["cherry", "w"])
        .fails()
        .code_is(1)
        .no_output();
}

#[test]
fn test_fold_and_dictionary() {
    let ts = uutests::util::TestScenario::new(uutests::util_name!());
    // Sorted the way -d and -f compare (as `sort -df` does).
    ts.fixtures
        .write("w", "Apple\napple\napply\ndon't\ndonut\n");
    ts.ucmd()
        .args(&["-f", "APPLE", "w"])
        .succeeds()
        .stdout_is("Apple\napple\n");
    ts.ucmd()
        .args(&["-d", "dont", "w"])
        .succeeds()
        .stdout_is("don't\n");
}

#[test]
fn test_terminate() {
    let ts = uutests::util::TestScenario::new(uutests::util_name!());
    ts.fixtures.write("w", WORDS);
    ts.ucmd()
        .args(&["-t", "l", "applz", "w"])
        .succeeds()
        .stdout_is("apple\napplesauce\napply\n");
}

#[test]
fn test_missing_file() {
    new_ucmd!()
        .args(&["a", "/nonexistent/words"])
        .fails()
        .code_is(2);
}
