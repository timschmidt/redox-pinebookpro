// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! whereis: locate the binary, source and manual page files of commands.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;

use clap::{crate_version, Arg, ArgAction, Command};
use uucore::error::{UResult, USimpleError};

const BIN_DIRS: &[&str] = &[
    "/usr/bin",
    "/usr/sbin",
    "/bin",
    "/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/lib64",
    "/usr/local/lib",
    "/lib",
    "/lib64",
    "/usr/games",
    "/etc",
    "/usr/include",
    "/usr/share",
];
const MAN_DIRS: &[&str] = &["/usr/share/man", "/usr/local/share/man", "/usr/man"];
const SRC_DIRS: &[&str] = &["/usr/src", "/usr/local/src"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bin,
    Man,
    Src,
}

/// The directories searched for each kind of file.
struct Dirs {
    bin: Vec<PathBuf>,
    man: Vec<PathBuf>,
    src: Vec<PathBuf>,
}

fn existing(list: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    list.into_iter()
        .filter(|d| d.is_dir())
        .filter(|d| seen.insert(fs::canonicalize(d).unwrap_or_else(|_| d.clone())))
        .collect()
}

/// Manual directories: the man* sections below each manual tree.
fn man_sections(trees: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for tree in trees {
        if let Ok(entries) = fs::read_dir(tree) {
            let mut sections: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with("man"))
                .map(|e| e.path())
                .collect();
            sections.sort();
            dirs.extend(sections);
        }
    }
    dirs
}

/// The name to look for: the argument without its directory, as
/// util-linux does (`ls.1` then finds `ls.1.gz` among the manuals).
fn base_name(arg: &str) -> String {
    arg.rsplit('/').next().unwrap_or(arg).to_string()
}

/// Whether a directory entry is the program's file, as util-linux decides:
/// binaries match exactly; manual pages (less a compression suffix) and
/// sources also match as NAME.EXT with no further dot, so `python3`
/// finds `python3.1.gz` but not `python3.12.1.gz`.
fn entry_matches(entry: &str, name: &str, kind: Kind) -> bool {
    if entry == name {
        return true;
    }
    let entry = match kind {
        Kind::Bin => return false,
        Kind::Man => [".Z", ".gz", ".xz", ".bz2", ".zst"]
            .iter()
            .find_map(|ext| entry.strip_suffix(ext))
            .unwrap_or(entry),
        Kind::Src => entry,
    };
    if entry == name {
        return true;
    }
    entry
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|ext| !ext.contains('.'))
}

fn search(dirs: &[PathBuf], name: &str, kind: Kind, out: &mut Vec<String>) {
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut found: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| entry_matches(&e.file_name().to_string_lossy(), name, kind))
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect();
        found.sort();
        for path in found {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
}

fn dir_list(matches: &clap::ArgMatches, id: &str) -> Option<Vec<PathBuf>> {
    matches
        .get_many::<String>(id)
        .map(|v| v.map(PathBuf::from).collect())
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let matches = uu_app().try_get_matches_from(args)?;

    let want_bin = matches.get_flag("bin");
    let want_man = matches.get_flag("man");
    let want_src = matches.get_flag("source");
    let any = !(want_bin || want_man || want_src);
    let unusual = matches.get_flag("unusual");

    let path_dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    let dirs = Dirs {
        bin: existing(dir_list(&matches, "bin-dirs").unwrap_or_else(|| {
            BIN_DIRS
                .iter()
                .map(PathBuf::from)
                .chain(path_dirs.iter().cloned())
                .collect()
        })),
        man: existing(match dir_list(&matches, "man-dirs") {
            Some(d) => d,
            None => {
                let mut d = man_sections(&existing(MAN_DIRS.iter().map(PathBuf::from)));
                d.push(PathBuf::from("/usr/share/info"));
                d
            }
        }),
        src: existing(
            dir_list(&matches, "source-dirs")
                .unwrap_or_else(|| SRC_DIRS.iter().map(PathBuf::from).collect()),
        ),
    };

    if matches.get_flag("list") {
        for (label, list) in [("bin", &dirs.bin), ("man", &dirs.man), ("src", &dirs.src)] {
            for d in list {
                println!("{}: {}", label, d.display());
            }
        }
        return Ok(());
    }

    let names: Vec<&String> = matches
        .get_many::<String>("name")
        .map(|v| v.collect())
        .unwrap_or_default();
    if names.is_empty() {
        return Err(USimpleError::new(
            1,
            "not enough arguments\nTry 'whereis --help' for more information.",
        ));
    }

    for arg in names {
        let name = base_name(arg);
        let mut bins = Vec::new();
        let mut mans = Vec::new();
        let mut srcs = Vec::new();
        if any || want_bin {
            search(&dirs.bin, &name, Kind::Bin, &mut bins);
        }
        if any || want_man {
            search(&dirs.man, &name, Kind::Man, &mut mans);
        }
        if any || want_src {
            search(&dirs.src, &name, Kind::Src, &mut srcs);
        }
        if unusual {
            // -u: only names that lack one entry of each requested kind.
            let lacks = ((any || want_bin) && bins.len() != 1)
                || ((any || want_man) && mans.len() != 1)
                || ((any || want_src) && srcs.len() != 1);
            if !lacks {
                continue;
            }
        }
        let mut line = format!("{}:", name);
        for path in bins.iter().chain(&mans).chain(&srcs) {
            line.push(' ');
            line.push_str(path);
        }
        println!("{}", line);
    }
    Ok(())
}

pub fn uu_app() -> Command {
    let dirs = |id: &'static str, short: char, help: &'static str| {
        Arg::new(id)
            .short(short)
            .value_name("DIRS")
            .num_args(1..)
            .action(ArgAction::Append)
            .help(help)
    };
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about("Locate the binary, source, and manual-page files for a command.")
        .override_usage("whereis [options] [-BMS <dir>... -f] <name>")
        .infer_long_args(true)
        .arg(
            Arg::new("bin")
                .short('b')
                .action(ArgAction::SetTrue)
                .help("search only for binaries"),
        )
        .arg(dirs("bin-dirs", 'B', "define binaries lookup path"))
        .arg(
            Arg::new("man")
                .short('m')
                .action(ArgAction::SetTrue)
                .help("search only for manuals and infos"),
        )
        .arg(dirs("man-dirs", 'M', "define man and info lookup path"))
        .arg(
            Arg::new("source")
                .short('s')
                .action(ArgAction::SetTrue)
                .help("search only for sources"),
        )
        .arg(dirs("source-dirs", 'S', "define sources lookup path"))
        .arg(
            Arg::new("end-of-dirs")
                .short('f')
                .action(ArgAction::SetTrue)
                .help("terminate <dirs> argument list"),
        )
        .arg(
            Arg::new("unusual")
                .short('u')
                .action(ArgAction::SetTrue)
                .help("search for unusual entries"),
        )
        .arg(
            Arg::new("list")
                .short('l')
                .action(ArgAction::SetTrue)
                .help("output effective lookup paths"),
        )
        .arg(
            Arg::new("name")
                .action(ArgAction::Append)
                .value_name("name"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_names() {
        assert_eq!(base_name("/usr/bin/ls"), "ls");
        assert_eq!(base_name("ls.1.gz"), "ls.1.gz");
        assert_eq!(base_name("python3.12"), "python3.12");
        assert_eq!(base_name("vim"), "vim");
    }

    #[test]
    fn matching() {
        assert!(entry_matches("ls", "ls", Kind::Bin));
        assert!(!entry_matches("lsblk", "ls", Kind::Bin));
        assert!(entry_matches("ls.1.gz", "ls", Kind::Man));
        assert!(!entry_matches("lsblk.8", "ls", Kind::Man));
        assert!(!entry_matches("ls.1", "ls", Kind::Bin));
        assert!(entry_matches("python3.1.gz", "python3", Kind::Man));
        assert!(!entry_matches("python3.12.1.gz", "python3", Kind::Man));
        assert!(entry_matches("ls.1.gz", "ls.1", Kind::Man));
        assert!(entry_matches("bash.info.gz", "bash", Kind::Man));
    }
}
