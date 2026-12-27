// zip: create, update and delete from zip archives (Info-ZIP's options and
// messages).

extern crate libc;
extern crate zip;

#[path = "../zipcommon.rs"]
mod zipcommon;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process;

use zip::result::ZipResult;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

const USAGE: &str = "\
Usage: zip [-rjqDy0-9@] [-d] zipfile [file ...] [-x pattern ...]
  -r  recurse into directories       -j  junk paths (store names only)
  -q  quiet operation                -D  do not add directory entries
  -y  store symbolic links as links  -0  store only; -1 .. -9 compress
  -d  delete the entries matching the names (wildcards) from zipfile
  -@  read the names from standard input
  -x  exclude the names that follow (wildcards * ? [...])
An existing zipfile is updated: entries with the same names are replaced.";

struct Options {
    recurse: bool,
    junk_paths: bool,
    quiet: bool,
    no_dir_entries: bool,
    store_links: bool,
    level: u32,
    delete: bool,
    archive: PathBuf,
    inputs: Vec<String>,
    exclude: Vec<String>,
}

fn fail(code: i32, msg: &str) -> ! {
    eprintln!("zip error: {}", msg);
    process::exit(code);
}

fn parse_args() -> Options {
    let mut opts = Options {
        recurse: false,
        junk_paths: false,
        quiet: false,
        no_dir_entries: false,
        store_links: false,
        level: 6,
        delete: false,
        archive: PathBuf::new(),
        inputs: Vec::new(),
        exclude: Vec::new(),
    };
    let mut archive = None;
    let mut from_stdin = false;
    let mut in_exclude = false;
    for arg in std::env::args().skip(1) {
        if arg == "-x" {
            in_exclude = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{}", USAGE);
            process::exit(0);
        } else if arg.starts_with('-') && arg.len() > 1 {
            in_exclude = false;
            for c in arg[1..].chars() {
                match c {
                    'r' => opts.recurse = true,
                    'j' => opts.junk_paths = true,
                    'q' => opts.quiet = true,
                    'D' => opts.no_dir_entries = true,
                    'y' => opts.store_links = true,
                    'd' => opts.delete = true,
                    '@' => from_stdin = true,
                    '0'..='9' => opts.level = c.to_digit(10).unwrap(),
                    // Accepted for compatibility: always on or meaningless here.
                    'v' | 'X' | 'o' | 'l' | 'T' => {}
                    _ => fail(16, &format!("invalid option -{}\n{}", c, USAGE)),
                }
            }
        } else if archive.is_none() {
            archive = Some(arg);
        } else if in_exclude {
            opts.exclude.push(arg);
        } else {
            opts.inputs.push(arg);
        }
    }
    let Some(archive) = archive else {
        println!("{}", USAGE);
        process::exit(0);
    };
    // As Info-ZIP: a name without a suffix gets .zip.
    let mut archive = PathBuf::from(archive);
    if archive.extension().is_none() {
        archive.set_extension("zip");
    }
    opts.archive = archive;
    if from_stdin {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if !line.is_empty() {
                opts.inputs.push(line);
            }
        }
    }
    opts
}

enum Kind {
    Dir,
    File,
    Link(String),
}

struct Entry {
    name: String,
    path: PathBuf,
    kind: Kind,
    meta: fs::Metadata,
}

/// The name a path is stored under: relative, without "." and ".."
/// components, "/" separated, directories ending with "/".
fn stored_name(path: &Path, is_dir: bool, junk_paths: bool) -> Option<String> {
    let parts: Vec<String> = if junk_paths {
        vec![path.file_name()?.to_string_lossy().into_owned()]
    } else {
        path.components()
            .filter_map(|c| match c {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    if parts.is_empty() {
        return None;
    }
    let mut name = parts.join("/");
    if is_dir {
        name.push('/');
    }
    Some(name)
}

struct Collector<'a> {
    opts: &'a Options,
    archive_id: Option<(u64, u64)>,
    entries: Vec<Entry>,
    seen: HashSet<String>,
    missing: usize,
}

impl Collector<'_> {
    fn excluded(&self, name: &str) -> bool {
        self.opts
            .exclude
            .iter()
            .any(|p| zipcommon::wildmatch(p.as_bytes(), name.as_bytes()))
    }

    fn add(&mut self, path: &Path, top: bool) {
        let meta = if self.opts.store_links {
            fs::symlink_metadata(path)
        } else {
            fs::metadata(path)
        };
        let meta = match meta {
            Ok(meta) => meta,
            Err(e) => {
                if top {
                    eprintln!("zip warning: name not matched: {}", path.display());
                } else {
                    eprintln!("zip warning: could not open {}: {}", path.display(), e);
                }
                self.missing += 1;
                return;
            }
        };
        // Never add the archive being written.
        if Some((meta.dev(), meta.ino())) == self.archive_id {
            return;
        }
        let is_dir = meta.is_dir();
        let kind = if meta.file_type().is_symlink() {
            match fs::read_link(path) {
                Ok(target) => Kind::Link(target.to_string_lossy().into_owned()),
                Err(e) => {
                    eprintln!("zip warning: could not read link {}: {}", path.display(), e);
                    self.missing += 1;
                    return;
                }
            }
        } else if is_dir {
            Kind::Dir
        } else {
            Kind::File
        };
        let skip_entry = is_dir && (self.opts.no_dir_entries || self.opts.junk_paths);
        if !skip_entry {
            if let Some(name) = stored_name(path, is_dir, self.opts.junk_paths) {
                if !self.excluded(&name) && self.seen.insert(name.clone()) {
                    self.entries.push(Entry {
                        name,
                        path: path.to_path_buf(),
                        kind,
                        meta,
                    });
                }
            }
        }
        if is_dir && self.opts.recurse {
            let mut children: Vec<PathBuf> = match fs::read_dir(path) {
                Ok(dir) => dir.filter_map(Result::ok).map(|e| e.path()).collect(),
                Err(e) => {
                    eprintln!("zip warning: could not read {}: {}", path.display(), e);
                    return;
                }
            };
            children.sort();
            for child in children {
                self.add(&child, false);
            }
        }
    }
}

/// The MS-DOS (local) time of a Unix time; 1980-01-01 before 1980.
fn dos_time(mtime: i64) -> DateTime {
    let (y, mo, d, h, mi, s) = zipcommon::unix_to_local(mtime);
    if !(1980..=2107).contains(&y) {
        return DateTime::default();
    }
    DateTime::from_date_and_time(y as u16, mo as u8, d as u8, h as u8, mi as u8, s as u8)
        .unwrap_or_default()
}

fn write_entry(zw: &mut ZipWriter<File>, entry: &Entry, level: u32) -> ZipResult<()> {
    let mtime = entry.meta.mtime();
    let options = SimpleFileOptions::default()
        .last_modified_time(dos_time(mtime))
        .unix_permissions(entry.meta.mode() & 0o7777);
    // Info-ZIP's Unix timestamp field: the exact (UTC) modification time.
    let t = <u32 as std::convert::TryFrom<i64>>::try_from(mtime).ok();
    let options = options.with_extended_timestamp(t, None, None)?;
    match &entry.kind {
        Kind::Dir => zw.add_directory(entry.name.as_str(), options),
        Kind::Link(target) => zw.add_symlink(entry.name.as_str(), target, options),
        Kind::File => {
            let size = entry.meta.len();
            let options = if level == 0 || size == 0 {
                options.compression_method(CompressionMethod::Stored)
            } else {
                options
                    .compression_method(CompressionMethod::Deflated)
                    .compression_level(Some(level as i64))
            }
            .large_file(size >= u32::MAX as u64);
            let mut input = File::open(&entry.path)?;
            zw.start_file(entry.name.as_str(), options)?;
            io::copy(&mut input, zw)?;
            Ok(())
        }
    }
}

/// "(deflated 64%)" / "(stored 0%)", as Info-ZIP reports each entry.
fn method_note(method: CompressionMethod, size: u64, compressed: u64) -> String {
    if method == CompressionMethod::Stored || size == 0 {
        "stored 0%".to_string()
    } else {
        let pct = (100.0 - compressed as f64 * 100.0 / size as f64)
            .round()
            .max(0.0);
        format!("deflated {}%", pct as i64)
    }
}

fn main() {
    zipcommon::default_sigpipe();
    let opts = parse_args();
    if opts.inputs.is_empty() {
        fail(12, "Nothing to do!");
    }
    let mut existing = match File::open(&opts.archive) {
        Ok(file) => match ZipArchive::new(file) {
            Ok(archive) => Some(archive),
            Err(e) => fail(
                3,
                &format!("{} is not a valid zip file: {}", opts.archive.display(), e),
            ),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => fail(
            15,
            &format!("could not open {}: {}", opts.archive.display(), e),
        ),
    };

    // What changes: entries deleted (-d), or files added and replaced.
    let mut deleted: HashSet<String> = HashSet::new();
    let mut added: Vec<Entry> = Vec::new();
    if opts.delete {
        let Some(archive) = existing.as_ref() else {
            fail(
                13,
                &format!("{} not found or empty", opts.archive.display()),
            );
        };
        for name in archive.file_names() {
            let Ok(name) = name else { continue };
            if opts
                .inputs
                .iter()
                .any(|p| zipcommon::wildmatch(p.as_bytes(), name.as_bytes()))
            {
                deleted.insert(name.into_owned());
            }
        }
        if deleted.is_empty() {
            for name in &opts.inputs {
                eprintln!("zip warning: name not matched: {}", name);
            }
            fail(12, "Nothing to do!");
        }
    } else {
        let archive_id = fs::metadata(&opts.archive).ok().map(|m| (m.dev(), m.ino()));
        let mut collector = Collector {
            opts: &opts,
            archive_id,
            entries: Vec::new(),
            seen: HashSet::new(),
            missing: 0,
        };
        for input in &opts.inputs {
            collector.add(Path::new(input), true);
        }
        if collector.entries.is_empty() {
            fail(12, "Nothing to do!");
        }
        added = collector.entries;
    }
    let replaced: HashSet<&str> = added.iter().map(|e| e.name.as_str()).collect();

    // Write the new archive next to the old one, then put it in its place.
    let tmp = opts.archive.with_file_name(format!(
        ".{}.zip-tmp{}",
        opts.archive.file_name().unwrap().to_string_lossy(),
        process::id()
    ));
    let result = (|| -> ZipResult<Vec<String>> {
        let mut zw = ZipWriter::new(File::create(&tmp)?);
        let mut updated = Vec::new();
        if let Some(archive) = existing.as_mut() {
            for i in 0..archive.len() {
                let file = archive.by_index_raw(i)?;
                let name = String::from_utf8_lossy(file.name_raw()).into_owned();
                if deleted.contains(&name) {
                    if !opts.quiet {
                        println!("deleting: {}", name);
                    }
                } else if replaced.contains(name.as_str()) {
                    updated.push(name);
                } else {
                    zw.raw_copy_file(file)?;
                }
            }
        }
        for entry in &added {
            write_entry(&mut zw, entry, opts.level)?;
        }
        zw.finish()?;
        Ok(updated)
    })();
    let updated = match result {
        Ok(updated) => updated,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            fail(
                15,
                &format!("could not write {}: {}", opts.archive.display(), e),
            );
        }
    };

    if !opts.quiet && !added.is_empty() {
        // The sizes as written, for Info-ZIP's per-entry messages.
        if let Ok(mut written) = File::open(&tmp)
            .map_err(zip::result::ZipError::from)
            .and_then(ZipArchive::new)
        {
            for entry in &added {
                let note = match written.by_name(&entry.name) {
                    Ok(f) => method_note(f.compression(), f.size(), f.compressed_size()),
                    Err(_) => String::new(),
                };
                let verb = if updated.contains(&entry.name) {
                    "updating"
                } else {
                    "  adding"
                };
                println!("{}: {} ({})", verb, entry.name, note);
            }
        }
    }
    if let Err(e) = fs::rename(&tmp, &opts.archive) {
        let _ = fs::remove_file(&tmp);
        fail(
            15,
            &format!("could not replace {}: {}", opts.archive.display(), e),
        );
    }
}
