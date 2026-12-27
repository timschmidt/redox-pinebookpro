// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

// spell-checker:ignore optstring longoptions tcsh

use uutests::new_ucmd;

#[test]
fn test_short_options_permuted() {
    new_ucmd!()
        .args(&["-o", "ab:c::", "--", "-a", "-b", "x", "y", "-cZ", "z"])
        .succeeds()
        .stdout_is(" -a -b 'x' -c 'Z' -- 'y' 'z'\n");
}

#[test]
fn test_long_options() {
    new_ucmd!()
        .args(&["-o", "a", "-l", "foo,bar:,baz::", "--"])
        .args(&["--foo", "--bar=1", "--ba", "--baz", "q"])
        .fails()
        .code_is(1)
        .stdout_is(" --foo --bar '1' --baz '' -- 'q'\n")
        .stderr_contains("option '--ba' is ambiguous; possibilities: '--bar' '--baz'");
}

#[test]
fn test_long_abbreviation_and_optional() {
    new_ucmd!()
        .args(&["-o", "", "-l", "verbose,level::", "--", "--verb", "--level", "--level=3"])
        .succeeds()
        .stdout_is(" --verbose --level '' --level '3' --\n");
}

#[test]
fn test_quoting() {
    new_ucmd!()
        .args(&["-o", "a", "--", "it's", "a b", ""])
        .succeeds()
        .stdout_is(" -- 'it'\\''s' 'a b' ''\n");
    new_ucmd!()
        .args(&["-s", "tcsh", "-o", "a", "--", "a b!"])
        .succeeds()
        .stdout_is(" -- 'a'\\ 'b'\\!''\n");
    new_ucmd!()
        .args(&["-u", "-o", "a", "--", "-a", "x y"])
        .succeeds()
        .stdout_is(" -a -- x y\n");
}

#[test]
fn test_order_modes() {
    new_ucmd!()
        .args(&["-o", "+ab", "--", "x", "-a"])
        .succeeds()
        .stdout_is(" -- 'x' '-a'\n");
    new_ucmd!()
        .args(&["-o", "-ab", "--", "x", "-a", "y"])
        .succeeds()
        .stdout_is(" 'x' -a 'y' --\n");
}

#[test]
fn test_alternative() {
    new_ucmd!()
        .args(&["-a", "-o", "ab", "-l", "foo,bar:", "--", "-foo", "-bar=2", "-ab"])
        .succeeds()
        .stdout_is(" --foo --bar '2' -a -b --\n");
}

#[test]
fn test_compatibility_mode() {
    new_ucmd!()
        .args(&["ab", "-a", "-b", "c"])
        .succeeds()
        .stdout_is(" -a -b -- c\n");
}

#[test]
fn test_errors() {
    new_ucmd!()
        .args(&["-n", "prog", "-o", "ab:", "--", "-z", "-b"])
        .fails()
        .code_is(1)
        .stderr_is("prog: invalid option -- 'z'\nprog: option requires an argument -- 'b'\n");
    new_ucmd!()
        .args(&["-q", "-o", "a", "--", "-z"])
        .fails()
        .code_is(1)
        .no_stderr();
    new_ucmd!().arg("-x").fails().code_is(2);
    new_ucmd!().fails().code_is(2);
    new_ucmd!().args(&["-s", "fish", "-o", "a"]).fails().code_is(2);
}

#[test]
fn test_test_mode() {
    new_ucmd!().arg("-T").fails().code_is(4);
}
