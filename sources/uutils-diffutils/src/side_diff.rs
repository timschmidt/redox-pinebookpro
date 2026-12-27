// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

use core::cmp::{max, min};
use diff::Result;
use std::{io::Write, vec};
use unicode_width::UnicodeWidthStr;

use crate::params::Params;
use crate::utils::comparison_lines_inclusive;

const GUTTER_WIDTH_MIN: usize = 3;

struct CharIter<'a> {
    current: &'a [u8],
}

struct Config {
    sdiff_half_width: usize,
    sdiff_column_two_offset: usize,
    tab_size: usize,
    expanded: bool,
    separator_pos: usize,
}

impl<'a> From<&'a [u8]> for CharIter<'a> {
    fn from(value: &'a [u8]) -> Self {
        CharIter { current: value }
    }
}

impl<'a> Iterator for CharIter<'a> {
    // (bytes for the next char, visible width)
    type Item = (&'a [u8], usize);

    fn next(&mut self) -> Option<Self::Item> {
        let max = self.current.len().min(4);

        // We reached the end.
        if max == 0 {
            return None;
        }

        // Try to find the next utf-8 character, if present in the next 4 bytes.
        let mut index = 1;
        let mut view = &self.current[..index];
        let mut char = str::from_utf8(view);
        while char.is_err() {
            index += 1;
            if index > max {
                break;
            }
            view = &self.current[..index];
            char = str::from_utf8(view)
        }

        match char {
            Ok(c) => {
                self.current = self
                    .current
                    .get(view.len()..)
                    .unwrap_or(&self.current[0..0]);
                Some((view, UnicodeWidthStr::width(c)))
            }
            Err(_) => {
                // We did not find an utf-8 char within the next 4 bytes, return the single byte.
                self.current = &self.current[1..];
                Some((&view[..1], 1))
            }
        }
    }
}

impl Config {
    pub fn new(full_width: usize, tab_size: usize, expanded: bool) -> Self {
        // diff uses this calculation to calculate the size of a half line
        // based on the options passed (like -w, -t, etc.). It's actually
        // pretty useless, because we (actually) don't have any size modifiers
        // that can change this, however I just want to leave the calculate
        // here, since it's not very clear and may cause some confusion

        // As GNU diff: with -t, tab stops do not constrain the layout.
        let w = full_width as isize;
        let t = if expanded { 1 } else { tab_size as isize };
        let t_plus_g = t + GUTTER_WIDTH_MIN as isize;
        let unaligned_off = (w >> 1) + (t_plus_g >> 1) + (w & t_plus_g & 1);
        let off = unaligned_off - unaligned_off % t;
        let hw = if off <= GUTTER_WIDTH_MIN as isize || w <= off {
            0
        } else {
            max(0, min(off - GUTTER_WIDTH_MIN as isize, w - off)) as usize
        };
        let c2o = if hw != 0 { off as usize } else { w as usize };

        Self {
            expanded,
            sdiff_column_two_offset: c2o,
            tab_size,
            sdiff_half_width: hw,
            separator_pos: ((hw + c2o - 1) >> 1),
        }
    }
}

fn format_tabs_and_spaces<T: Write>(
    from: usize,
    to: usize,
    config: &Config,
    buf: &mut T,
) -> std::io::Result<()> {
    let expanded = config.expanded;
    let tab_size = config.tab_size;
    let mut current = from;

    if current > to {
        return Ok(());
    }

    if expanded {
        while current < to {
            buf.write_all(b" ")?;
            current += 1;
        }
        return Ok(());
    }

    while current + (tab_size - current % tab_size) <= to {
        let next_tab = current + (tab_size - current % tab_size);
        buf.write_all(b"\t")?;
        current = next_tab;
    }

    while current < to {
        buf.write_all(b" ")?;
        current += 1;
    }

    Ok(())
}

/// Writes the part of `line` that fits in `out_bound` columns and returns
/// the column reached, as GNU diff's `print_half_line`: `in_position` is
/// where the text would be, `out_position` how far it was written. `indent`
/// is the column of this half on the screen (for `\r`).
fn print_half_line<T: Write>(
    line: &[u8],
    indent: usize,
    out_bound: usize,
    config: &Config,
    out: &mut T,
) -> std::io::Result<usize> {
    let tab_size = config.tab_size;
    let mut in_position = 0;
    let mut out_position = 0;

    for (c, width) in CharIter::from(line) {
        match c {
            b"\t" => {
                let spaces = tab_size - in_position % tab_size;
                if in_position == out_position {
                    let mut tabstop = out_position + spaces;
                    if config.expanded {
                        tabstop = min(tabstop, out_bound);
                        while out_position < tabstop {
                            out.write_all(b" ")?;
                            out_position += 1;
                        }
                    } else if tabstop < out_bound {
                        out_position = tabstop;
                        out.write_all(b"\t")?;
                    }
                }
                in_position += spaces;
            }
            b"\r" => {
                out.write_all(b"\r")?;
                format_tabs_and_spaces(0, indent, config, out)?;
                in_position = 0;
                out_position = 0;
            }
            b"\x08" => {
                if in_position != 0 {
                    in_position -= 1;
                    if in_position < out_bound {
                        if out_position <= in_position {
                            // Make up for a tab suppressed past out_bound.
                            while out_position < in_position {
                                out.write_all(b" ")?;
                                out_position += 1;
                            }
                        } else {
                            out_position = in_position;
                            out.write_all(b"\x08")?;
                        }
                    }
                }
            }
            b"\n" => return Ok(out_position),
            b"\x0c" | b"\x0b" => {
                if in_position < out_bound {
                    out.write_all(c)?;
                }
            }
            _ if c.len() == 1 && (c[0] < b' ' || c[0] == 0x7f) => {
                // Other control characters take no column.
                if in_position < out_bound {
                    out.write_all(c)?;
                }
            }
            _ => {
                if in_position + width <= out_bound {
                    out.write_all(c)?;
                    out_position = in_position + width;
                }
                in_position += width;
            }
        }
    }
    Ok(out_position)
}

/// One output line, as GNU diff's `print_1sdiff_line`: the left line (if
/// any), the separator (unless it is a space), then the right line (if any)
/// from the second column.
fn print_sdiff_line<T: Write>(
    left: Option<&[u8]>,
    mut sep: u8,
    right: Option<&[u8]>,
    config: &Config,
    out: &mut T,
) -> std::io::Result<()> {
    let hw = config.sdiff_half_width;
    let c2o = config.sdiff_column_two_offset;
    let mut col = 0;
    let mut put_newline = false;

    if let Some(left) = left {
        put_newline |= left.last() == Some(&b'\n');
        col = print_half_line(left, 0, hw, config, out)?;
    }
    if sep != b' ' {
        format_tabs_and_spaces(col, config.separator_pos, config, out)?;
        col = config.separator_pos + 1;
        if sep == b'|' {
            let right_newline = right.is_some_and(|r| r.last() == Some(&b'\n'));
            if put_newline != right_newline {
                // Only one of the two lines ends with a newline.
                sep = if put_newline { b'/' } else { b'\\' };
            }
        }
        out.write_all(&[sep])?;
    }
    if let Some(right) = right {
        put_newline |= right.last() == Some(&b'\n');
        if right.first() != Some(&b'\n') {
            format_tabs_and_spaces(col, c2o, config, out)?;
            print_half_line(right, c2o, hw, config, out)?;
        }
    }
    if put_newline {
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// A part of the side by side comparison: a common line, or a change.
#[derive(Debug, PartialEq)]
pub enum Piece<'a> {
    /// A line of both files (equal, or equal as the options compare lines).
    Common { left: &'a [u8], right: &'a [u8] },
    /// Lines deleted from the first file and inserted from the second;
    /// `left_start` and `right_start` are the 1-based numbers of the first
    /// lines (the line before, if there are none).
    Change {
        left: Vec<&'a [u8]>,
        right: Vec<&'a [u8]>,
        left_start: usize,
        right_start: usize,
    },
}

/// Splits the comparison of the two files into common lines and changes.
pub fn pieces<'a>(from_file: &'a [u8], to_file: &'a [u8], params: &Params) -> Vec<Piece<'a>> {
    let mut left_lines = comparison_lines_inclusive(from_file, params);
    let mut right_lines = comparison_lines_inclusive(to_file, params);
    if left_lines.last().is_some_and(|l| l.raw.is_empty()) {
        left_lines.pop();
    }
    if right_lines.last().is_some_and(|l| l.raw.is_empty()) {
        right_lines.pop();
    }

    let mut pieces = Vec::new();
    let (mut left_no, mut right_no) = (0, 0);
    let mut left: Vec<&[u8]> = Vec::new();
    let mut right: Vec<&[u8]> = Vec::new();
    let flush = |pieces: &mut Vec<Piece<'a>>,
                 left: &mut Vec<&'a [u8]>,
                 right: &mut Vec<&'a [u8]>,
                 left_no: usize,
                 right_no: usize| {
        if left.is_empty() && right.is_empty() {
            return;
        }
        let start = |no: usize, len: usize| if len == 0 { no } else { no + 1 - len };
        pieces.push(Piece::Change {
            left_start: start(left_no, left.len()),
            right_start: start(right_no, right.len()),
            left: std::mem::take(left),
            right: std::mem::take(right),
        });
    };
    for result in diff::slice(&left_lines, &right_lines) {
        match result {
            Result::Left(line) => {
                left_no += 1;
                left.push(line.raw);
            }
            Result::Right(line) => {
                right_no += 1;
                right.push(line.raw);
            }
            Result::Both(l, r) => {
                flush(&mut pieces, &mut left, &mut right, left_no, right_no);
                left_no += 1;
                right_no += 1;
                pieces.push(Piece::Common {
                    left: l.raw,
                    right: r.raw,
                });
            }
        }
    }
    flush(&mut pieces, &mut left, &mut right, left_no, right_no);
    pieces
}

/// The side by side layout of lines, for the options in `params`.
pub struct Layout {
    config: Config,
    suppress_common_lines: bool,
    left_column: bool,
}

impl Layout {
    pub fn new(params: &Params) -> Self {
        Self {
            config: Config::new(params.width, params.tabsize, params.expand_tabs),
            suppress_common_lines: params.suppress_common_lines,
            left_column: params.left_column,
        }
    }

    /// Whether common lines are left out (sdiff's `s` and `v` commands).
    pub fn set_suppress_common_lines(&mut self, suppress: bool) {
        self.suppress_common_lines = suppress;
    }

    /// Prints a common line (nothing with `--suppress-common-lines`).
    pub fn print_common<T: Write>(
        &self,
        left: &[u8],
        right: &[u8],
        out: &mut T,
    ) -> std::io::Result<()> {
        if self.suppress_common_lines {
            Ok(())
        } else if self.left_column {
            print_sdiff_line(Some(left), b'(', None, &self.config, out)
        } else {
            print_sdiff_line(Some(left), b' ', Some(right), &self.config, out)
        }
    }

    /// Prints a change as GNU diff: the first deleted and inserted lines side
    /// by side with "|", the rest with "<" or ">".
    pub fn print_change<T: Write>(
        &self,
        left: &[&[u8]],
        right: &[&[u8]],
        out: &mut T,
    ) -> std::io::Result<()> {
        let paired = min(left.len(), right.len());
        for i in 0..paired {
            print_sdiff_line(Some(left[i]), b'|', Some(right[i]), &self.config, out)?;
        }
        for line in &left[paired..] {
            print_sdiff_line(Some(line), b'<', None, &self.config, out)?;
        }
        for line in &right[paired..] {
            print_sdiff_line(None, b'>', Some(line), &self.config, out)?;
        }
        Ok(())
    }
}

/// Writes the side by side diff of the two files to `output`. Returns an
/// empty vector when the files have no differences, else a non-empty one
/// (the caller only looks at that).
pub fn diff<T: Write>(
    from_file: &[u8],
    to_file: &[u8],
    output: &mut T,
    params: &Params,
) -> Vec<u8> {
    let pieces = pieces(from_file, to_file, params);
    let layout = Layout::new(params);
    let differs = pieces.iter().any(|p| matches!(p, Piece::Change { .. }));
    let result = pieces.iter().try_for_each(|piece| match piece {
        Piece::Common { left, right } => layout.print_common(left, right, output),
        Piece::Change { left, right, .. } => layout.print_change(left, right, output),
    });
    // A closed output (as with `| head`) ends the listing; the status still
    // says whether the files differ.
    let _ = result;

    if differs {
        vec![b'1']
    } else {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    const DEF_TAB_SIZE: usize = 4;

    use super::*;
    use rstest::rstest;

    mod format_tabs_and_spaces {
        use super::*;

        #[rstest]
        #[case::expanded_false(0, 5, false, b"\t ")]
        #[case::expanded_true(0, 5, true, b"     ")]
        #[case::from_greater_than_to(6, 5, false, b"")]
        #[case::from_non_zero_position(2, 7, false, b"\t   ")]
        #[case::multiple_full_tabs_needed(0, 12, false, b"\t\t\t")]
        #[case::uneven_tab_boundary_with_spaces(3, 10, false, b"\t\t  ")]
        #[case::expanded_true_with_offset(3, 9, true, b"      ")]
        #[case::exact_tab_boundary_from_midpoint(4, 8, false, b"\t")]
        #[case::mixed_tabs_and_spaces_edge_case(5, 9, false, b"\t ")]
        #[case::minimal_gap_with_tab(7, 8, false, b"\t")]
        #[case::expanded_false_with_tab_at_end(6, 8, false, b"\t")]
        fn format(
            #[case] from: usize,
            #[case] to: usize,
            #[case] expanded: bool,
            #[case] expected: &[u8],
        ) {
            let config = Config {
                sdiff_half_width: 60,
                tab_size: DEF_TAB_SIZE,
                expanded,
                sdiff_column_two_offset: 0,
                separator_pos: 0,
            };
            let mut buf = vec![];
            format_tabs_and_spaces(from, to, &config, &mut buf).unwrap();
            assert_eq!(buf, expected);
        }
    }

    mod diff {
        /*
        Probably this hole section should be refactored when complete sdiff
        arrives. I would say that these tests are more to document the
        behavior of the engine than to actually test whether it is right,
        because it is right, but right up to its limitations.
        */

        use super::*;

        fn generate_params() -> Params {
            Params {
                tabsize: 8,
                expand_tabs: false,
                width: 130,
                ..Default::default()
            }
        }

        /// Expected output: GNU diff 3.12, `diff -y -W 130`.
        #[rstest]
        #[case::equal_lines(b"equal", b"equal", b"equal\t\t\t\t\t\t\t\tequal", false)]
        #[case::different_lines(b"eq", b"ne", b"eq\t\t\t\t\t\t\t      |\tne", true)]
        #[case::added_line(b"", b"new line", b"\t\t\t\t\t\t\t      >\tnew line", true)]
        #[case::removed_line(b"old line", b"", b"old line\t\t\t\t\t\t      <", true)]
        #[case::multiple_changes(b"line1\nline2\nline3", b"line1\nmodified\nline4", b"line1\t\t\t\t\t\t\t\tline1\nline2\t\t\t\t\t\t\t      |\tmodified\nline3\t\t\t\t\t\t\t      |\tline4", true)]
        #[case::unicode_and_special_chars(
            b"\xc3\xa1\t\xe2\x82\xac",
            b"\xe2\x82\xac\t\xf0\x9f\x98\x8a",
            b"\xc3\xa1\t\xe2\x82\xac\t\t\t\t\t\t      |\t\xe2\x82\xac\t\xf0\x9f\x98\x8a",
            true
        )]
        #[case::mixed_whitespace(
            b"  \tspaces",
            b"\t\t tabs",
            b"  \tspaces\t\t\t\t\t\t      |\t\t\t tabs",
            true
        )]
        #[case::partially_matching_lines(
            b"match\nchange",
            b"match\nupdated",
            b"match\t\t\t\t\t\t\t\tmatch\nchange\t\t\t\t\t\t\t      |\tupdated",
            true
        )]
        #[case::interleaved_add_remove(b"A\nB\nC\nD", b"B\nX\nD\nY", b"A\t\t\t\t\t\t\t      <\nB\t\t\t\t\t\t\t\tB\nC\t\t\t\t\t\t\t      |\tX\nD\t\t\t\t\t\t\t      \\\tD\n\t\t\t\t\t\t\t      >\tY", true)]
        #[case::swapped_lines(b"1\n2\n3\n4", b"4\n3\n2\n1", b"1\t\t\t\t\t\t\t      |\t4\n2\t\t\t\t\t\t\t      <\n3\t\t\t\t\t\t\t\t3\n4\t\t\t\t\t\t\t      \\\t2\n\t\t\t\t\t\t\t      >\t1", true)]
        #[case::gap_between_changes(b"Start\nKeep1\nRemove\nKeep2\nEnd", b"Start\nNew1\nKeep1\nKeep2\nNew2\nEnd", b"Start\t\t\t\t\t\t\t\tStart\n\t\t\t\t\t\t\t      >\tNew1\nKeep1\t\t\t\t\t\t\t\tKeep1\nRemove\t\t\t\t\t\t\t      <\nKeep2\t\t\t\t\t\t\t\tKeep2\n\t\t\t\t\t\t\t      >\tNew2\nEnd\t\t\t\t\t\t\t\tEnd", true)]
        #[case::mixed_operations_complex(b"Same\nOld1\nSameMid\nOld2\nSameEnd", b"Same\nNew1\nSameMid\nNew2\nNew3\nSameEnd", b"Same\t\t\t\t\t\t\t\tSame\nOld1\t\t\t\t\t\t\t      |\tNew1\nSameMid\t\t\t\t\t\t\t\tSameMid\nOld2\t\t\t\t\t\t\t      |\tNew2\n\t\t\t\t\t\t\t      >\tNew3\nSameEnd\t\t\t\t\t\t\t\tSameEnd", true)]
        #[case::insert_remove_middle(b"Header\nContent1\nFooter", b"Header\nContent2\nFooter", b"Header\t\t\t\t\t\t\t\tHeader\nContent1\t\t\t\t\t\t      |\tContent2\nFooter\t\t\t\t\t\t\t\tFooter", true)]
        #[case::multiple_adjacent_changes(b"A\nB\nC\nD\nE", b"A\nX\nY\nD\nZ", b"A\t\t\t\t\t\t\t\tA\nB\t\t\t\t\t\t\t      |\tX\nC\t\t\t\t\t\t\t      |\tY\nD\t\t\t\t\t\t\t\tD\nE\t\t\t\t\t\t\t      |\tZ", true)]
        #[case::with_final_newlines(b"a\nb\nc\n", b"a\nB\nc\nd\n", b"a\t\t\t\t\t\t\t\ta\nb\t\t\t\t\t\t\t      |\tB\nc\t\t\t\t\t\t\t\tc\n\t\t\t\t\t\t\t      >\td\n", true)]
        fn output(
            #[case] from_file: &[u8],
            #[case] to_file: &[u8],
            #[case] expected: &[u8],
            #[case] differs: bool,
        ) {
            let params = generate_params();
            let mut output = vec![];
            let result = diff(from_file, to_file, &mut output, &params);
            assert_eq!(
                String::from_utf8_lossy(&output),
                String::from_utf8_lossy(expected)
            );
            assert_eq!(!result.is_empty(), differs);
        }

        // Regression for #269: the `-y` marker must sit at the gutter middle at any width.
        #[test]
        fn test_gutter_marker_column_wide_gutter() {
            let params = Params {
                tabsize: 8,
                expand_tabs: true,
                width: 40,
                ..Default::default()
            };
            let mut output = vec![];
            diff(b"aa\n", b"", &mut output, &params);
            let text = String::from_utf8(output).unwrap();
            let line = text.lines().next().unwrap();
            assert_eq!(
                line.find('<'),
                Some(19),
                "gutter marker '<' should be at column 19 for --width=40, got: {line:?}"
            );
        }

        #[test]
        fn test_empty_files() {
            let params = generate_params();
            let mut output = vec![];
            diff(b"", b"", &mut output, &params);
            assert_eq!(output, vec![]);
        }
    }

    mod config {
        use super::*;

        #[rstest]
        #[case::full_width_80_tab_4(80, 4, false, 37, 40, 38)]
        // (16 + 24 - 1) / 2 = 19.5
        #[case::full_width_40_tab_8(40, 8, true, 18, 22, 19)]
        #[case::full_width_30_tab_2(30, 2, false, 13, 16, 14)]
        #[case::small_width_10_tab_4(10, 4, false, 2, 8, 4)]
        #[case::minimal_width_3_tab_4(3, 4, false, 0, 3, 1)]
        #[case::odd_width_7_tab_3(7, 3, false, 1, 6, 3)]
        // `tab_size + GUTTER_WIDTH_MIN` must not overflow `isize`.
        #[case::max_tab_size(130, crate::params::MAX_TABSIZE, false, 0, 130, 64)]
        #[case::tab_size_larger_than_width(5, 10, false, 0, 5, 2)]
        fn new(
            #[case] full_width: usize,
            #[case] tab_size: usize,
            #[case] expanded: bool,
            #[case] half_width: usize,
            #[case] column_two_offset: usize,
            #[case] separator_pos: usize,
        ) {
            let config = Config::new(full_width, tab_size, expanded);
            assert_eq!(config.sdiff_half_width, half_width);
            assert_eq!(config.sdiff_column_two_offset, column_two_offset);
            assert_eq!(config.separator_pos, separator_pos);
        }
    }
}
