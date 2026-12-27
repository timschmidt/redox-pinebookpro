// unzip: list, test and extract zip archives (Info-ZIP's options and
// output formats).

extern crate filetime;
extern crate libc;
extern crate zip;

#[path = "../zipcommon.rs"]
mod zipcommon;

use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process;

use zip::read::ZipFile;
use zip::result::ZipError;
use zip::{CompressionMethod, ExtraField, ZipArchive};

const USAGE: &str = "\
Usage: unzip [-lvtpoqnj] [-P password] file[.zip] [list] [-x xlist] [-d exdir]
  -l  list files (short format)      -v  list files (verbose format)
  -t  test archive files             -p  extract files to standard output
  -o  overwrite files without asking -n  never overwrite existing files
  -j  junk paths (do not make dirs)  -q  quiet mode (-qq: quieter)
  -d  extract files into exdir       -x  exclude the files that follow
  -P  password for encrypted entries
  list and xlist may use the wildcards * ? and [...].";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Extract,
    List,
    Verbose,
    Test,
    Pipe,
}

#[derive(Clone, Copy, PartialEq)]
enum Overwrite {
    Ask,
    Always,
    Never,
}

struct Options {
    mode: Mode,
    overwrite: Overwrite,
    junk_paths: bool,
    quiet: u32,
    exdir: Option<PathBuf>,
    password: Option<String>,
    archive: String,
    include: Vec<String>,
    exclude: Vec<String>,
}

fn usage_error(msg: &str) -> ! {
    eprintln!("unzip: {}\n{}", msg, USAGE);
    process::exit(10);
}

fn parse_args() -> Options {
    let mut opts = Options {
        mode: Mode::Extract,
        overwrite: Overwrite::Ask,
        junk_paths: false,
        quiet: 0,
        exdir: None,
        password: None,
        archive: String::new(),
        include: Vec::new(),
        exclude: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    let mut archive = None;
    let mut in_exclude = false;
    while let Some(arg) = args.next() {
        if arg == "-x" {
            in_exclude = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{}", USAGE);
            process::exit(0);
        } else if arg.starts_with('-') && arg.len() > 1 {
            // -d and -P take a value: the rest of the cluster (-dDIR,
            // -qdDIR) or the next argument (-qd DIR).
            for (i, c) in arg[1..].char_indices() {
                match c {
                    'd' | 'P' => {
                        let rest = &arg[1 + i + 1..];
                        let value = if rest.is_empty() {
                            match args.next() {
                                Some(v) => v,
                                None => usage_error(&format!("-{} needs a value", c)),
                            }
                        } else {
                            rest.to_string()
                        };
                        if c == 'd' {
                            opts.exdir = Some(PathBuf::from(value));
                        } else {
                            opts.password = Some(value);
                        }
                        break;
                    }
                    'l' => opts.mode = Mode::List,
                    'v' => opts.mode = Mode::Verbose,
                    't' => opts.mode = Mode::Test,
                    'p' | 'c' => opts.mode = Mode::Pipe,
                    'o' => opts.overwrite = Overwrite::Always,
                    'n' => opts.overwrite = Overwrite::Never,
                    'j' => opts.junk_paths = true,
                    'q' => opts.quiet += 1,
                    // Accepted for compatibility: always on or meaningless here.
                    'a' | 'b' | 'C' | 'L' | 'X' | 'K' | 'D' | 'U' => {}
                    _ => usage_error(&format!("invalid option -{}", c)),
                }
            }
        } else if archive.is_none() {
            archive = Some(arg);
        } else if in_exclude {
            opts.exclude.push(arg);
        } else {
            opts.include.push(arg);
        }
    }
    match archive {
        Some(a) => opts.archive = a,
        None => {
            println!("{}", USAGE);
            process::exit(0);
        }
    }
    opts
}

fn selected(opts: &Options, name: &str) -> bool {
    let matches = |pats: &Vec<String>| {
        pats.iter()
            .any(|p| zipcommon::wildmatch(p.as_bytes(), name.as_bytes()))
    };
    (opts.include.is_empty() || matches(&opts.include)) && !matches(&opts.exclude)
}

fn open_archive(name: &str) -> (String, ZipArchive<File>) {
    let mut candidates = vec![name.to_string()];
    if !name.to_lowercase().ends_with(".zip") {
        candidates.push(format!("{}.zip", name));
        candidates.push(format!("{}.ZIP", name));
    }
    for candidate in &candidates {
        if let Ok(file) = File::open(candidate) {
            match ZipArchive::new(file) {
                Ok(archive) => return (candidate.clone(), archive),
                Err(e) => {
                    eprintln!(
                        "unzip:  cannot find zipfile directory in {} ({})",
                        candidate, e
                    );
                    process::exit(9);
                }
            }
        }
    }
    eprintln!(
        "unzip:  cannot find or open {}, {}.",
        name,
        candidates[1..].join(" or ")
    );
    process::exit(9);
}

/// Info-ZIP's method names.
fn method_name(method: CompressionMethod) -> &'static str {
    #[allow(deprecated)]
    match method {
        CompressionMethod::Stored => "Stored",
        CompressionMethod::Deflated => "Defl:N",
        CompressionMethod::Deflate64 => "Def64",
        CompressionMethod::Bzip2 => "BZip2",
        CompressionMethod::Lzma => "LZMA",
        CompressionMethod::Xz => "XZ",
        CompressionMethod::Aes => "AES",
        _ => "Unk",
    }
}

fn ratio(size: u64, compressed: u64) -> i64 {
    if size == 0 {
        0
    } else {
        (100.0 - compressed as f64 * 100.0 / size as f64).round() as i64
    }
}

/// The entry's modification time: the Unix timestamp extra field if there
/// is one, otherwise the MS-DOS time, which is local time.
fn entry_mtime<R: Read>(file: &ZipFile<'_, R>) -> Option<i64> {
    for field in file.extra_data_fields() {
        if let ExtraField::ExtendedTimestamp(ts) = field {
            if let Some(t) = ts.mod_time() {
                return Some(t as i64);
            }
        }
    }
    file.last_modified().map(|dt| {
        zipcommon::local_to_unix(
            dt.year() as i32,
            dt.month() as u32,
            dt.day() as u32,
            dt.hour() as u32,
            dt.minute() as u32,
            dt.second() as u32,
        )
    })
}

/// "MM-DD-YYYY HH:MM" in local time, as Info-ZIP lists entries.
fn list_time(mtime: Option<i64>) -> String {
    match mtime.map(zipcommon::unix_to_local) {
        Some((y, mo, d, h, mi, _)) => format!("{:02}-{:02}-{:04} {:02}:{:02}", mo, d, y, h, mi),
        None => "00-00-1980 00:00".to_string(),
    }
}

fn entry_name(archive: &ZipArchive<File>, i: usize) -> String {
    match archive.name_for_index(i) {
        Some(Ok(name)) => name.into_owned(),
        _ => format!("entry {}", i),
    }
}

fn open_entry<'a>(
    archive: &'a mut ZipArchive<File>,
    i: usize,
    opts: &Options,
) -> Result<ZipFile<'a, File>, ZipError> {
    match &opts.password {
        Some(pw) => archive.by_index_decrypt(i, pw.as_bytes()),
        None => archive.by_index(i),
    }
}

fn list(opts: &Options, archive: &mut ZipArchive<File>) -> i32 {
    let verbose = opts.mode == Mode::Verbose;
    if verbose {
        println!(" Length   Method    Size  Cmpr    Date    Time   CRC-32   Name");
        println!("--------  ------  ------- ---- ---------- ----- --------  ----");
    } else {
        println!("  Length      Date    Time    Name");
        println!("---------  ---------- -----   ----");
    }
    let (mut total, mut total_compressed, mut count) = (0u64, 0u64, 0usize);
    for i in 0..archive.len() {
        // Metadata only: listing works without the password.
        let Ok(file) = archive.by_index_raw(i) else {
            continue;
        };
        let name = String::from_utf8_lossy(file.name_raw()).into_owned();
        if !selected(opts, &name) {
            continue;
        }
        let when = list_time(entry_mtime(&file));
        if verbose {
            println!(
                "{:>8}  {:<6} {:>8} {:>3}% {} {:08x}  {}",
                file.size(),
                method_name(file.compression()),
                file.compressed_size(),
                ratio(file.size(), file.compressed_size()),
                when,
                file.crc32(),
                name
            );
        } else {
            println!("{:>9}  {}   {}", file.size(), when, name);
        }
        total += file.size();
        total_compressed += file.compressed_size();
        count += 1;
    }
    let files = format!("{} file{}", count, if count == 1 { "" } else { "s" });
    if verbose {
        println!("--------          -------  ---                            -------");
        println!(
            "{:>8}         {:>8} {:>3}%                            {}",
            total,
            total_compressed,
            ratio(total, total_compressed),
            files
        );
    } else {
        println!("---------                     -------");
        println!("{:>9}                     {}", total, files);
    }
    0
}

/// Where an entry goes, or None if its name would escape exdir.
fn target_path(opts: &Options, file: &ZipFile<'_, File>) -> Option<PathBuf> {
    let name = file.enclosed_name()?;
    let name = if opts.junk_paths {
        PathBuf::from(name.file_name()?)
    } else {
        name
    };
    Some(match &opts.exdir {
        Some(dir) => dir.join(name),
        None => name,
    })
}

/// Asks whether to replace `path`; remembers [A]ll and [N]one.
fn may_replace(path: &Path, overwrite: &mut Overwrite) -> bool {
    match *overwrite {
        Overwrite::Always => return true,
        Overwrite::Never => return false,
        Overwrite::Ask => {}
    }
    let stdin = io::stdin();
    loop {
        print!("replace {}? [y]es, [n]o, [A]ll, [N]one: ", path.display());
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if stdin.lock().read_line(&mut answer).unwrap_or(0) == 0 {
            // No terminal to ask: leave existing files alone.
            println!();
            *overwrite = Overwrite::Never;
            return false;
        }
        match answer.trim() {
            "y" | "Y" | "yes" => return true,
            "n" | "no" => return false,
            "A" => {
                *overwrite = Overwrite::Always;
                return true;
            }
            "N" => {
                *overwrite = Overwrite::Never;
                return false;
            }
            _ => println!("error:  invalid response [{}]", answer.trim()),
        }
    }
}

/// Copies an entry's data, checking its CRC (the zip reader reports a
/// mismatch as an error at the end of the data).
fn copy_data<W: Write>(file: &mut ZipFile<'_, File>, out: &mut W) -> io::Result<u64> {
    io::copy(file, out)
}

fn set_mode(path: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777));
    }
}

fn extract(opts: &Options, archive: &mut ZipArchive<File>) -> i32 {
    let mut overwrite = opts.overwrite;
    let mut errors = 0;
    let mut tested = 0;
    // Directory times are set last: extracting files into them changes them.
    let mut dir_times: Vec<(PathBuf, i64, Option<u32>)> = Vec::new();
    if let Some(dir) = &opts.exdir {
        if let Err(e) = fs::create_dir_all(dir) {
            eprintln!("unzip: cannot create {}: {}", dir.display(), e);
            return 3;
        }
    }
    let stdout = io::stdout();
    for i in 0..archive.len() {
        let label = entry_name(archive, i);
        let mut file = match open_entry(archive, i, opts) {
            Ok(file) => file,
            Err(ZipError::InvalidPassword) => {
                eprintln!("   skipping: {:<22}  incorrect password", label);
                errors += 1;
                continue;
            }
            Err(ZipError::UnsupportedArchive(msg)) => {
                eprintln!("   skipping: {:<22}  {}", label, msg);
                errors += 1;
                continue;
            }
            Err(e) => {
                eprintln!("unzip: {}: {}", label, e);
                errors += 1;
                continue;
            }
        };
        let name = String::from_utf8_lossy(file.name_raw()).into_owned();
        if !selected(opts, &name) {
            continue;
        }
        let mtime = entry_mtime(&file);

        if opts.mode == Mode::Test {
            tested += 1;
            match copy_data(&mut file, &mut io::sink()) {
                Ok(_) => {
                    if opts.quiet == 0 {
                        println!("    testing: {:<22}   OK", name);
                    }
                }
                Err(e) => {
                    println!("    testing: {:<22}   {}", name, e);
                    errors += 1;
                }
            }
            continue;
        }
        if opts.mode == Mode::Pipe {
            if file.is_dir() {
                continue;
            }
            if let Err(e) = copy_data(&mut file, &mut stdout.lock()) {
                eprintln!("unzip: {}: {}", name, e);
                errors += 1;
            }
            continue;
        }

        let Some(path) = target_path(opts, &file) else {
            eprintln!(
                "warning:  skipped \"{}\": the path leaves the extraction directory",
                name
            );
            errors += 1;
            continue;
        };
        if file.is_dir() {
            if opts.junk_paths {
                continue;
            }
            if !path.is_dir() && opts.quiet == 0 {
                println!("   creating: {}", path.display());
            }
            if let Err(e) = fs::create_dir_all(&path) {
                eprintln!("unzip: cannot create {}: {}", path.display(), e);
                errors += 1;
                continue;
            }
            if let Some(t) = mtime {
                dir_times.push((path, t, file.unix_mode()));
            }
            continue;
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = fs::create_dir_all(parent) {
                    eprintln!("unzip: cannot create {}: {}", parent.display(), e);
                    errors += 1;
                    continue;
                }
            }
        }
        if fs::symlink_metadata(&path).is_ok() {
            if !may_replace(&path, &mut overwrite) {
                continue;
            }
            let _ = fs::remove_file(&path);
        }
        if file.is_symlink() {
            let mut target = String::new();
            if let Err(e) = file.read_to_string(&mut target) {
                eprintln!("unzip: {}: {}", name, e);
                errors += 1;
                continue;
            }
            if opts.quiet == 0 {
                println!("    linking: {:<22} -> {}", path.display(), target);
            }
            if let Err(e) = std::os::unix::fs::symlink(&target, &path) {
                eprintln!("unzip: cannot create symlink {}: {}", path.display(), e);
                errors += 1;
                continue;
            }
            if let Some(t) = mtime {
                let ft = filetime::FileTime::from_unix_time(t, 0);
                let _ = filetime::set_symlink_file_times(&path, ft, ft);
            }
            continue;
        }
        if opts.quiet == 0 {
            let verb = if file.compression() == CompressionMethod::Stored {
                " extracting"
            } else {
                "  inflating"
            };
            println!("{}: {}", verb, path.display());
        }
        let result = File::create(&path).and_then(|mut out| copy_data(&mut file, &mut out));
        if let Err(e) = result {
            eprintln!("unzip: {}: {}", path.display(), e);
            errors += 1;
            continue;
        }
        set_mode(&path, file.unix_mode());
        if let Some(t) = mtime {
            let ft = filetime::FileTime::from_unix_time(t, 0);
            let _ = filetime::set_file_times(&path, ft, ft);
        }
    }
    for (path, t, mode) in dir_times.into_iter().rev() {
        set_mode(&path, mode);
        let ft = filetime::FileTime::from_unix_time(t, 0);
        let _ = filetime::set_file_times(&path, ft, ft);
    }
    if opts.mode == Mode::Test {
        if errors == 0 {
            if opts.quiet < 2 {
                println!("No errors detected in compressed data of {}.", opts.archive);
            }
        } else {
            println!(
                "{} file{} had errors.",
                errors,
                if errors == 1 { "" } else { "s" }
            );
        }
        if tested == 0 && !opts.include.is_empty() {
            return 11;
        }
    }
    if errors > 0 {
        2
    } else {
        0
    }
}

fn main() {
    zipcommon::default_sigpipe();
    let mut opts = parse_args();
    let (name, mut archive) = open_archive(&opts.archive);
    opts.archive = name;
    let quiet_header = opts.mode == Mode::Pipe || opts.quiet > 0;
    if !quiet_header || matches!(opts.mode, Mode::List | Mode::Verbose) {
        println!("Archive:  {}", opts.archive);
        let comment = String::from_utf8_lossy(archive.comment()).into_owned();
        if !comment.is_empty() && opts.quiet == 0 {
            println!("{}", comment);
        }
    }
    let code = match opts.mode {
        Mode::List | Mode::Verbose => list(&opts, &mut archive),
        _ => extract(&opts, &mut archive),
    };
    process::exit(code);
}
