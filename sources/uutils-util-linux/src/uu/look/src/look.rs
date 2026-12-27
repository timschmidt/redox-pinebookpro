// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! look: display lines of a sorted file that begin with a given string.

use std::fs;
use std::io::{self, Write};

use clap::{crate_version, Arg, ArgAction, Command};
use uucore::error::{UResult, USimpleError};

const WORDS: &[&str] = &["/usr/share/dict/words", "/usr/share/dict/web2"];

#[derive(Clone, Copy)]
struct Options {
    /// -d: compare only blanks and alphanumeric characters.
    dictionary: bool,
    /// -f: ignore case.
    fold: bool,
}

/// The bytes of `s` that take part in comparisons, in compared form.
fn key(s: &[u8], opts: Options) -> impl Iterator<Item = u8> + '_ {
    s.iter()
        .copied()
        .filter(move |c| !opts.dictionary || c.is_ascii_alphanumeric() || *c == b' ' || *c == b'\t')
        .map(move |c| if opts.fold { c.to_ascii_lowercase() } else { c })
}

/// Compares `line`'s start with `prefix` the way look does: Less or
/// Greater as the line sorts before or after lines with the prefix,
/// Equal when the line starts with it.
fn compare(prefix: &[u8], line: &[u8], opts: Options) -> std::cmp::Ordering {
    let mut l = key(line, opts);
    for p in key(prefix, opts) {
        match l.next() {
            None => return std::cmp::Ordering::Less,
            Some(c) if c == p => {}
            Some(c) => return c.cmp(&p),
        }
    }
    std::cmp::Ordering::Equal
}

fn lines(data: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = data.split(|&c| c == b'\n').collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let matches = uu_app().try_get_matches_from(args)?;

    let mut string = matches
        .get_one::<String>("string")
        .cloned()
        .unwrap_or_default()
        .into_bytes();
    let file = matches.get_one::<String>("file").cloned();
    // Without a file, look searches the word list with -d and -f on.
    let default_file = file.is_none();
    let opts = Options {
        dictionary: matches.get_flag("alphanum") || default_file,
        fold: matches.get_flag("ignore-case") || default_file,
    };
    if let Some(term) = matches.get_one::<String>("terminate") {
        let term = term.as_bytes().first().copied().unwrap_or(0);
        // The string ends with its first term character (inclusive).
        if let Some(pos) = string.iter().position(|&c| c == term) {
            string.truncate(pos + 1);
        }
    }

    let path = match file {
        Some(f) => f,
        None if matches.get_flag("alternative") => WORDS[1].to_string(),
        None => WORDS
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .map(|p| p.to_string())
            .unwrap_or_else(|| WORDS[0].to_string()),
    };
    let data = fs::read(&path).map_err(|e| USimpleError::new(2, format!("{}: {}", path, e)))?;
    let all = lines(&data);

    // Binary search for the first line that does not sort before the
    // string (the file is sorted), then print while lines match.
    let start = all.partition_point(|line| compare(&string, line, opts).is_lt());
    let mut out = io::stdout().lock();
    let mut found = false;
    for line in &all[start..] {
        if !compare(&string, line, opts).is_eq() {
            break;
        }
        found = true;
        out.write_all(line)?;
        out.write_all(b"\n")?;
    }
    if found {
        Ok(())
    } else {
        uucore::error::set_exit_code(1);
        Ok(())
    }
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about("Display lines beginning with a specified string.")
        .override_usage("look [options] <string> [<file>...]")
        .infer_long_args(true)
        .arg(
            Arg::new("alternative")
                .short('a')
                .long("alternative")
                .action(ArgAction::SetTrue)
                .help("use the alternative dictionary"),
        )
        .arg(
            Arg::new("alphanum")
                .short('d')
                .long("alphanum")
                .action(ArgAction::SetTrue)
                .help("compare only blanks and alphanumeric characters"),
        )
        .arg(
            Arg::new("ignore-case")
                .short('f')
                .long("ignore-case")
                .action(ArgAction::SetTrue)
                .help("ignore case differences when comparing"),
        )
        .arg(
            Arg::new("terminate")
                .short('t')
                .long("terminate")
                .value_name("char")
                .help("define the string-termination character"),
        )
        .arg(Arg::new("string").required(true).value_name("string"))
        .arg(Arg::new("file").value_name("file"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    const PLAIN: Options = Options {
        dictionary: false,
        fold: false,
    };

    #[test]
    fn compares_prefixes() {
        assert_eq!(compare(b"app", b"apple", PLAIN), Ordering::Equal);
        assert_eq!(compare(b"app", b"ap", PLAIN), Ordering::Less);
        assert_eq!(compare(b"app", b"aqua", PLAIN), Ordering::Greater);
        assert_eq!(compare(b"App", b"apple", PLAIN), Ordering::Greater);
        let fold = Options {
            dictionary: false,
            fold: true,
        };
        assert_eq!(compare(b"App", b"apple", fold), Ordering::Equal);
        let dict = Options {
            dictionary: true,
            fold: false,
        };
        assert_eq!(compare(b"dont", b"don't stop", dict), Ordering::Equal);
    }
}
