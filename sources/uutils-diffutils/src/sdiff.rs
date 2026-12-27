// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

//! sdiff: side by side differences of two files, or with `-o` an
//! interactive merge of them, as GNU sdiff.

use crate::diff;
use crate::params::parse_params;
use crate::side_diff::{pieces, Layout, Piece};
use crate::utils::report_failure_to_read_input_file;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::iter::Peekable;
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = "Usage: {} [OPTION]... FILE1 FILE2
Side-by-side merge of differences between FILE1 and FILE2.

Mandatory arguments to long options are mandatory for short options too.
  -o, --output=FILE            operate interactively, sending output to FILE

  -i, --ignore-case            consider upper- and lower-case to be the same
  -E, --ignore-tab-expansion   ignore changes due to tab expansion
  -Z, --ignore-trailing-space  ignore white space at line end
  -b, --ignore-space-change    ignore changes in the amount of white space
  -W, --ignore-all-space       ignore all white space
  -B, --ignore-blank-lines     ignore changes whose lines are all blank
  -I, --ignore-matching-lines=RE  ignore changes all whose lines match RE
      --strip-trailing-cr      strip trailing carriage return on input
  -a, --text                   treat all files as text

  -w, --width=NUM              output at most NUM (default 130) print columns
  -l, --left-column            output only the left column of common lines
  -s, --suppress-common-lines  do not output common lines

  -t, --expand-tabs            expand tabs to spaces in output
      --tabsize=NUM            tab stops at every NUM (default 8) print columns

  -d, --minimal                try hard to find a smaller set of changes
  -H, --speed-large-files      assume large files, many scattered small changes
      --diff-program=PROGRAM   use PROGRAM to compare files

      --help                   display this help and exit
  -v, --version                output version information and exit

If a FILE is '-', read standard input.
Exit status is 0 if inputs are the same, 1 if different, 2 if trouble.
";

/// The answers to the `%` prompt, printed for anything else.
const COMMANDS_HELP: &str = "ed:\tEdit then use both versions, each decorated with a header.
eb:\tEdit then use both versions.
el or e1:\tEdit then use the left version.
er or e2:\tEdit then use the right version.
e:\tDiscard both versions then edit a new one.
l or 1:\tUse the left version.
r or 2:\tUse the right version.
s:\tSilently include common lines.
v:\tVerbosely include common lines.
q:\tQuit.
";

/// What an option does: sdiff's options are diff's, under other letters.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Opt {
    /// `-o FILE`: merge interactively into FILE.
    Output,
    /// A diff option without an argument.
    Flag(&'static str),
    /// A diff option with an argument, as `--name=`.
    Value(&'static str),
    /// Accepted and of no effect here (`-d`, `-H`).
    Ignored,
    /// Accepted with its argument, of no effect here (`--diff-program`).
    IgnoredValue,
    Help,
    Version,
}

impl Opt {
    fn takes_value(self) -> bool {
        matches!(self, Self::Output | Self::Value(_) | Self::IgnoredValue)
    }
}

const OPTIONS: &[(Option<u8>, &str, Opt)] = &[
    (Some(b'o'), "output", Opt::Output),
    (Some(b'i'), "ignore-case", Opt::Flag("-i")),
    (Some(b'E'), "ignore-tab-expansion", Opt::Flag("-E")),
    (Some(b'Z'), "ignore-trailing-space", Opt::Flag("-Z")),
    (Some(b'b'), "ignore-space-change", Opt::Flag("-b")),
    (Some(b'W'), "ignore-all-space", Opt::Flag("-w")),
    (Some(b'B'), "ignore-blank-lines", Opt::Flag("-B")),
    (
        Some(b'I'),
        "ignore-matching-lines",
        Opt::Value("--ignore-matching-lines="),
    ),
    (None, "strip-trailing-cr", Opt::Flag("--strip-trailing-cr")),
    (Some(b'a'), "text", Opt::Flag("-a")),
    (Some(b'w'), "width", Opt::Value("--width=")),
    (Some(b'l'), "left-column", Opt::Flag("--left-column")),
    (
        Some(b's'),
        "suppress-common-lines",
        Opt::Flag("--suppress-common-lines"),
    ),
    (Some(b't'), "expand-tabs", Opt::Flag("-t")),
    (None, "tabsize", Opt::Value("--tabsize=")),
    (Some(b'd'), "minimal", Opt::Ignored),
    (Some(b'H'), "speed-large-files", Opt::Ignored),
    (None, "diff-program", Opt::IgnoredValue),
    (None, "help", Opt::Help),
    (Some(b'v'), "version", Opt::Version),
];

/// An sdiff command line.
#[derive(Debug, PartialEq)]
struct Request {
    /// The equivalent `diff -y` options (program name first, no operands).
    diff_args: Vec<OsString>,
    /// `-o`: the file to merge into.
    output: Option<OsString>,
    from: OsString,
    to: OsString,
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Run(Request),
    Help,
    Version,
}

/// A long option by its name or an unambiguous abbreviation, as getopt.
fn long_option(name: &str) -> Result<(&'static str, Opt), String> {
    if let Some(&(_, full, opt)) = OPTIONS.iter().find(|(_, full, _)| *full == name) {
        return Ok((full, opt));
    }
    let matches: Vec<_> = OPTIONS
        .iter()
        .filter(|(_, full, _)| full.starts_with(name))
        .collect();
    match matches.as_slice() {
        [(_, full, opt)] => Ok((full, *opt)),
        [] => Err(format!("unrecognized option '--{name}'")),
        _ => Err(format!("option '--{name}' is ambiguous")),
    }
}

fn parse(args: Vec<OsString>) -> Result<Parsed, String> {
    let mut args = args.into_iter();
    let exe = args.next().unwrap_or_else(|| "sdiff".into());
    let mut diff_args = vec![exe, OsString::from("-y")];
    let mut output = None;
    let mut operands = Vec::new();
    let mut options_done = false;

    let mut apply = |opt: Opt, value: Option<OsString>| -> Option<Parsed> {
        match opt {
            Opt::Output => output = value,
            Opt::Flag(flag) => diff_args.push(flag.into()),
            Opt::Value(prefix) => {
                let mut arg = OsString::from(prefix);
                arg.push(value.unwrap_or_default());
                diff_args.push(arg);
            }
            Opt::Ignored | Opt::IgnoredValue => {}
            Opt::Help => return Some(Parsed::Help),
            Opt::Version => return Some(Parsed::Version),
        }
        None
    };

    while let Some(arg) = args.next() {
        let bytes = arg.as_encoded_bytes();
        if options_done || bytes == b"-" || !bytes.starts_with(b"-") {
            operands.push(arg);
            continue;
        }
        if bytes == b"--" {
            options_done = true;
            continue;
        }
        if let Some(long) = bytes.strip_prefix(b"--") {
            let (name, value) = match long.iter().position(|&b| b == b'=') {
                Some(i) => (&long[..i], Some(&long[i + 1..])),
                None => (long, None),
            };
            let name = String::from_utf8_lossy(name);
            let (full, opt) = long_option(&name)?;
            let value = match (opt.takes_value(), value) {
                // SAFETY: split after an ASCII '=' of a valid OsStr.
                (true, Some(v)) => Some(unsafe { OsStr::from_encoded_bytes_unchecked(v) }.into()),
                (true, None) => Some(
                    args.next()
                        .ok_or_else(|| format!("option '--{full}' requires an argument"))?,
                ),
                (false, Some(_)) => {
                    return Err(format!("option '--{full}' doesn't allow an argument"))
                }
                (false, None) => None,
            };
            if let Some(parsed) = apply(opt, value) {
                return Ok(parsed);
            }
            continue;
        }
        // Short options, possibly grouped; one with an argument takes the
        // rest of the word, or else the next one.
        let mut i = 1;
        while i < bytes.len() {
            let c = bytes[i];
            let Some(&(_, _, opt)) = OPTIONS.iter().find(|(short, _, _)| *short == Some(c)) else {
                return Err(format!("invalid option -- '{}'", c as char));
            };
            if opt.takes_value() {
                let value = if i + 1 < bytes.len() {
                    // SAFETY: split after an ASCII option letter.
                    unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[i + 1..]) }.into()
                } else {
                    args.next()
                        .ok_or_else(|| format!("option requires an argument -- '{}'", c as char))?
                };
                if let Some(parsed) = apply(opt, Some(value)) {
                    return Ok(parsed);
                }
                break;
            }
            if let Some(parsed) = apply(opt, None) {
                return Ok(parsed);
            }
            i += 1;
        }
    }

    let mut operands = operands.into_iter();
    let (from, to) = match (operands.next(), operands.next(), operands.next()) {
        (Some(from), Some(to), None) => (from, to),
        (None, _, _) => {
            return Err(format!(
                "missing operand after \u{2018}{}\u{2019}",
                diff_args[0].to_string_lossy()
            ))
        }
        (Some(from), None, _) => {
            return Err(format!(
                "missing operand after \u{2018}{}\u{2019}",
                from.to_string_lossy()
            ))
        }
        (_, _, Some(extra)) => {
            return Err(format!(
                "extra operand \u{2018}{}\u{2019}",
                extra.to_string_lossy()
            ))
        }
    };
    Ok(Parsed::Run(Request {
        diff_args,
        output,
        from,
        to,
    }))
}

pub fn main<I: Iterator<Item = OsString>>(args: Peekable<I>) -> ExitCode {
    let args: Vec<OsString> = args.collect();
    // As GNU, messages name the program as it was run.
    let exe = args
        .first()
        .map_or_else(|| "sdiff".into(), |a| a.to_string_lossy().into_owned());
    let request = match parse(args) {
        Ok(Parsed::Run(request)) => request,
        Ok(Parsed::Help) => {
            print!("{}", HELP.replacen("{}", &exe, 1));
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("{exe} (uutils diffutils) {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{exe}: {message}\n{exe}: Try '{exe} --help' for more information.");
            return ExitCode::from(2);
        }
    };
    let Request {
        mut diff_args,
        output,
        from,
        to,
    } = request;
    diff_args.extend(["--".into(), from, to]);
    match output {
        None => diff::main(diff_args.into_iter().peekable()),
        Some(output) => match merge(&exe, diff_args, &output) {
            Ok(Merge::Done { differs: false }) => ExitCode::SUCCESS,
            Ok(Merge::Done { differs: true }) => ExitCode::from(1),
            Ok(Merge::Quit) => ExitCode::from(2),
            Err(message) => {
                if !message.is_empty() {
                    eprintln!("{exe}: {message}");
                }
                ExitCode::from(2)
            }
        },
    }
}

enum Merge {
    Done {
        differs: bool,
    },
    /// `q`, or the end of the commands.
    Quit,
}

/// What to do with a change.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Left,
    Right,
    /// `s`: stop showing common lines.
    Silent,
    /// `v`: show common lines again.
    Verbose,
    Quit,
    /// `e`, `eb`, `ed`, `el`/`e1`, `er`/`e2`: edit what the letter after
    /// `e` names (nothing for a bare `e`), and use the result.
    Edit(Option<u8>),
}

/// An answer to the `%` prompt, as GNU sdiff reads it: blanks are skipped,
/// and anything but a command alone on its line is `None` (show the help).
fn parse_command(line: &[u8]) -> Option<Command> {
    let words: Vec<u8> = line
        .iter()
        .copied()
        .filter(|&c| c == b'\n' || !c.is_ascii_whitespace())
        .collect();
    match words.as_slice() {
        [b'l' | b'1', b'\n'] => Some(Command::Left),
        [b'r' | b'2', b'\n'] => Some(Command::Right),
        [b's', b'\n'] => Some(Command::Silent),
        [b'v', b'\n'] => Some(Command::Verbose),
        [b'q', b'\n'] => Some(Command::Quit),
        [b'e', b'\n'] => Some(Command::Edit(None)),
        [b'e', c @ (b'b' | b'd' | b'l' | b'1' | b'r' | b'2'), b'\n'] => {
            Some(Command::Edit(Some(*c)))
        }
        _ => None,
    }
}

/// "N" or "N,M", the lines a side of a change covers.
fn line_range(start: usize, len: usize) -> String {
    if len == 1 {
        start.to_string()
    } else {
        format!("{start},{}", start + len - 1)
    }
}

/// The text to edit for `e` followed by `kind`.
fn edit_text(
    kind: Option<u8>,
    names: (&OsStr, &OsStr),
    left: &[&[u8]],
    right: &[&[u8]],
    starts: (usize, usize),
) -> Vec<u8> {
    let mut text = Vec::new();
    match kind {
        Some(b'd') => {
            if !left.is_empty() {
                text.extend_from_slice(b"--- ");
                text.extend_from_slice(names.0.as_encoded_bytes());
                text.extend_from_slice(
                    format!(" {}\n", line_range(starts.0, left.len())).as_bytes(),
                );
            }
            text.extend(left.concat());
            if !right.is_empty() {
                text.extend_from_slice(b"+++ ");
                text.extend_from_slice(names.1.as_encoded_bytes());
                text.extend_from_slice(
                    format!(" {}\n", line_range(starts.1, right.len())).as_bytes(),
                );
            }
            text.extend(right.concat());
        }
        Some(b'b') => {
            text.extend(left.concat());
            text.extend(right.concat());
        }
        Some(b'l' | b'1') => text.extend(left.concat()),
        Some(b'r' | b'2') => text.extend(right.concat()),
        _ => {}
    }
    text
}

/// Writes `text` to a temporary file, runs the editor on it (`$EDITOR`, else
/// `$VISUAL`, else `ed`) and returns what the file then holds.
fn run_editor(text: &[u8]) -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir();
    let mut attempt = 0;
    let (path, mut file) = loop {
        let path = dir.join(format!("sdiff{}-{attempt}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 100 => attempt += 1,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    };
    let result = (|| {
        file.write_all(text)
            .and_then(|()| file.flush())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        drop(file);
        let editor = std::env::var_os("EDITOR")
            .or_else(|| std::env::var_os("VISUAL"))
            .unwrap_or_else(|| "ed".into());
        let name = editor.to_string_lossy();
        match std::process::Command::new(&editor).arg(&path).status() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(format!(
                    "subsidiary program \u{2018}{name}\u{2019} not found"
                ))
            }
            Err(e) => {
                return Err(format!(
                    "subsidiary program \u{2018}{name}\u{2019} could not be invoked: {e}"
                ))
            }
            Ok(status) if !status.success() => {
                let how = status
                    .code()
                    .map_or_else(|| "killed".to_string(), |c| format!("exit status {c}"));
                return Err(format!(
                    "subsidiary program \u{2018}{name}\u{2019} failed ({how})"
                ));
            }
            Ok(_) => {}
        }
        fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    })();
    let _ = fs::remove_file(&path);
    result
}

fn read_input(exe: &OsString, path: &OsStr) -> Result<Vec<u8>, String> {
    let result = if path == "-" {
        let mut content = Vec::new();
        io::stdin().read_to_end(&mut content).map(|_| content)
    } else {
        fs::read(path)
    };
    result.map_err(|e| {
        report_failure_to_read_input_file(exe, &path.to_os_string(), &e);
        String::new()
    })
}

/// The interactive merge (`-o`): common lines are copied to `output`, and
/// each change is shown side by side, then resolved by a command.
fn merge(exe: &str, diff_args: Vec<OsString>, output: &OsStr) -> Result<Merge, String> {
    let (params, _) = parse_params(diff_args.into_iter().peekable())?;
    let mut from = params.from.clone();
    let mut to = params.to.clone();
    let is_dir = |p: &OsStr| p != "-" && Path::new(p).is_dir();
    match (is_dir(&from), is_dir(&to)) {
        (true, true) => return Err("both files to be compared are directories".into()),
        (true, false) => {
            let name = Path::new(&to).file_name().unwrap_or(to.as_ref());
            from = Path::new(&from).join(name).into_os_string();
        }
        (false, true) => {
            let name = Path::new(&from).file_name().unwrap_or(from.as_ref());
            to = Path::new(&to).join(name).into_os_string();
        }
        (false, false) => {}
    }
    let exe_os = OsString::from(exe);
    let from_content = read_input(&exe_os, &from)?;
    let to_content = read_input(&exe_os, &to)?;
    let file = fs::File::create(output)
        .map_err(|e| format!("{}: {}", output.to_string_lossy(), describe(&e)))?;
    let mut merged = BufWriter::new(file);

    let write_err = |e: io::Error| format!("{}: {}", output.to_string_lossy(), describe(&e));
    let show_err = |e: io::Error| format!("standard output: {}", describe(&e));

    let mut layout = Layout::new(&params);
    let mut stdout = io::stdout().lock();
    let mut stdin = io::stdin().lock();
    let mut differs = false;
    for piece in pieces(&from_content, &to_content, &params) {
        match piece {
            Piece::Common { left, right } => {
                merged.write_all(left).map_err(write_err)?;
                layout
                    .print_common(left, right, &mut stdout)
                    .map_err(show_err)?;
            }
            Piece::Change {
                left,
                right,
                left_start,
                right_start,
            } => {
                differs = true;
                layout
                    .print_change(&left, &right, &mut stdout)
                    .map_err(show_err)?;
                loop {
                    stdout
                        .write_all(b"%")
                        .and_then(|()| stdout.flush())
                        .map_err(show_err)?;
                    let mut line = Vec::new();
                    let n = stdin
                        .read_until(b'\n', &mut line)
                        .map_err(|e| format!("standard input: {}", describe(&e)))?;
                    if n == 0 {
                        merged.flush().map_err(write_err)?;
                        return Ok(Merge::Quit);
                    }
                    match parse_command(&line) {
                        None => eprint!("{COMMANDS_HELP}"),
                        Some(Command::Left) => {
                            merged.write_all(&left.concat()).map_err(write_err)?;
                            break;
                        }
                        Some(Command::Right) => {
                            merged.write_all(&right.concat()).map_err(write_err)?;
                            break;
                        }
                        Some(Command::Silent) => layout.set_suppress_common_lines(true),
                        Some(Command::Verbose) => layout.set_suppress_common_lines(false),
                        Some(Command::Quit) => {
                            merged.flush().map_err(write_err)?;
                            return Ok(Merge::Quit);
                        }
                        Some(Command::Edit(kind)) => {
                            let text = edit_text(
                                kind,
                                (&from, &to),
                                &left,
                                &right,
                                (left_start, right_start),
                            );
                            merged.flush().map_err(write_err)?;
                            let edited = run_editor(&text)?;
                            merged.write_all(&edited).map_err(write_err)?;
                            break;
                        }
                    }
                }
            }
        }
    }
    merged.flush().map_err(write_err)?;
    stdout.flush().map_err(show_err)?;
    Ok(Merge::Done { differs })
}

/// An I/O error as C's strerror, without Rust's " (os error N)".
fn describe(error: &io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn request(list: &[&str]) -> Request {
        match parse(args(list)) {
            Ok(Parsed::Run(request)) => request,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn options_become_diff_options() {
        let r = request(&["sdiff", "-W", "-w", "60", "-ls", "--tabsize=4", "a", "b"]);
        assert_eq!(
            r.diff_args,
            args(&[
                "sdiff",
                "-y",
                "-w",
                "--width=60",
                "--left-column",
                "--suppress-common-lines",
                "--tabsize=4"
            ])
        );
        assert_eq!((r.from, r.to, r.output), ("a".into(), "b".into(), None));
    }

    #[test]
    fn output_forms() {
        for list in [
            &["sdiff", "-o", "m", "a", "b"][..],
            &["sdiff", "-om", "a", "b"],
            &["sdiff", "-so", "m", "a", "b"],
            &["sdiff", "--output=m", "a", "b"],
            &["sdiff", "--out", "m", "a", "b"],
        ] {
            assert_eq!(request(list).output, Some("m".into()), "{list:?}");
        }
    }

    #[test]
    fn operands() {
        assert_eq!(request(&["sdiff", "--", "-a", "-"]).from, "-a");
        assert!(parse(args(&["sdiff"]))
            .unwrap_err()
            .contains("missing operand after"));
        assert!(parse(args(&["sdiff", "a"]))
            .unwrap_err()
            .contains("\u{2018}a\u{2019}"));
        assert!(parse(args(&["sdiff", "a", "b", "c"]))
            .unwrap_err()
            .contains("extra operand"));
        assert!(parse(args(&["sdiff", "-q", "a", "b"]))
            .unwrap_err()
            .contains("invalid option"));
        assert!(parse(args(&["sdiff", "--ignore", "a", "b"]))
            .unwrap_err()
            .contains("ambiguous"));
        assert!(parse(args(&["sdiff", "a", "b", "-o"]))
            .unwrap_err()
            .contains("requires"));
        assert_eq!(parse(args(&["sdiff", "--help"])), Ok(Parsed::Help));
        assert_eq!(parse(args(&["sdiff", "-v"])), Ok(Parsed::Version));
    }

    #[test]
    fn commands() {
        assert_eq!(parse_command(b"l\n"), Some(Command::Left));
        assert_eq!(parse_command(b"  2 \n"), Some(Command::Right));
        assert_eq!(parse_command(b"e\n"), Some(Command::Edit(None)));
        assert_eq!(parse_command(b"e b\n"), Some(Command::Edit(Some(b'b'))));
        assert_eq!(parse_command(b"e1\n"), Some(Command::Edit(Some(b'1'))));
        assert_eq!(parse_command(b"\n"), None);
        assert_eq!(parse_command(b"l"), None);
        assert_eq!(parse_command(b"lr\n"), None);
        assert_eq!(parse_command(b"ex\n"), None);
    }

    #[test]
    fn edit_headers() {
        let left: Vec<&[u8]> = vec![b"b\n", b"b2\n"];
        let right: Vec<&[u8]> = vec![b"B\n"];
        let names = (OsStr::new("L"), OsStr::new("R"));
        assert_eq!(
            edit_text(Some(b'd'), names, &left, &right, (2, 2)),
            b"--- L 2,3\nb\nb2\n+++ R 2\nB\n"
        );
        assert_eq!(
            edit_text(Some(b'd'), names, &[], &right, (6, 7)),
            b"+++ R 7\nB\n"
        );
        assert_eq!(
            edit_text(Some(b'b'), names, &left, &right, (2, 2)),
            b"b\nb2\nB\n"
        );
        assert_eq!(edit_text(None, names, &left, &right, (2, 2)), b"");
    }
}
