// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

//! Output through line and group formats (`--old-line-format`,
//! `--changed-group-format`, ...), as GNU diff: each run of common lines is
//! an unchanged group, each change an old (deleted lines only), new (added
//! lines only) or changed group, and each group is written through its
//! format, whose `%<`, `%>` and `%=` write its lines through the line
//! formats.

use std::ffi::OsStr;

use crate::params::Params;
use crate::utils::comparison_lines_inclusive;

/// The formats in effect, with GNU diff's defaults for those not given.
struct Formats<'a> {
    old_line: &'a [u8],
    new_line: &'a [u8],
    unchanged_line: &'a [u8],
    old_group: Vec<u8>,
    new_group: Vec<u8>,
    changed_group: Vec<u8>,
    unchanged_group: Vec<u8>,
}

impl<'a> Formats<'a> {
    /// The formats given, or GNU diff's defaults: with -D NAME the groups
    /// are #ifdef blocks; otherwise an old or new group not given is
    /// written like a changed group if that is given, else as just its
    /// lines, and a changed group not given as the old group format then
    /// the new one.
    fn new(params: &'a Params) -> Self {
        let given =
            |format: &'a Option<std::ffi::OsString>| format.as_deref().map(OsStr::as_encoded_bytes);
        let line = |format| given(format).unwrap_or(b"%l\n");
        let formats = &params.formats;
        let (old_group, new_group, changed_group) = match &params.ifdef_name {
            // Group formats conflict with -D (see params), so only its own.
            Some(name) => {
                let name = name.as_encoded_bytes();
                (
                    [b"#ifndef ", name, b"\n%<#endif /* ! ", name, b" */\n"].concat(),
                    [b"#ifdef ", name, b"\n%>#endif /* ", name, b" */\n"].concat(),
                    [
                        b"#ifndef ",
                        name,
                        b"\n%<#else /* ",
                        name,
                        b" */\n%>#endif /* ",
                        name,
                        b" */\n",
                    ]
                    .concat(),
                )
            }
            None => {
                let changed = given(&formats.changed_group);
                let old = given(&formats.old_group).or(changed).unwrap_or(b"%<");
                let new = given(&formats.new_group).or(changed).unwrap_or(b"%>");
                let changed = changed.map_or_else(|| [old, new].concat(), <[u8]>::to_vec);
                (old.to_vec(), new.to_vec(), changed)
            }
        };
        Self {
            old_line: line(&formats.old_line),
            new_line: line(&formats.new_line),
            unchanged_line: line(&formats.unchanged_line),
            old_group,
            new_group,
            changed_group,
            unchanged_group: given(&formats.unchanged_group).unwrap_or(b"%=").to_vec(),
        }
    }
}

/// A group: its lines in each file and the number of the first of them (or
/// of the line it comes after, plus one, if it has none there).
struct Group<'l> {
    old: Vec<&'l [u8]>,
    new: Vec<&'l [u8]>,
    old_first: usize,
    new_first: usize,
}

impl Group<'_> {
    /// The value of a line number letter: `e` the line before the group,
    /// `f` its first line, `l` its last, `m` the line after it, `n` its
    /// number of lines, in the old file (in the new one in upper case).
    fn number(&self, letter: u8) -> Option<i64> {
        let (first, count) = if letter.is_ascii_lowercase() {
            (self.old_first, self.old.len())
        } else {
            (self.new_first, self.new.len())
        };
        let (first, count) = (first as i64, count as i64);
        Some(match letter.to_ascii_lowercase() {
            b'e' => first - 1,
            b'f' => first,
            b'l' => first + count - 1,
            b'm' => first + count,
            b'n' => count,
            _ => return None,
        })
    }
}

pub fn diff(expected: &[u8], actual: &[u8], params: &Params) -> (Vec<u8>, bool) {
    let formats = Formats::new(params);
    // Lines with their newline: a last line without one differs from the
    // same line with one, and %L writes a line as it is.
    let expected_lines = comparison_lines_inclusive(expected, params);
    let actual_lines = comparison_lines_inclusive(actual, params);
    let mut output = Vec::new();
    let mut differs = false;
    let mut group = Group {
        old: Vec::new(),
        new: Vec::new(),
        old_first: 1,
        new_first: 1,
    };
    let mut unchanged = true;
    let flush = |group: &mut Group, unchanged: bool, output: &mut Vec<u8>| {
        if group.old.is_empty() && group.new.is_empty() {
            return;
        }
        let template = match (unchanged, group.old.is_empty(), group.new.is_empty()) {
            (true, _, _) => &formats.unchanged_group,
            (false, false, true) => &formats.old_group,
            (false, true, false) => &formats.new_group,
            (false, _, _) => &formats.changed_group,
        };
        write_group(output, template, group, &formats);
        group.old_first += group.old.len();
        group.new_first += group.new.len();
        group.old.clear();
        group.new.clear();
    };
    for result in diff::slice(&expected_lines, &actual_lines) {
        let changed = !matches!(result, diff::Result::Both(..));
        // A change ends an unchanged group, a common line a change.
        if changed == unchanged {
            flush(&mut group, unchanged, &mut output);
            unchanged = !changed;
        }
        match result {
            diff::Result::Left(line) => group.old.push(line.raw),
            diff::Result::Right(line) => group.new.push(line.raw),
            diff::Result::Both(old, new) => {
                group.old.push(old.raw);
                group.new.push(new.raw);
            }
        }
        differs |= changed;
    }
    flush(&mut group, unchanged, &mut output);
    (output, differs)
}

/// Writes `group` through the group format `template`.
fn write_group(output: &mut Vec<u8>, template: &[u8], group: &Group, formats: &Formats) {
    let mut i = 0;
    while i < template.len() {
        if template[i] != b'%' || i + 1 == template.len() {
            output.push(template[i]);
            i += 1;
            continue;
        }
        let lines = |lines: &[&[u8]], first: usize, format: &[u8], output: &mut Vec<u8>| {
            for (k, line) in lines.iter().enumerate() {
                write_line(output, format, line, first + k);
            }
        };
        match template[i + 1] {
            b'<' => lines(&group.old, group.old_first, formats.old_line, output),
            b'>' => lines(&group.new, group.new_first, formats.new_line, output),
            b'=' => lines(&group.old, group.old_first, formats.unchanged_line, output),
            b'(' => {
                i = write_conditional(output, template, i, group, formats);
                continue;
            }
            _ => {
                i += 1 + write_common(output, &template[i + 1..], |letter| group.number(letter));
                continue;
            }
        }
        i += 2;
    }
}

/// Writes the conditional `%(A=B?THEN:ELSE)` starting at `template[start]`
/// and returns the index after it. A and B are numbers or line number
/// letters.
fn write_conditional(
    output: &mut Vec<u8>,
    template: &[u8],
    start: usize,
    group: &Group,
    formats: &Formats,
) -> usize {
    let body = &template[start + 2..];
    let operand = |text: &[u8]| -> Option<(i64, usize)> {
        match text.first()? {
            b'0'..=b'9' => {
                let len = text.iter().take_while(|b| b.is_ascii_digit()).count();
                let value = std::str::from_utf8(&text[..len]).ok()?.parse().ok()?;
                Some((value, len))
            }
            &letter => Some((group.number(letter)?, 1)),
        }
    };
    let parsed = (|| {
        let (a, len_a) = operand(body)?;
        let rest = body.get(len_a..)?.strip_prefix(b"=")?;
        let (b, len_b) = operand(rest)?;
        let rest = rest.get(len_b..)?.strip_prefix(b"?")?;
        let then_len = branch_len(rest, b':')?;
        let otherwise = &rest[then_len + 1..];
        let else_len = branch_len(otherwise, b')')?;
        let consumed = body.len() - otherwise.len() + else_len + 1;
        Some((a == b, &rest[..then_len], &otherwise[..else_len], consumed))
    })();
    match parsed {
        Some((equal, then, otherwise, consumed)) => {
            write_group(output, if equal { then } else { otherwise }, group, formats);
            start + 2 + consumed
        }
        None => {
            output.push(b'%');
            start + 1
        }
    }
}

/// The length of a conditional's branch, up to `end` outside any nested
/// conditional.
fn branch_len(text: &[u8], end: u8) -> Option<usize> {
    let mut depth = 0;
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'%' if text.get(i + 1) == Some(&b'(') => {
                depth += 1;
                i += 2;
                continue;
            }
            b'%' => {
                i += 2;
                continue;
            }
            b')' if depth > 0 => depth -= 1,
            c if c == end && depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Writes `line` (with its newline, if it has one) through the line format
/// `template`; `number` is its line number.
fn write_line(output: &mut Vec<u8>, template: &[u8], line: &[u8], number: usize) {
    let mut i = 0;
    while i < template.len() {
        if template[i] != b'%' || i + 1 == template.len() {
            output.push(template[i]);
            i += 1;
            continue;
        }
        match template[i + 1] {
            b'l' => output.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line)),
            b'L' => output.extend_from_slice(line),
            _ => {
                let value = |letter| (letter == b'n').then_some(number as i64);
                i += 1 + write_common(output, &template[i + 1..], value);
                continue;
            }
        }
        i += 2;
    }
}

/// Writes a directive both kinds of format have, given the text after its
/// `%`: `%%`, `%c'C'`, `%c'\OOO'`, or a number like `%5dn` whose letter
/// `value` knows. Returns how many bytes of `text` it took; one that is
/// none of these is written as it is.
fn write_common(output: &mut Vec<u8>, text: &[u8], value: impl Fn(u8) -> Option<i64>) -> usize {
    match text[0] {
        b'%' => {
            output.push(b'%');
            return 1;
        }
        b'c' if text.get(1) == Some(&b'\'') => {
            if let Some(end) = text[2..].iter().position(|&b| b == b'\'') {
                let quoted = &text[2..2 + end];
                let byte = match quoted {
                    [b'\\', octal @ ..] if !octal.is_empty() && octal.len() <= 3 => {
                        std::str::from_utf8(octal)
                            .ok()
                            .and_then(|o| u8::from_str_radix(o, 8).ok())
                    }
                    [byte] => Some(*byte),
                    _ => None,
                };
                if let Some(byte) = byte {
                    output.push(byte);
                    return 3 + end;
                }
            }
        }
        _ => {
            // [-0]* width? (.precision)? [doxX] letter
            let flags = text.iter().take_while(|b| matches!(b, b'-' | b'0')).count();
            let width_len = text[flags..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let mut end = flags + width_len;
            let mut precision = None;
            if text.get(end) == Some(&b'.') {
                let len = text[end + 1..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                precision = std::str::from_utf8(&text[end + 1..end + 1 + len])
                    .ok()
                    .map(|p| p.parse::<usize>().unwrap_or(0));
                end += 1 + len;
            }
            if let (Some(&conversion), Some(&letter)) = (text.get(end), text.get(end + 1)) {
                if let (true, Some(number)) = (b"doxX".contains(&conversion), value(letter)) {
                    let width = std::str::from_utf8(&text[flags..flags + width_len])
                        .ok()
                        .and_then(|w| w.parse::<usize>().ok())
                        .unwrap_or(0);
                    let flags = &text[..flags];
                    output.extend_from_slice(
                        format_number(number, conversion, flags, width, precision).as_bytes(),
                    );
                    return end + 2;
                }
            }
        }
    }
    output.push(b'%');
    0
}

/// A number as printf's `%[flags][width][.precision]conversion` writes it.
fn format_number(
    number: i64,
    conversion: u8,
    flags: &[u8],
    width: usize,
    precision: Option<usize>,
) -> String {
    let magnitude = number.unsigned_abs();
    let mut digits = match conversion {
        b'o' => format!("{magnitude:o}"),
        b'x' => format!("{magnitude:x}"),
        b'X' => format!("{magnitude:X}"),
        _ => magnitude.to_string(),
    };
    if let Some(precision) = precision {
        if digits.len() < precision {
            digits.insert_str(0, &"0".repeat(precision - digits.len()));
        }
    }
    let sign = if number < 0 { "-" } else { "" };
    let len = sign.len() + digits.len();
    if len >= width {
        return format!("{sign}{digits}");
    }
    let pad = width - len;
    if flags.contains(&b'-') {
        format!("{sign}{digits}{}", " ".repeat(pad))
    } else if flags.contains(&b'0') && precision.is_none() {
        format!("{sign}{}{digits}", "0".repeat(pad))
    } else {
        format!("{}{sign}{digits}", " ".repeat(pad))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    #[rstest]
    #[case(5, b'd', b"", 0, None, "5")]
    #[case(5, b'd', b"", 3, None, "  5")]
    #[case(5, b'd', b"-", 3, None, "5  ")]
    #[case(5, b'd', b"0", 3, None, "005")]
    #[case(255, b'x', b"", 0, None, "ff")]
    #[case(255, b'X', b"", 0, None, "FF")]
    #[case(8, b'o', b"", 0, None, "10")]
    #[case(7, b'd', b"", 4, Some(2), "  07")]
    #[case(-3, b'd', b"0", 4, None, "-003")]
    fn numbers(
        #[case] number: i64,
        #[case] conversion: u8,
        #[case] flags: &[u8],
        #[case] width: usize,
        #[case] precision: Option<usize>,
        #[case] expected: &str,
    ) {
        assert_eq!(
            format_number(number, conversion, flags, width, precision),
            expected
        );
    }
}
