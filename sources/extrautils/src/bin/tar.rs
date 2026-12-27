extern crate bzip2;
extern crate libflate;
extern crate lzma;
extern crate tar;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::{env, process};

use bzip2::read::BzDecoder;
use libflate::gzip::{Encoder as GzipEncoder, MultiDecoder as GzipDecoder};
use lzma::{LzmaReader, LzmaWriter};
use tar::{Archive, Builder, EntryType};

const USAGE: &str = "Usage: tar {c|t|x}[vzjJaf...] [options] [FILE]...
  -c, --create            create an archive from FILEs
  -t, --list              list the archive (only FILEs, if given)
  -x, --extract           extract the archive (only FILEs, if given)
  -f, --file ARCHIVE      archive file, - for standard input/output (default)
  -v, --verbose           list the files processed
  -z, -j, -J              gzip, bzip2, xz (create; read detects it by itself)
  -a, --auto-compress     choose the compression from the archive's suffix
  -C, --directory DIR     change to DIR (create: before the following FILEs)
  --strip-components N    drop N leading path components when extracting
  -O, --to-stdout         extract file contents to standard output
  -k, --keep-old-files    do not overwrite existing files
  -m, --touch             do not restore modification times
  -h, --dereference       archive the files symlinks point to
  -P, --absolute-names    keep leading / and .. in names
  --exclude PATTERN       skip names matching PATTERN (* and ? wildcards)
  --help, --version
Old style (tar xzf A.tgz) and dashed (tar -xzf A.tgz) options both work.";

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Create,
    List,
    Extract,
}

#[derive(Clone, Copy, PartialEq)]
enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
    Auto,
}

enum Operand {
    Path(String),
    Chdir(String),
}

struct Options {
    op: Option<Op>,
    archive: String,
    verbose: bool,
    compression: Compression,
    strip: usize,
    to_stdout: bool,
    keep_old: bool,
    touch: bool,
    dereference: bool,
    absolute: bool,
    excludes: Vec<String>,
    operands: Vec<Operand>,
}

fn fail(msg: &str) -> ! {
    eprintln!("tar: {}", msg);
    process::exit(2);
}

/// Short options that take a value.
fn takes_value(c: char) -> bool {
    matches!(c, 'f' | 'C' | 'b' | 'T' | 'X' | 'N' | 'L' | 'V' | 'g')
}

fn short_option(opts: &mut Options, c: char, value: Option<String>) {
    let set_op = |opts: &mut Options, op| {
        if opts.op.is_some_and(|o| o != op) {
            fail("you may not specify more than one of -c, -t, -x");
        }
        opts.op = Some(op);
    };
    match c {
        'c' => set_op(opts, Op::Create),
        't' => set_op(opts, Op::List),
        'x' => set_op(opts, Op::Extract),
        'f' => opts.archive = value.unwrap_or_else(|| fail("-f needs an archive name")),
        'C' => opts.operands.push(Operand::Chdir(value.unwrap_or_else(|| fail("-C needs a directory")))),
        'v' => opts.verbose = true,
        'z' => opts.compression = Compression::Gzip,
        'j' => opts.compression = Compression::Bzip2,
        'J' => opts.compression = Compression::Xz,
        'a' => opts.compression = Compression::Auto,
        'O' => opts.to_stdout = true,
        'k' => opts.keep_old = true,
        'm' => opts.touch = true,
        'h' => opts.dereference = true,
        'P' => opts.absolute = true,
        // Accepted for compatibility: permissions and ownership are handled
        // the one way this tar can, the rest does not apply.
        'p' | 'o' | 's' | 'w' | 'B' | 'S' | 'U' | 'b' | 'T' | 'X' | 'N' | 'L' | 'V' | 'g' => {}
        _ => fail(&format!("invalid option -- '{}'\n{}", c, USAGE)),
    }
}

fn parse() -> Options {
    let mut opts = Options {
        op: None,
        archive: "-".to_string(),
        verbose: false,
        compression: Compression::None,
        strip: 0,
        to_stdout: false,
        keep_old: false,
        touch: false,
        dereference: false,
        absolute: false,
        excludes: Vec::new(),
        operands: Vec::new(),
    };
    let mut args: Vec<String> = env::args().skip(1).collect();
    args.reverse();
    let mut first = true;
    let mut only_operands = false;

    while let Some(arg) = args.pop() {
        let old_style = first && !arg.starts_with('-');
        first = false;
        if old_style {
            // "xzf A.tgz": each letter that takes a value takes the next argument.
            for c in arg.chars() {
                let value = if takes_value(c) { args.pop() } else { None };
                short_option(&mut opts, c, value);
            }
        } else if only_operands || arg == "-" || !arg.starts_with('-') {
            opts.operands.push(Operand::Path(arg));
        } else if arg == "--" {
            only_operands = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (key, inline) = match long.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (long, None),
            };
            let value = |args: &mut Vec<String>| {
                inline.clone().or_else(|| args.pop()).unwrap_or_else(|| fail(&format!("--{} needs a value", key)))
            };
            match key {
                "create" => short_option(&mut opts, 'c', None),
                "list" => short_option(&mut opts, 't', None),
                "extract" | "get" => short_option(&mut opts, 'x', None),
                "file" => opts.archive = value(&mut args),
                "directory" => opts.operands.push(Operand::Chdir(value(&mut args))),
                "verbose" => opts.verbose = true,
                "gzip" | "gunzip" | "ungzip" => opts.compression = Compression::Gzip,
                "bzip2" => opts.compression = Compression::Bzip2,
                "xz" => opts.compression = Compression::Xz,
                "auto-compress" => opts.compression = Compression::Auto,
                "strip-components" | "strip" => {
                    opts.strip = value(&mut args)
                        .parse()
                        .unwrap_or_else(|_| fail("--strip-components needs a number"))
                }
                "to-stdout" => opts.to_stdout = true,
                "keep-old-files" | "skip-old-files" => opts.keep_old = true,
                "touch" => opts.touch = true,
                "dereference" => opts.dereference = true,
                "absolute-names" => opts.absolute = true,
                "exclude" => opts.excludes.push(value(&mut args)),
                "help" => {
                    println!("{}", USAGE);
                    process::exit(0);
                }
                "version" => {
                    println!("tar (Redox extrautils) {}", env!("CARGO_PKG_VERSION"));
                    process::exit(0);
                }
                "preserve-permissions" | "same-permissions" | "no-same-owner" | "same-owner"
                | "no-same-permissions" | "numeric-owner" | "totals" | "overwrite"
                | "no-overwrite-dir" | "recursion" | "warning" | "owner" | "group" | "mode"
                | "mtime" | "sort" | "format" | "blocking-factor" => {
                    // Accepted and ignored; values given with = are part of the argument.
                }
                _ => fail(&format!("unrecognized option '--{}'\n{}", key, USAGE)),
            }
        } else {
            let letters: Vec<char> = arg.chars().skip(1).collect();
            for (i, &c) in letters.iter().enumerate() {
                if takes_value(c) {
                    let rest: String = letters[i + 1..].iter().collect();
                    let value = if rest.is_empty() { args.pop() } else { Some(rest) };
                    short_option(&mut opts, c, value);
                    break;
                }
                short_option(&mut opts, c, None);
            }
        }
    }
    opts
}

/// Shell-style match with * and ? only.
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => wildcard(&pattern[1..], text) || (!text.is_empty() && wildcard(pattern, &text[1..])),
        (Some(b'?'), Some(_)) => wildcard(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) if p == t => wildcard(&pattern[1..], &text[1..]),
        _ => false,
    }
}

/// Excluded if the pattern matches the whole name or any of its components.
fn excluded(opts: &Options, name: &Path) -> bool {
    opts.excludes.iter().any(|pat| {
        let pat = pat.trim_end_matches('/').as_bytes();
        wildcard(pat, name.to_string_lossy().trim_end_matches('/').as_bytes())
            || name.components().any(|c| wildcard(pat, c.as_os_str().to_string_lossy().as_bytes()))
    })
}

fn verbose_out(opts: &Options) -> Box<dyn Write> {
    // The listing must not mix with an archive or file data on stdout.
    if (opts.op == Some(Op::Create) && opts.archive == "-") || opts.to_stdout {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    }
}

// ---------- create ----------

fn create_compression(opts: &Options) -> Compression {
    if opts.compression != Compression::Auto {
        return opts.compression;
    }
    let name = opts.archive.as_str();
    if name.ends_with(".gz") || name.ends_with(".tgz") {
        Compression::Gzip
    } else if name.ends_with(".bz2") || name.ends_with(".tbz") || name.ends_with(".tbz2") {
        Compression::Bzip2
    } else if name.ends_with(".xz") || name.ends_with(".txz") {
        Compression::Xz
    } else {
        Compression::None
    }
}

fn add_path<W: Write>(builder: &mut Builder<W>, path: &Path, opts: &Options, log: &mut dyn Write) -> io::Result<()> {
    if excluded(opts, path) {
        return Ok(());
    }
    // The name stored: without a leading / (as GNU tar does, unless -P).
    let mut name = path.to_path_buf();
    if !opts.absolute && path.has_root() {
        name = path.components().filter(|c| !matches!(c, Component::RootDir | Component::Prefix(_))).collect();
        if name.as_os_str().is_empty() {
            name = PathBuf::from(".");
        }
    }
    let meta = if opts.dereference { fs::metadata(path)? } else { fs::symlink_metadata(path)? };
    if opts.verbose {
        writeln!(log, "{}{}", name.display(), if meta.is_dir() { "/" } else { "" })?;
    }
    if meta.is_dir() {
        builder.append_dir(&name, path)?;
        let mut entries: Vec<PathBuf> = fs::read_dir(path)?.map(|e| e.map(|e| e.path())).collect::<io::Result<_>>()?;
        entries.sort();
        for entry in entries {
            if let Err(err) = add_path(builder, &entry, opts, log) {
                eprintln!("tar: {}: {}", entry.display(), err);
            }
        }
        Ok(())
    } else {
        builder.append_path_with_name(path, &name)
    }
}

fn create(opts: &Options) -> io::Result<()> {
    if !opts.operands.iter().any(|o| matches!(o, Operand::Path(_))) {
        fail("cowardly refusing to create an empty archive");
    }
    let out: Box<dyn Write> = if opts.archive == "-" {
        if io::IsTerminal::is_terminal(&io::stdout()) {
            fail("refusing to write archive contents to terminal (missing -f?)");
        }
        Box::new(io::stdout())
    } else {
        Box::new(File::create(&opts.archive)?)
    };
    let mut log = verbose_out(opts);
    let build = |out: &mut dyn Write, log: &mut dyn Write| -> io::Result<()> {
        let mut builder = Builder::new(out);
        builder.follow_symlinks(opts.dereference);
        for operand in &opts.operands {
            match operand {
                Operand::Chdir(dir) => env::set_current_dir(dir)?,
                Operand::Path(path) => add_path(&mut builder, Path::new(path), opts, log)?,
            }
        }
        builder.finish()
    };
    match create_compression(opts) {
        Compression::None | Compression::Auto => {
            let mut out = io::BufWriter::new(out);
            build(&mut out, &mut log)?;
            out.flush()
        }
        Compression::Gzip => {
            let mut enc = GzipEncoder::new(io::BufWriter::new(out))?;
            build(&mut enc, &mut log)?;
            enc.finish().into_result()?.flush()
        }
        Compression::Bzip2 => {
            let mut enc = bzip2::write::BzEncoder::new(io::BufWriter::new(out), bzip2::Compression::Default);
            build(&mut enc, &mut log)?;
            enc.finish()?.flush()
        }
        Compression::Xz => {
            let mut enc = LzmaWriter::new_compressor(io::BufWriter::new(out), 6).map_err(io::Error::other)?;
            build(&mut enc, &mut log)?;
            enc.finish().map_err(io::Error::other)?.flush()
        }
    }
}

// ---------- list / extract ----------

/// Open the archive and undo its compression, whatever was given with
/// -z/-j/-J: the data says what it is (also on standard input).
fn open_archive(name: &str) -> io::Result<Box<dyn Read>> {
    let input: Box<dyn Read> = if name == "-" { Box::new(io::stdin()) } else { Box::new(File::open(name)?) };
    let mut input = BufReader::new(input);
    let magic = input.fill_buf()?.to_vec();
    Ok(if magic.starts_with(&[0x1f, 0x8b]) {
        Box::new(GzipDecoder::new(input)?)
    } else if magic.starts_with(b"BZh") {
        Box::new(BzDecoder::new(input))
    } else if magic.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Box::new(LzmaReader::new_decompressor(input).map_err(io::Error::other)?)
    } else {
        Box::new(input)
    })
}

/// Whether `name` was asked for: no operands, or equal to one, or inside one.
fn selected(opts: &Options, name: &Path) -> bool {
    let mut any = false;
    for operand in &opts.operands {
        if let Operand::Path(p) = operand {
            any = true;
            let want = Path::new(p.trim_end_matches('/'));
            if name == want || name.starts_with(want) {
                return true;
            }
        }
    }
    !any
}

fn mode_string(entry_type: EntryType, mode: u32) -> String {
    let kind = match entry_type {
        EntryType::Directory => 'd',
        EntryType::Symlink => 'l',
        EntryType::Link => 'h',
        EntryType::Char => 'c',
        EntryType::Block => 'b',
        EntryType::Fifo => 'p',
        _ => '-',
    };
    let mut s = String::from(kind);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// The path to extract to: --strip-components applied, a leading / and
/// any .. refused (unless -P), so an archive cannot write outside the
/// current directory. None to skip the entry.
fn destination(opts: &Options, name: &Path, warned_root: &mut bool) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut skipped = 0;
    for component in name.components() {
        match component {
            Component::RootDir | Component::Prefix(_) => {
                if opts.absolute {
                    out.push(component);
                } else if !*warned_root {
                    eprintln!("tar: removing leading '/' from member names");
                    *warned_root = true;
                }
            }
            Component::CurDir => {}
            Component::ParentDir if !opts.absolute => {
                eprintln!("tar: {}: member name contains '..', skipped", name.display());
                return None;
            }
            c => {
                if skipped < opts.strip {
                    skipped += 1;
                } else {
                    out.push(c);
                }
            }
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn read_archive(opts: &Options) -> io::Result<()> {
    let input = open_archive(&opts.archive)?;
    for operand in &opts.operands {
        if let Operand::Chdir(dir) = operand {
            env::set_current_dir(dir)?;
        }
    }
    let mut archive = Archive::new(input);
    let mut log = verbose_out(opts);
    let mut warned_root = false;
    let mut errors = 0;

    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.into_owned();
        if !selected(opts, &name) || excluded(opts, &name) {
            continue;
        }

        if opts.op == Some(Op::List) {
            if opts.verbose {
                let h = entry.header();
                let owner = match (h.username().ok().flatten(), h.groupname().ok().flatten()) {
                    (Some(u), Some(g)) if !u.is_empty() => format!("{}/{}", u, g),
                    _ => format!("{}/{}", h.uid().unwrap_or(0), h.gid().unwrap_or(0)),
                };
                let link = match entry.link_name()? {
                    Some(target) if h.entry_type() == EntryType::Symlink => format!(" -> {}", target.display()),
                    Some(target) if h.entry_type() == EntryType::Link => format!(" link to {}", target.display()),
                    _ => String::new(),
                };
                writeln!(
                    log,
                    "{} {} {:>9} {}{}",
                    mode_string(h.entry_type(), h.mode().unwrap_or(0)),
                    owner,
                    h.size().unwrap_or(0),
                    name.display(),
                    link
                )?;
            } else {
                writeln!(log, "{}", name.display())?;
            }
            continue;
        }

        // Extract.
        if opts.verbose {
            writeln!(log, "{}", name.display())?;
        }
        if opts.to_stdout {
            if entry.header().entry_type().is_file() {
                io::copy(&mut entry, &mut io::stdout().lock())?;
            }
            continue;
        }
        let Some(dest) = destination(opts, &name, &mut warned_root) else {
            continue;
        };
        let entry_type = entry.header().entry_type();
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if opts.keep_old && !meta.is_dir() {
                continue;
            }
            // Replace what is there (a symlink or file could otherwise be
            // written through); keep directories.
            if !meta.is_dir() || entry_type != EntryType::Directory {
                if meta.is_dir() {
                    fs::remove_dir(&dest).ok();
                } else {
                    fs::remove_file(&dest)?;
                }
            }
        }
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        entry.set_preserve_mtime(!opts.touch);
        entry.set_preserve_permissions(true);
        let result = if entry_type == EntryType::Link && opts.strip > 0 {
            // A hard link's target is a member name: strip it the same way.
            match entry.link_name()?.and_then(|t| destination(opts, &t, &mut warned_root)) {
                Some(target) => fs::hard_link(target, &dest),
                None => Ok(()),
            }
        } else {
            entry.unpack(&dest).map(|_| ())
        };
        if let Err(err) = result {
            eprintln!("tar: {}: {}", dest.display(), err);
            errors += 1;
        }
    }
    if errors > 0 {
        return Err(io::Error::other(format!("{} member(s) not extracted", errors)));
    }
    Ok(())
}

fn main() {
    let opts = parse();
    let result = match opts.op {
        Some(Op::Create) => create(&opts),
        Some(Op::List) | Some(Op::Extract) => read_archive(&opts),
        None => fail(&format!("you must specify one of -c, -t, -x\n{}", USAGE)),
    };
    if let Err(err) = result {
        if err.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("tar: {}", err);
            process::exit(2);
        }
    }
}
