//! gzip, gunzip and zcat: one implementation, chosen by the program's mode.
#![allow(dead_code)]

use libflate::gzip::{Encoder, MultiDecoder};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Compress,
    Decompress,
    Cat,
}

struct Options {
    decompress: bool,
    stdout: bool,
    keep: bool,
    force: bool,
    test: bool,
    quiet: bool,
    verbose: bool,
    suffix: String,
    files: Vec<String>,
}

fn usage(name: &str) -> String {
    format!(
        "Usage: {} [-cdfhkqtvV19] [-S SUF] [FILE]...\n\
         Compress or decompress FILEs in the gzip format (standard input to\n\
         standard output when there is no FILE, or FILE is -).\n\n\
         \x20 -c, --stdout        write to standard output, keep the input files\n\
         \x20 -d, --decompress    decompress\n\
         \x20 -f, --force         overwrite outputs; pass through non-gzip data with -c\n\
         \x20 -k, --keep          keep the input files\n\
         \x20 -t, --test          check the compressed files\n\
         \x20 -q, --quiet         no warnings\n\
         \x20 -v, --verbose       report each file\n\
         \x20 -S, --suffix SUF    use SUF instead of .gz\n\
         \x20 -1 ... -9           accepted (one compression level is used)\n\
         \x20 -h, --help          this help\n\
         \x20 -V, --version       version\n",
        name
    )
}

fn parse(mode: Mode, name: &str) -> Options {
    let mut opts = Options {
        decompress: mode != Mode::Compress,
        stdout: mode == Mode::Cat,
        keep: false,
        force: false,
        test: false,
        quiet: false,
        verbose: false,
        suffix: ".gz".to_string(),
        files: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    let mut only_files = false;
    while let Some(arg) = args.next() {
        if only_files || arg == "-" || !arg.starts_with('-') {
            opts.files.push(arg);
            continue;
        }
        if arg == "--" {
            only_files = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (key, value) = match long.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (long, None),
            };
            match key {
                "stdout" | "to-stdout" => opts.stdout = true,
                "decompress" | "uncompress" => opts.decompress = true,
                "force" => opts.force = true,
                "keep" => opts.keep = true,
                "test" => opts.test = true,
                "quiet" => opts.quiet = true,
                "verbose" => opts.verbose = true,
                "suffix" => opts.suffix = value.or_else(|| args.next()).unwrap_or_default(),
                "fast" | "best" | "no-name" | "name" | "rsyncable" | "synchronous" => {}
                "help" => {
                    print!("{}", usage(name));
                    process::exit(0);
                }
                "version" => {
                    println!("{} (Redox extrautils) {}", name, env!("CARGO_PKG_VERSION"));
                    process::exit(0);
                }
                _ => {
                    eprintln!("{}: unknown option --{}\n{}", name, key, usage(name));
                    process::exit(1);
                }
            }
            continue;
        }
        let flags: Vec<char> = arg.chars().skip(1).collect();
        for (i, c) in flags.iter().enumerate() {
            match c {
                'c' => opts.stdout = true,
                'd' => opts.decompress = true,
                'f' => opts.force = true,
                'k' => opts.keep = true,
                't' => opts.test = true,
                'q' => opts.quiet = true,
                'v' => opts.verbose = true,
                'n' | 'N' | '1'..='9' => {}
                'S' => {
                    let rest: String = flags[i + 1..].iter().collect();
                    opts.suffix = if rest.is_empty() { args.next().unwrap_or_default() } else { rest };
                    break;
                }
                'h' => {
                    print!("{}", usage(name));
                    process::exit(0);
                }
                'V' => {
                    println!("{} (Redox extrautils) {}", name, env!("CARGO_PKG_VERSION"));
                    process::exit(0);
                }
                _ => {
                    eprintln!("{}: invalid option -- '{}'\n{}", name, c, usage(name));
                    process::exit(1);
                }
            }
        }
    }
    if opts.suffix.is_empty() {
        eprintln!("{}: empty suffix", name);
        process::exit(1);
    }
    if opts.files.is_empty() {
        opts.files.push("-".to_string());
    }
    opts
}

fn compress(input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let mut encoder = Encoder::new(output)?;
    io::copy(input, &mut encoder)?;
    encoder.finish().into_result()?.flush()
}

fn decompress(input: &mut dyn Read, output: &mut dyn Write, force: bool) -> io::Result<()> {
    let mut input = BufReader::new(input);
    // Peek at the magic number: with -f, data that is not gzip is copied.
    let mut magic = [0u8; 2];
    let mut got = 0;
    while got < 2 {
        let n = input.read(&mut magic[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    let mut chained = (&magic[..got]).chain(input);
    if got == 2 && magic == [0x1f, 0x8b] {
        let mut decoder = MultiDecoder::new(chained)?;
        io::copy(&mut decoder, output)?;
    } else if force {
        io::copy(&mut chained, output)?;
    } else if got == 0 {
        // Empty input decompresses to nothing (as gzip does with -f; without
        // it gzip complains, but an empty pipe is common enough).
    } else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not in gzip format"));
    }
    output.flush()
}

pub fn main(mode: Mode, name: &str) {
    let opts = parse(mode, name);
    let mut status = 0;
    let stdout = io::stdout();

    for file in &opts.files {
        let result = (|| -> io::Result<()> {
            if opts.test {
                let mut input: Box<dyn Read> = if file == "-" {
                    Box::new(io::stdin())
                } else {
                    Box::new(File::open(file)?)
                };
                decompress(&mut input, &mut io::sink(), false)?;
                if opts.verbose {
                    eprintln!("{}:\tOK", file);
                }
                return Ok(());
            }

            if file == "-" || opts.stdout {
                if !opts.decompress && !opts.force && stdout_is_terminal(&stdout) {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        "compressed data not written to a terminal (use -f to force)",
                    ));
                }
                let mut input: Box<dyn Read> = if file == "-" {
                    Box::new(io::stdin())
                } else {
                    Box::new(File::open(file)?)
                };
                let mut out = stdout.lock();
                return if opts.decompress {
                    decompress(&mut input, &mut out, opts.force)
                } else {
                    compress(&mut input, &mut out)
                };
            }

            let target = if opts.decompress {
                match file.strip_suffix(opts.suffix.as_str()) {
                    Some(stem) if !stem.is_empty() => stem.to_string(),
                    _ => match file.strip_suffix(".tgz") {
                        Some(stem) if !stem.is_empty() => format!("{}.tar", stem),
                        _ => {
                            return Err(io::Error::new(io::ErrorKind::Other, "unknown suffix -- ignored"))
                        }
                    },
                }
            } else {
                if file.ends_with(opts.suffix.as_str()) {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("already has {} suffix -- unchanged", opts.suffix),
                    ));
                }
                format!("{}{}", file, opts.suffix)
            };
            let meta = fs::metadata(file)?;
            if !meta.is_file() {
                return Err(io::Error::new(io::ErrorKind::Other, "not a regular file -- ignored"));
            }
            if Path::new(&target).exists() && !opts.force {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists (use -f to overwrite)", target),
                ));
            }

            let mut input = File::open(file)?;
            // Write next to the target, then rename: a failure leaves no
            // half-written output behind.
            let tmp = format!("{}.tmp{}", target, process::id());
            let result = (|| -> io::Result<()> {
                let mut output = io::BufWriter::new(File::create(&tmp)?);
                if opts.decompress {
                    decompress(&mut input, &mut output, false)?;
                } else {
                    compress(&mut input, &mut output)?;
                }
                let output = output.into_inner().map_err(|e| e.into_error())?;
                output.set_permissions(meta.permissions())?;
                output.sync_all()?;
                fs::rename(&tmp, &target)
            })();
            if result.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            result?;
            if opts.verbose {
                eprintln!("{}:\treplaced with {}", file, target);
            }
            if !opts.keep {
                fs::remove_file(file)?;
            }
            Ok(())
        })();

        if let Err(err) = result {
            if err.kind() == io::ErrorKind::BrokenPipe {
                break;
            }
            if !opts.quiet || err.kind() != io::ErrorKind::Other {
                eprintln!("{}: {}: {}", name, file, err);
            }
            status = 1;
        }
    }
    process::exit(status);
}

/// Whether stdout is a terminal (gzip refuses to write compressed data there).
fn stdout_is_terminal(stdout: &io::Stdout) -> bool {
    use std::io::IsTerminal;
    stdout.is_terminal()
}
