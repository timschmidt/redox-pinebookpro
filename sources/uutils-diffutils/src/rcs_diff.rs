// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

//! The RCS format (`-n`, `--rcs`): `dN M` deletes M lines from line N,
//! `aN M` adds the M lines that follow after line N of the from-file.

use std::io::Write;

use crate::params::Params;
use crate::utils::comparison_lines_inclusive;

pub fn diff(expected: &[u8], actual: &[u8], params: &Params) -> Vec<u8> {
    // Lines keep their newline, so a last line without one differs from the
    // same line with one, and is written as it is.
    let expected_lines = comparison_lines_inclusive(expected, params);
    let actual_lines = comparison_lines_inclusive(actual, params);
    let mut output = Vec::new();
    // Line number in the from-file of the last line before the current hunk,
    // and the lines the hunk deletes and adds.
    let mut line_expected = 0;
    let mut deleted: Vec<&[u8]> = Vec::new();
    let mut added: Vec<&[u8]> = Vec::new();
    // -I: a change whose lines all match a pattern is left out.
    let ignorable = |deleted: &[&[u8]], added: &[&[u8]]| {
        !params.ignore_matching_lines.is_empty()
            && deleted.iter().chain(added).all(|line| {
                let line = line.strip_suffix(b"\n").unwrap_or(line);
                params
                    .ignore_matching_lines
                    .iter()
                    .any(|p| p.is_match(line))
            })
    };
    let mut flush = |line_expected: usize, deleted: &mut Vec<&[u8]>, added: &mut Vec<&[u8]>| {
        if ignorable(deleted, added) {
            deleted.clear();
            added.clear();
            return;
        }
        let deleted_count = deleted.len();
        if deleted_count > 0 {
            writeln!(
                output,
                "d{} {deleted_count}",
                line_expected - deleted_count + 1
            )
            .unwrap();
        }
        if !added.is_empty() {
            writeln!(output, "a{line_expected} {}", added.len()).unwrap();
            for line in added.drain(..) {
                output.extend_from_slice(line);
            }
        }
        deleted.clear();
    };
    for result in diff::slice(&expected_lines, &actual_lines) {
        match result {
            diff::Result::Left(line) => {
                line_expected += 1;
                deleted.push(line.raw);
            }
            diff::Result::Right(line) => added.push(line.raw),
            diff::Result::Both(..) => {
                if !deleted.is_empty() || !added.is_empty() {
                    flush(line_expected, &mut deleted, &mut added);
                }
                line_expected += 1;
            }
        }
    }
    flush(line_expected, &mut deleted, &mut added);
    if params.brief && !output.is_empty() {
        return b"\0".to_vec();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    #[rstest]
    #[case::identical("a\nb\n", "a\nb\n", "")]
    #[case::change("a\nb\nc\n", "a\nB\nc\n", "d2 1\na2 1\nB\n")]
    #[case::add_at_start_and_end("a\nb\n", "x\na\nb\ny\n", "a0 1\nx\na2 1\ny\n")]
    #[case::delete_at_start_and_end("x\na\nb\ny\n", "a\nb\n", "d1 1\nd4 1\n")]
    #[case::delete_run("a\nb\nc\nd\n", "a\nd\n", "d2 2\n")]
    #[case::gains_newline("last", "last\n", "d1 1\na1 1\nlast\n")]
    #[case::loses_newline("last\n", "last", "d1 1\na1 1\nlast")]
    fn rcs(#[case] from: &str, #[case] to: &str, #[case] expected: &str) {
        let output = diff(from.as_bytes(), to.as_bytes(), &Params::default());
        assert_eq!(String::from_utf8(output).unwrap(), expected);
    }
}
