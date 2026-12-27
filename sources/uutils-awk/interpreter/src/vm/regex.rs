// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

// TODO: More regex helpers/utilities, otherwise merge into another module.

use std::{cell::RefCell, rc::Rc};

use hashbrown::HashMap;
use minrx::{BuildError, Regex, RegexBuilder};

use crate::ExecMode;

/// Compiled dynamic regexes (strings used as regexes), most programs use few.
const DYNAMIC_MAX: usize = 64;

/// Compiled dynamic regexes by source and mode.
type DynamicCache = HashMap<(Vec<u8>, bool), Rc<Regex>>;

thread_local! {
    static DYNAMIC: RefCell<DynamicCache> = RefCell::default();
}

/// The automaton for a dynamic regex source, compiled once.
pub fn dynamic(pattern: &[u8], mode: ExecMode) -> Result<Rc<Regex>, BuildError> {
    let key = (pattern.to_vec(), mode == ExecMode::Posix);
    if let Some(re) = DYNAMIC.with_borrow(|c| c.get(&key).cloned()) {
        return Ok(re);
    }
    let re = Rc::new(automaton(pattern, mode, false)?);
    DYNAMIC.with_borrow_mut(|c| {
        if c.len() >= DYNAMIC_MAX {
            c.clear();
        }
        c.insert(key, Rc::clone(&re));
    });
    Ok(re)
}

pub fn automaton(pattern: &[u8], mode: ExecMode, icase: bool) -> Result<Regex, BuildError> {
    match mode {
        // On POSIX mode, gawk does not enable brace compat or other extensions.
        // TODO: C-locale-dependant native encoding? Must test.
        ExecMode::Posix => RegexBuilder::new().case_insensitive(icase),
        _ => RegexBuilder::new()
            .case_insensitive(icase)
            .brace_compat(true)
            .bsd_extensions(true)
            .gnu_extensions(true),
    }
    .build(pattern)
}

use std::ops::Range;

use minrx::{MatchError, MatchOptions};

/// The leftmost-longest match at or after `pos`, with its groups (index 0 is
/// the whole match). `^` only matches at the start of `hay`.
pub fn captures_at(
    re: &Regex,
    hay: &[u8],
    pos: usize,
) -> Result<Option<Vec<Option<Range<usize>>>>, MatchError> {
    let opts = MatchOptions::new().not_bol(pos > 0);
    Ok(re.captures_with(&hay[pos..], opts)?.map(|caps| {
        caps.iter()
            .map(|m| m.map(|m| m.start + pos..m.end + pos))
            .collect()
    }))
}

/// Every match of `re` in `hay`, left to right, skipping an empty match
/// right after a previous match (as `gsub` does).
pub fn find_all(re: &Regex, hay: &[u8]) -> Result<Vec<Range<usize>>, MatchError> {
    let mut found = Vec::new();
    let mut pos = 0;
    let mut last_end = None;
    while pos <= hay.len() {
        let Some(caps) = captures_at(re, hay, pos)? else {
            break;
        };
        let m = caps[0].clone().expect("group 0 is the whole match");
        if m.is_empty() {
            if last_end != Some(m.start) {
                found.push(m.clone());
            }
            pos = m.start + 1;
        } else {
            pos = m.end;
            last_end = Some(m.end);
            found.push(m);
        }
    }
    Ok(found)
}

/// One part of a parsed replacement string.
enum Piece {
    Lit(Vec<u8>),
    Group(usize),
}

/// Parses a `sub`/`gsub` replacement: `&` is the match, and a run of
/// backslashes before `&` gives half as many backslashes, the `&` being
/// literal if the run is odd. Other backslashes are kept as they are.
fn sub_pieces(repl: &[u8]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut lit = Vec::new();
    let mut i = 0;
    while i < repl.len() {
        match repl[i] {
            b'\\' => {
                let run = repl[i..].iter().take_while(|&&c| c == b'\\').count();
                if repl.get(i + run) == Some(&b'&') {
                    lit.resize(lit.len() + run / 2, b'\\');
                    if run % 2 == 1 {
                        lit.push(b'&');
                    } else {
                        pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                        pieces.push(Piece::Group(0));
                    }
                    i += run + 1;
                } else {
                    lit.extend_from_slice(&repl[i..i + run]);
                    i += run;
                }
            }
            b'&' => {
                pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                pieces.push(Piece::Group(0));
                i += 1;
            }
            c => {
                lit.push(c);
                i += 1;
            }
        }
    }
    pieces.push(Piece::Lit(lit));
    pieces
}

/// Parses a `gensub` replacement: `&` and `\0` are the match, `\N` group N,
/// and a backslash before anything else stands for that character.
fn gensub_pieces(repl: &[u8]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut lit = Vec::new();
    let mut i = 0;
    while i < repl.len() {
        match (repl[i], repl.get(i + 1)) {
            (b'\\', Some(&d)) if d.is_ascii_digit() => {
                pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                pieces.push(Piece::Group((d - b'0') as usize));
                i += 2;
            }
            (b'\\', Some(&c)) => {
                lit.push(c);
                i += 2;
            }
            (b'&', _) => {
                pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                pieces.push(Piece::Group(0));
                i += 1;
            }
            (c, _) => {
                lit.push(c);
                i += 1;
            }
        }
    }
    pieces.push(Piece::Lit(lit));
    pieces
}

/// Which matches a substitution replaces.
#[derive(Clone, Copy)]
pub enum Which {
    All,
    /// The Nth one (1-based).
    Nth(usize),
}

/// Replaces matches of `re` in `hay`. Returns the new string and the number of
/// replacements. As in awk, an empty match right after a previous match is
/// not replaced.
pub fn substitute(
    re: &Regex,
    hay: &[u8],
    repl: &[u8],
    which: Which,
    gensub: bool,
) -> Result<(Vec<u8>, usize), MatchError> {
    let pieces = if gensub {
        gensub_pieces(repl)
    } else {
        sub_pieces(repl)
    };
    let mut out = Vec::with_capacity(hay.len());
    let mut count = 0;
    let mut seen = 0;
    let mut pos = 0;
    let mut copied = 0;
    let mut last_end = None;
    while pos <= hay.len() {
        let Some(caps) = captures_at(re, hay, pos)? else {
            break;
        };
        let m = caps[0].clone().expect("group 0 is the whole match");
        if m.is_empty() && last_end == Some(m.start) {
            // Step over one byte, which the final copy keeps.
            pos = m.start + 1;
            continue;
        }
        seen += 1;
        let replace = match which {
            Which::All => true,
            Which::Nth(n) => seen == n,
        };
        if replace {
            out.extend_from_slice(&hay[copied..m.start]);
            for piece in &pieces {
                match piece {
                    Piece::Lit(s) => out.extend_from_slice(s),
                    Piece::Group(g) => {
                        if let Some(Some(r)) = caps.get(*g) {
                            out.extend_from_slice(&hay[r.clone()]);
                        }
                    }
                }
            }
            copied = m.end;
            count += 1;
            if let Which::Nth(_) = which {
                break;
            }
        }
        if m.is_empty() {
            pos = m.start + 1;
        } else {
            pos = m.end;
            last_end = Some(m.end);
        }
    }
    out.extend_from_slice(&hay[copied..]);
    Ok((out, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(re: &str, repl: &str, hay: &str, which: Which, gensub: bool) -> (String, usize) {
        let re = automaton(re.as_bytes(), ExecMode::Gnu, false).unwrap();
        let (out, n) = substitute(&re, hay.as_bytes(), repl.as_bytes(), which, gensub).unwrap();
        (String::from_utf8(out).unwrap(), n)
    }

    // Expected values: LC_ALL=C gawk 5.3.2 (strings as the program sees them
    // at run time).
    #[test]
    fn empty_matches() {
        assert_eq!(
            sub("x*", "-", "abc", Which::All, false),
            ("-a-b-c-".into(), 4)
        );
        assert_eq!(
            sub("b*", "-", "abc", Which::All, false),
            ("-a-c-".into(), 3)
        );
        assert_eq!(sub("x*", "-", "", Which::All, false), ("-".into(), 1));
        assert_eq!(sub("^", "X", "abc", Which::All, false), ("Xabc".into(), 1));
        assert_eq!(sub("$", "X", "abc", Which::All, false), ("abcX".into(), 1));
        assert_eq!(sub("^a", "X", "aaa", Which::All, false), ("Xaa".into(), 1));
    }

    #[test]
    fn sub_replacement_backslashes() {
        let all = Which::All;
        assert_eq!(sub("l", "[&]", "hello", all, false).0, "he[l][l]o");
        assert_eq!(sub("l", r"\&", "hello", all, false).0, "he&&o");
        assert_eq!(sub("l", r"\\&", "hello", all, false).0, r"he\l\lo");
        assert_eq!(sub("l", r"\\\&", "hello", all, false).0, r"he\&\&o");
        assert_eq!(sub("l", r"\q", "hello", all, false).0, r"he\q\qo");
        assert_eq!(sub("l", r"\\q", "hello", all, false).0, r"he\\q\\qo");
        assert_eq!(sub("l", "a\\", "hello", all, false).0, r"hea\a\o");
        assert_eq!(
            sub("a", "b", "aaa", Which::Nth(1), false),
            ("baa".into(), 1)
        );
    }

    #[test]
    fn gensub_replacements() {
        let all = Which::All;
        assert_eq!(
            sub("(o+) (b)", r"<\2\1>", "foo bar", all, true).0,
            "f<boo>ar"
        );
        assert_eq!(sub("o", "0", "foooo", Which::Nth(2), true).0, "fo0oo");
        assert_eq!(
            sub("(a)(b)?", r"[\0|\1|\2]", "aab", all, true).0,
            "[a|a|][ab|a|b]"
        );
        assert_eq!(sub("b", r"\\&", "abc", all, true).0, r"a\bc");
        assert_eq!(sub("b", "&&", "abc", all, true).0, "abbc");
        assert_eq!(sub("x", r"\q", "axb", all, true).0, "aqb");
        assert_eq!(sub("(x)", r"\9", "axb", all, true).0, "ab");
    }
}
