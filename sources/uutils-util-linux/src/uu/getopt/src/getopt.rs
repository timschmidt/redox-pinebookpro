// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! `getopt`: parse command options for shell scripts, as util-linux's
//! enhanced getopt (GNU `getopt_long` rules: argument permutation, long
//! options and their abbreviations, optional arguments, quoted output).

// spell-checker:ignore (vars) optstring longopts nonopts tcsh csh

use clap::{crate_version, Arg, ArgAction, Command};
use std::ffi::OsString;
use std::io::Write;
use uucore::error::UResult;

const ABOUT: &str = "Parse command options.";
const USAGE: &str = "getopt <optstring> <parameters>
    getopt [options] [--] <optstring> <parameters>
    getopt [options] -o|--options <optstring> [options] [--] <parameters>";
const AFTER_HELP: &str = "Options:
 -a, --alternative             allow long options starting with single -
 -l, --longoptions <longopts>  the long options to be recognized
 -n, --name <progname>         the name under which errors are reported
 -o, --options <optstring>     the short options to be recognized
 -q, --quiet                   disable error reporting by getopt(3)
 -Q, --quiet-output            no normal output
 -s, --shell <shell>           set quoting conventions to those of <shell>
 -T, --test                    test for getopt(1) version
 -u, --unquoted                do not quote the output
 -h, --help                    display this help
 -V, --version                 display version";

/// getopt(3) reported errors in the parameters.
const EXIT_PARSE_ERROR: i32 = 1;
/// getopt(1) itself was called wrongly.
const EXIT_USAGE: i32 = 2;
/// `-T`: this is the enhanced getopt.
const EXIT_TEST: i32 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HasArg {
    No,
    Required,
    Optional,
}

#[derive(Debug)]
struct LongOpt {
    name: Vec<u8>,
    has_arg: HasArg,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shell {
    Sh,
    Tcsh,
}

/// How non-option parameters are handled (leading `+` or `-` of the short
/// options, or POSIXLY_CORRECT).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ordering {
    Permute,
    RequireOrder,
    ReturnInOrder,
}

struct Config {
    name: Vec<u8>,
    short: Vec<u8>,
    long: Vec<LongOpt>,
    alternative: bool,
    quiet: bool,
    quiet_output: bool,
    quote: bool,
    shell: Shell,
}

/// Quotes `arg` for the shell, as util-linux's normalize().
fn normalize(arg: &[u8], cfg: &Config) -> Vec<u8> {
    if !cfg.quote {
        return arg.to_vec();
    }
    let mut out = Vec::with_capacity(arg.len() + 2);
    out.push(b'\'');
    for &c in arg {
        match c {
            b'\'' => out.extend_from_slice(b"'\\''"),
            b'!' if cfg.shell == Shell::Tcsh => out.extend_from_slice(b"'\\!'"),
            b'\n' if cfg.shell == Shell::Tcsh => out.extend_from_slice(b"\\n"),
            c if cfg.shell == Shell::Tcsh && c.is_ascii_whitespace() => {
                out.extend_from_slice(b"'\\");
                out.push(c);
                out.push(b'\'');
            }
            c => out.push(c),
        }
    }
    out.push(b'\'');
    out
}

/// Parses a long option list: names separated by commas or white space,
/// each followed by `:` (required argument) or `::` (optional argument).
fn parse_longopts(spec: &[u8], out: &mut Vec<LongOpt>) {
    for word in spec.split(|c| *c == b',' || c.is_ascii_whitespace()) {
        if word.is_empty() {
            continue;
        }
        let (name, has_arg) = if let Some(n) = word.strip_suffix(b"::") {
            (n, HasArg::Optional)
        } else if let Some(n) = word.strip_suffix(b":") {
            (n, HasArg::Required)
        } else {
            (word, HasArg::No)
        };
        if !name.is_empty() {
            out.push(LongOpt {
                name: name.to_vec(),
                has_arg,
            });
        }
    }
}

/// The argument kind of short option `c`, if it is one.
fn short_has_arg(short: &[u8], c: u8) -> Option<HasArg> {
    if c == b':' {
        return None;
    }
    let pos = short.iter().position(|&s| s == c)?;
    Some(match (short.get(pos + 1), short.get(pos + 2)) {
        (Some(b':'), Some(b':')) => HasArg::Optional,
        (Some(b':'), _) => HasArg::Required,
        _ => HasArg::No,
    })
}

enum LongMatch<'a> {
    Found(&'a LongOpt),
    Ambiguous(Vec<&'a LongOpt>),
    None,
}

fn find_long<'a>(long: &'a [LongOpt], name: &[u8]) -> LongMatch<'a> {
    if let Some(opt) = long.iter().find(|o| o.name == name) {
        return LongMatch::Found(opt);
    }
    let candidates: Vec<&LongOpt> = long.iter().filter(|o| o.name.starts_with(name)).collect();
    match candidates.as_slice() {
        [] => LongMatch::None,
        [one] => LongMatch::Found(one),
        [first, rest @ ..]
            if rest
                .iter()
                .all(|o| o.name == first.name && o.has_arg == first.has_arg) =>
        {
            LongMatch::Found(first)
        }
        _ => LongMatch::Ambiguous(candidates),
    }
}

struct Parser<'a> {
    cfg: &'a Config,
    out: Vec<u8>,
    errors: bool,
}

impl Parser<'_> {
    fn error(&mut self, msg: &[u8]) {
        self.errors = true;
        if !self.cfg.quiet {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(&self.cfg.name);
            let _ = err.write_all(b": ");
            let _ = err.write_all(msg);
            let _ = err.write_all(b"\n");
        }
    }

    fn emit_raw(&mut self, word: &[u8]) {
        self.out.push(b' ');
        self.out.extend_from_slice(word);
    }

    fn emit_arg(&mut self, arg: &[u8]) {
        let word = normalize(arg, self.cfg);
        self.emit_raw(&word);
    }

    /// Handles long option `body` (the text after the dashes); `dashes` is
    /// what preceded it. Returns how many extra parameters were used.
    fn long_option(&mut self, dashes: &[u8], body: &[u8], next: Option<&[u8]>) -> usize {
        let (name, value) = match body.iter().position(|&c| c == b'=') {
            Some(eq) => (&body[..eq], Some(&body[eq + 1..])),
            None => (body, None),
        };
        let cfg = self.cfg;
        match find_long(&cfg.long, name) {
            LongMatch::Found(opt) => {
                let mut used = 0;
                let shown = [dashes, &opt.name].concat();
                let arg = match (opt.has_arg, value) {
                    (HasArg::No, Some(_)) => {
                        self.error(
                            &[b"option '", &shown[..], b"' doesn't allow an argument"].concat(),
                        );
                        return 0;
                    }
                    (HasArg::No, None) => None,
                    (_, Some(v)) => Some(v),
                    (HasArg::Optional, None) => Some(&b""[..]),
                    (HasArg::Required, None) => match next {
                        Some(n) => {
                            used = 1;
                            Some(n)
                        }
                        None => {
                            self.error(
                                &[b"option '", &shown[..], b"' requires an argument"].concat(),
                            );
                            return 0;
                        }
                    },
                };
                self.emit_raw(&[b"--", &opt.name[..]].concat());
                if let Some(arg) = arg {
                    self.emit_arg(arg);
                }
                used
            }
            LongMatch::Ambiguous(opts) => {
                let mut msg =
                    [b"option '", dashes, name, b"' is ambiguous; possibilities:"].concat();
                for opt in opts {
                    msg.extend_from_slice(b" '");
                    msg.extend_from_slice(dashes);
                    msg.extend_from_slice(&opt.name);
                    msg.push(b'\'');
                }
                self.error(&msg);
                0
            }
            LongMatch::None => {
                self.error(&[b"unrecognized option '", dashes, body, b"'"].concat());
                0
            }
        }
    }

    /// Handles a cluster of short options (`cluster` without its `-`).
    /// Returns how many extra parameters were used.
    fn short_options(
        &mut self,
        cluster: &[u8],
        next: Option<&[u8]>,
        silent_missing: bool,
    ) -> usize {
        let cfg = self.cfg;
        for (i, &c) in cluster.iter().enumerate() {
            let rest = &cluster[i + 1..];
            match short_has_arg(&cfg.short, c) {
                None => {
                    self.error(&[b"invalid option -- '", &[c][..], b"'"].concat());
                }
                Some(HasArg::No) => self.emit_raw(&[b'-', c]),
                Some(HasArg::Optional) => {
                    self.emit_raw(&[b'-', c]);
                    self.emit_arg(rest);
                    return 0;
                }
                Some(HasArg::Required) => {
                    if !rest.is_empty() {
                        self.emit_raw(&[b'-', c]);
                        self.emit_arg(rest);
                        return 0;
                    }
                    return match next {
                        Some(n) => {
                            self.emit_raw(&[b'-', c]);
                            self.emit_arg(n);
                            1
                        }
                        None => {
                            if silent_missing {
                                self.errors = true;
                            } else {
                                self.error(
                                    &[b"option requires an argument -- '", &[c][..], b"'"].concat(),
                                );
                            }
                            0
                        }
                    };
                }
            }
        }
        0
    }

    fn parse(&mut self, params: &[Vec<u8>]) {
        let cfg = self.cfg;
        let mut short = &cfg.short[..];
        let mut ordering = if std::env::var_os("POSIXLY_CORRECT").is_some() {
            Ordering::RequireOrder
        } else {
            Ordering::Permute
        };
        match short.first() {
            Some(b'+') => {
                ordering = Ordering::RequireOrder;
                short = &short[1..];
            }
            Some(b'-') => {
                ordering = Ordering::ReturnInOrder;
                short = &short[1..];
            }
            _ => {}
        }
        let silent_missing = short.first() == Some(&b':');

        let mut nonopts: Vec<&[u8]> = Vec::new();
        let mut i = 0;
        while i < params.len() {
            let arg = &params[i][..];
            let next = params.get(i + 1).map(|p| &p[..]);
            if arg == b"--" {
                nonopts.extend(params[i + 1..].iter().map(|p| &p[..]));
                break;
            }
            if let Some(body) = arg.strip_prefix(b"--") {
                i += self.long_option(b"--", body, next);
            } else if arg.len() > 1 && arg[0] == b'-' {
                let body = &arg[1..];
                let as_long = cfg.alternative && {
                    // getopt_long_only: a long option unless it matches none
                    // and its first letter is a short option.
                    let name = body.split(|&c| c == b'=').next().unwrap_or(body);
                    !matches!(find_long(&cfg.long, name), LongMatch::None)
                        || short_has_arg(short, body[0]).is_none()
                };
                if as_long {
                    i += self.long_option(b"-", body, next);
                } else {
                    i += self.short_options(body, next, silent_missing);
                }
            } else {
                match ordering {
                    Ordering::RequireOrder => {
                        nonopts.extend(params[i..].iter().map(|p| &p[..]));
                        break;
                    }
                    Ordering::ReturnInOrder => self.emit_arg(arg),
                    Ordering::Permute => nonopts.push(arg),
                }
            }
            i += 1;
        }

        self.emit_raw(b"--");
        for p in nonopts {
            self.emit_arg(p);
        }
        self.out.push(b'\n');
    }
}

fn usage_error(name: &[u8], msg: &str) -> i32 {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(name);
    let _ = writeln!(err, ": {msg}");
    let _ = writeln!(err, "Try 'getopt --help' for more information.");
    EXIT_USAGE
}

/// The program name without its directory (some messages use it).
fn short_name(name: &[u8]) -> &[u8] {
    name.rsplit(|&c| c == b'/').next().unwrap_or(name)
}

fn to_bytes(s: OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        s.into_vec()
    }
    #[cfg(not(unix))]
    {
        s.to_string_lossy().into_owned().into_bytes()
    }
}

/// getopt's own options (`+ao:l:n:qQs:TuhV`, stopping at the first
/// parameter). Returns the configuration and the parameters to parse, or
/// an exit code.
fn parse_own_args(argv0: Vec<u8>, args: Vec<Vec<u8>>) -> Result<(Config, Vec<Vec<u8>>), i32> {
    let mut cfg = Config {
        // Errors are reported under the name getopt was run as.
        name: argv0,
        short: Vec::new(),
        long: Vec::new(),
        alternative: false,
        quiet: false,
        quiet_output: false,
        // Compatibility mode (the first argument is the short options, or
        // GETOPT_COMPATIBLE is set) gives unquoted output, as the old getopt.
        quote: std::env::var_os("GETOPT_COMPATIBLE").is_none()
            && args.first().is_some_and(|a| a.first() == Some(&b'-')),
        shell: Shell::Sh,
    };
    let mut short: Option<Vec<u8>> = None;

    const OWN_LONG: [(&str, u8, bool); 11] = [
        ("alternative", b'a', false),
        ("help", b'h', false),
        ("longoptions", b'l', true),
        ("name", b'n', true),
        ("options", b'o', true),
        ("quiet", b'q', false),
        ("quiet-output", b'Q', false),
        ("shell", b's', true),
        ("test", b'T', false),
        ("unquoted", b'u', false),
        ("version", b'V', false),
    ];

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (opts, inline): (Vec<u8>, Option<Vec<u8>>) = if arg == b"--" {
            i += 1;
            break;
        } else if let Some(body) = arg.strip_prefix(b"--") {
            let (name, value) = match body.iter().position(|&c| c == b'=') {
                Some(eq) => (&body[..eq], Some(body[eq + 1..].to_vec())),
                None => (body, None),
            };
            let name = String::from_utf8_lossy(name);
            let found: Vec<(&str, u8, bool)> = OWN_LONG
                .iter()
                .copied()
                .filter(|(n, _, _)| n.starts_with(name.as_ref()))
                .collect();
            let exact = OWN_LONG.iter().copied().find(|(n, _, _)| *n == name);
            let (_, c, takes) = match (exact, found.as_slice()) {
                (Some(o), _) | (None, &[o]) => o,
                (None, []) => {
                    return Err(usage_error(
                        &cfg.name,
                        &format!("unrecognized option '--{name}'"),
                    ))
                }
                _ => {
                    return Err(usage_error(
                        &cfg.name,
                        &format!("option '--{name}' is ambiguous"),
                    ))
                }
            };
            if !takes && value.is_some() {
                return Err(usage_error(
                    &cfg.name,
                    &format!("option '--{name}' doesn't allow an argument"),
                ));
            }
            (vec![c], value)
        } else if arg.len() > 1 && arg[0] == b'-' {
            (arg[1..].to_vec(), None)
        } else {
            break;
        };

        // Apply each option letter of the word.
        let mut j = 0;
        while j < opts.len() {
            let c = opts[j];
            let takes = matches!(c, b'o' | b'l' | b'n' | b's');
            let value = if takes {
                if let Some(v) = inline.clone() {
                    Some(v)
                } else if j + 1 < opts.len() && arg[0] == b'-' && arg.get(1) != Some(&b'-') {
                    let v = opts[j + 1..].to_vec();
                    j = opts.len();
                    Some(v)
                } else if i + 1 < args.len() {
                    i += 1;
                    j = opts.len();
                    Some(args[i].clone())
                } else {
                    return Err(usage_error(
                        &cfg.name,
                        &format!("option requires an argument -- '{}'", c as char),
                    ));
                }
            } else {
                None
            };
            match (c, value) {
                (b'a', _) => cfg.alternative = true,
                (b'h', _) => {
                    let _ = uu_app().print_help();
                    return Err(0);
                }
                (b'l', Some(v)) => parse_longopts(&v, &mut cfg.long),
                (b'n', Some(v)) => cfg.name = v,
                (b'o', Some(v)) => short = Some(v),
                (b'q', _) => cfg.quiet = true,
                (b'Q', _) => cfg.quiet_output = true,
                (b's', Some(v)) => {
                    cfg.shell = match &v[..] {
                        b"sh" | b"bash" => Shell::Sh,
                        b"csh" | b"tcsh" => Shell::Tcsh,
                        _ => {
                            return Err(usage_error(
                                short_name(&cfg.name),
                                "unknown shell after -s or --shell argument",
                            ))
                        }
                    }
                }
                (b'T', _) => return Err(EXIT_TEST),
                (b'u', _) => cfg.quote = false,
                (b'V', _) => {
                    println!("getopt (uutils util-linux) {}", crate_version!());
                    return Err(0);
                }
                _ => {
                    return Err(usage_error(
                        &cfg.name,
                        &format!("invalid option -- '{}'", c as char),
                    ))
                }
            }
            j += 1;
        }
        i += 1;
    }

    let mut params: Vec<Vec<u8>> = args[i.min(args.len())..].to_vec();
    cfg.short = match short {
        Some(s) => s,
        // Without -o, the first parameter is the short options.
        None if params.is_empty() => {
            return Err(usage_error(
                short_name(&cfg.name),
                "missing optstring argument",
            ))
        }
        None => params.remove(0),
    };
    Ok((cfg, params))
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let mut args = args.map(to_bytes);
    let argv0 = args.next().unwrap_or_else(|| b"getopt".to_vec());
    let args: Vec<Vec<u8>> = args.collect();
    if args.is_empty() {
        let code = usage_error(short_name(&argv0), "missing optstring argument");
        return Err(uucore::error::ExitCode::new(code));
    }
    let (cfg, params) = match parse_own_args(argv0, args) {
        Ok(parsed) => parsed,
        Err(0) => return Ok(()),
        Err(code) => return Err(uucore::error::ExitCode::new(code)),
    };

    let mut parser = Parser {
        cfg: &cfg,
        out: Vec::new(),
        errors: false,
    };
    parser.parse(&params);
    if !cfg.quiet_output {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&parser.out)?;
        stdout.flush()?;
    }
    if parser.errors {
        return Err(uucore::error::ExitCode::new(EXIT_PARSE_ERROR));
    }
    Ok(())
}

pub fn uu_app() -> Command {
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(USAGE)
        .after_help(AFTER_HELP)
        .disable_help_flag(true)
        .disable_version_flag(true)
        .arg(
            Arg::new("parameters")
                .num_args(0..)
                .allow_hyphen_values(true)
                .trailing_var_arg(true)
                .action(ArgAction::Append),
        )
}
