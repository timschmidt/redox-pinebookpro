// This file is part of the uutils diffutils package.
//
// For the full copyright and license information, please view the LICENSE-*
// files that was distributed with this source code.

//! diff3: compare three files line by line (MYFILE OLDFILE YOURFILE), in
//! the output formats of GNU diff3.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::iter::Peekable;
use std::process::ExitCode;

const HELP: &str = "\
Usage: diff3 [OPTION]... MYFILE OLDFILE YOURFILE
Compare three files line by line.

  -A, --show-all              output all changes, bracketing conflicts
  -e, --ed                    output ed script incorporating changes
                                from OLDFILE to YOURFILE into MYFILE
  -E, --show-overlap          like -e, but bracket conflicts
  -3, --easy-only             like -e, but incorporate only nonoverlapping changes
  -x, --overlap-only          like -e, but incorporate only overlapping changes
  -X                          like -x, but bracket conflicts
  -i                          append 'w' and 'q' commands to ed scripts
  -m, --merge                 output actual merged file, according to
                                -A if no other options are given
  -a, --text                  treat all files as text
      --strip-trailing-cr     strip trailing carriage return on input
  -T, --initial-tab           make tabs line up by prepending a tab
  -L, --label=LABEL           use LABEL instead of file name
                                (can be repeated up to three times)
      --help                  display this help and exit
  -v, --version               output version information and exit

The default output format is a somewhat human-readable representation of
the changes.

The -e, -E, -x, -X (and corresponding long) options cause an ed script
to be output instead of the default.

Finally, the -m (--merge) option causes diff3 to do the merge internally
and output the actual merged file.  For unusual input, this is more
robust than using ed.

If a FILE is '-', read standard input.
Exit status is 0 if successful, 1 if conflicts, 2 if trouble.
";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EdMode {
    /// -e: all changes from OLDFILE to YOURFILE, conflicts not bracketed.
    Ed,
    /// -E
    ShowOverlap,
    /// -x
    OverlapOnly,
    /// -X
    OverlapOnlyFlagged,
    /// -3
    EasyOnly,
    /// -A
    ShowAll,
}

#[derive(Default, Debug)]
struct Options {
    mode: Option<EdMode>,
    merge: bool,
    final_write: bool,
    initial_tab: bool,
    strip_cr: bool,
    labels: Vec<String>,
    files: Vec<OsString>,
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("diff3: {msg}");
    eprintln!("diff3: Try 'diff3 --help' for more information.");
    ExitCode::from(2)
}

fn set_mode(opts: &mut Options, mode: EdMode) -> Result<(), String> {
    match opts.mode {
        Some(m) if m != mode => Err("incompatible options".to_string()),
        _ => {
            opts.mode = Some(mode);
            Ok(())
        }
    }
}

fn parse<I: Iterator<Item = OsString>>(args: I) -> Result<Option<Options>, String> {
    let mut opts = Options::default();
    let mut args = args.peekable();
    let mut only_files = false;
    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy().into_owned();
        if only_files || s == "-" || !s.starts_with('-') {
            opts.files.push(arg);
            continue;
        }
        if s == "--" {
            only_files = true;
            continue;
        }
        if let Some(long) = s.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            match name {
                "show-all" => set_mode(&mut opts, EdMode::ShowAll)?,
                "ed" => set_mode(&mut opts, EdMode::Ed)?,
                "show-overlap" => set_mode(&mut opts, EdMode::ShowOverlap)?,
                "easy-only" => set_mode(&mut opts, EdMode::EasyOnly)?,
                "overlap-only" => set_mode(&mut opts, EdMode::OverlapOnly)?,
                "merge" => opts.merge = true,
                "text" => {}
                "strip-trailing-cr" => opts.strip_cr = true,
                "initial-tab" => opts.initial_tab = true,
                "label" | "diff-program" => {
                    let v = match value {
                        Some(v) => v,
                        None => args
                            .next()
                            .ok_or_else(|| format!("option '--{name}' requires an argument"))?
                            .to_string_lossy()
                            .into_owned(),
                    };
                    if name == "label" {
                        opts.labels.push(v);
                    }
                }
                "help" => {
                    print!("{HELP}");
                    return Ok(None);
                }
                "version" => {
                    println!("diff3 (uutils diffutils) {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                _ => return Err(format!("unrecognized option '--{name}'")),
            }
            continue;
        }
        let flags: Vec<char> = s[1..].chars().collect();
        let mut k = 0;
        while k < flags.len() {
            match flags[k] {
                'A' => set_mode(&mut opts, EdMode::ShowAll)?,
                'e' => set_mode(&mut opts, EdMode::Ed)?,
                'E' => set_mode(&mut opts, EdMode::ShowOverlap)?,
                'x' => set_mode(&mut opts, EdMode::OverlapOnly)?,
                'X' => set_mode(&mut opts, EdMode::OverlapOnlyFlagged)?,
                '3' => set_mode(&mut opts, EdMode::EasyOnly)?,
                'i' => opts.final_write = true,
                'm' => opts.merge = true,
                'a' => {}
                'T' => opts.initial_tab = true,
                'v' => {
                    println!("diff3 (uutils diffutils) {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                'L' => {
                    let rest: String = flags[k + 1..].iter().collect();
                    let v = if rest.is_empty() {
                        args.next()
                            .ok_or_else(|| "option requires an argument -- 'L'".to_string())?
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        rest
                    };
                    opts.labels.push(v);
                    k = flags.len();
                    continue;
                }
                c => return Err(format!("invalid option -- '{c}'")),
            }
            k += 1;
        }
    }
    if opts.labels.len() > 3 {
        return Err("too many file label options".to_string());
    }
    if opts.merge && opts.final_write {
        return Err("incompatible options".to_string());
    }
    if opts.final_write && opts.mode.is_none() {
        // GNU: -i without an ed-script option means -e.
        opts.mode = Some(EdMode::Ed);
    }
    match opts.files.len() {
        0 => return Err("missing operand".to_string()),
        1 | 2 => {
            let last = opts.files.last().unwrap().to_string_lossy().into_owned();
            return Err(format!("missing operand after '{last}'"));
        }
        3 => {}
        _ => {
            let extra = opts.files[3].to_string_lossy().into_owned();
            return Err(format!("extra operand '{extra}'"));
        }
    }
    if opts.files.iter().filter(|f| *f == "-").count() > 1 {
        return Err("'-' specified for more than one input file".to_string());
    }
    Ok(Some(opts))
}

fn read_file(path: &OsString, strip_cr: bool) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    if path == "-" {
        io::stdin().lock().read_to_end(&mut data)?;
    } else {
        data = std::fs::read(path)?;
    }
    if strip_cr {
        let mut out = Vec::with_capacity(data.len());
        for (i, &c) in data.iter().enumerate() {
            if c == b'\r' && data.get(i + 1) == Some(&b'\n') {
                continue;
            }
            out.push(c);
        }
        data = out;
    }
    Ok(data)
}

/// Lines including their newline; the last one may lack it.
fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &c) in data.iter().enumerate() {
        if c == b'\n' {
            lines.push(&data[start..=i]);
            start = i + 1;
        }
    }
    if start < data.len() {
        lines.push(&data[start..]);
    }
    lines
}

/// A changed region of a two-way diff: lines `o.0..o.1` of OLDFILE became
/// lines `x.0..x.1` of the other file (0-based, half-open).
#[derive(Debug, Clone, Copy)]
struct Hunk {
    o: (usize, usize),
    x: (usize, usize),
}

fn hunks(o: &[&[u8]], x: &[&[u8]]) -> Vec<Hunk> {
    let mut res = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut cur: Option<(usize, usize)> = None;
    for r in diff::slice(o, x) {
        match r {
            diff::Result::Both(..) => {
                if let Some((si, sj)) = cur.take() {
                    res.push(Hunk {
                        o: (si, i),
                        x: (sj, j),
                    });
                }
                i += 1;
                j += 1;
            }
            diff::Result::Left(_) => {
                cur.get_or_insert((i, j));
                i += 1;
            }
            diff::Result::Right(_) => {
                cur.get_or_insert((i, j));
                j += 1;
            }
        }
    }
    if let Some((si, sj)) = cur {
        res.push(Hunk {
            o: (si, i),
            x: (sj, j),
        });
    }
    // Where a run of equal lines makes the place of an insertion or
    // deletion ambiguous, GNU diff puts it last (shift_boundaries); the
    // diff crate puts it first. Slide pure insertions and deletions down
    // over the unchanged lines that allow it, as GNU does.
    for k in 0..res.len() {
        let limit_o = res.get(k + 1).map_or(o.len(), |h| h.o.0);
        let limit_x = res.get(k + 1).map_or(x.len(), |h| h.x.0);
        let h = &mut res[k];
        if h.x.0 == h.x.1 {
            while h.o.1 < limit_o && o[h.o.0] == o[h.o.1] {
                h.o = (h.o.0 + 1, h.o.1 + 1);
                h.x = (h.x.0 + 1, h.x.1 + 1);
            }
        } else if h.o.0 == h.o.1 {
            while h.x.1 < limit_x && x[h.x.0] == x[h.x.1] {
                h.o = (h.o.0 + 1, h.o.1 + 1);
                h.x = (h.x.0 + 1, h.x.1 + 1);
            }
        }
    }
    res
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// All three differ ("====").
    All,
    /// Only MYFILE differs ("====1").
    Mine,
    /// MYFILE and YOURFILE made the same change ("====2").
    Older,
    /// Only YOURFILE differs ("====3").
    Yours,
}

/// A block of the three-way comparison. Ranges are 0-based, half-open;
/// `r[0]` is MYFILE, `r[1]` OLDFILE, `r[2]` YOURFILE.
#[derive(Debug, Clone, Copy)]
struct Block {
    r: [(usize, usize); 3],
    kind: Kind,
}

fn side_range(
    h: &[Hunk],
    group: &[usize],
    os: usize,
    oe: usize,
    delta: &mut isize,
) -> (usize, usize) {
    if group.is_empty() {
        let s = (os as isize + *delta) as usize;
        let e = (oe as isize + *delta) as usize;
        (s, e)
    } else {
        let f = h[group[0]];
        let l = h[*group.last().unwrap()];
        *delta = l.x.1 as isize - l.o.1 as isize;
        (f.x.0 - (f.o.0 - os), l.x.1 + (oe - l.o.1))
    }
}

fn blocks(mine: &[&[u8]], older: &[&[u8]], yours: &[&[u8]]) -> Vec<Block> {
    let ha = hunks(older, mine);
    let hb = hunks(older, yours);
    let (mut ia, mut ib) = (0, 0);
    let (mut da, mut db) = (0isize, 0isize);
    let mut res = Vec::new();
    while ia < ha.len() || ib < hb.len() {
        let (mut ga, mut gb) = (Vec::new(), Vec::new());
        let take_a = ib >= hb.len() || (ia < ha.len() && ha[ia].o.0 <= hb[ib].o.0);
        let (os, mut oe) = if take_a {
            ga.push(ia);
            ia += 1;
            ha[ia - 1].o
        } else {
            gb.push(ib);
            ib += 1;
            hb[ib - 1].o
        };
        // Hunks that overlap or touch the block in OLDFILE belong to it.
        loop {
            if ia < ha.len() && ha[ia].o.0 <= oe {
                oe = oe.max(ha[ia].o.1);
                ga.push(ia);
                ia += 1;
            } else if ib < hb.len() && hb[ib].o.0 <= oe {
                oe = oe.max(hb[ib].o.1);
                gb.push(ib);
                ib += 1;
            } else {
                break;
            }
        }
        let a = side_range(&ha, &ga, os, oe, &mut da);
        let b = side_range(&hb, &gb, os, oe, &mut db);
        let kind = match (ga.is_empty(), gb.is_empty()) {
            (false, true) => Kind::Mine,
            (true, false) => Kind::Yours,
            _ => {
                if mine[a.0..a.1] == yours[b.0..b.1] {
                    Kind::Older
                } else {
                    Kind::All
                }
            }
        };
        res.push(Block {
            r: [a, (os, oe), b],
            kind,
        });
    }
    res
}

fn range_str(r: (usize, usize)) -> String {
    match r.1 - r.0 {
        0 => format!("{}a", r.0),
        1 => format!("{}c", r.0 + 1),
        _ => format!("{},{}c", r.0 + 1, r.1),
    }
}

fn normal_output(
    out: &mut impl Write,
    files: [&[&[u8]]; 3],
    blocks: &[Block],
    tab: bool,
) -> io::Result<()> {
    for b in blocks {
        let (header, order, print): (&str, [usize; 3], [bool; 3]) = match b.kind {
            Kind::All => ("====", [0, 1, 2], [true, true, true]),
            Kind::Mine => ("====1", [0, 1, 2], [true, false, true]),
            Kind::Yours => ("====3", [0, 1, 2], [false, true, true]),
            Kind::Older => ("====2", [0, 2, 1], [false, true, true]),
        };
        writeln!(out, "{header}")?;
        for (n, &f) in order.iter().enumerate() {
            writeln!(out, "{}:{}", f + 1, range_str(b.r[f]))?;
            if print[n] {
                for line in &files[f][b.r[f].0..b.r[f].1] {
                    out.write_all(if tab { b"\t" } else { b"  " })?;
                    out.write_all(line)?;
                    if !line.ends_with(b"\n") {
                        out.write_all(b"\n\\ No newline at end of file\n")?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Which blocks an ed script or merge includes, and whether as a bracketed
/// conflict (GNU diff3's rules).
fn selected(kind: Kind, mode: EdMode) -> Option<bool> {
    let show_2nd = mode == EdMode::ShowAll;
    let overlap_only = matches!(mode, EdMode::OverlapOnly | EdMode::OverlapOnlyFlagged);
    let simple_only = mode == EdMode::EasyOnly;
    // GNU diff3 (3.12) documents -X as "like -x, but bracket conflicts"
    // but does not bracket them: -X behaves as -x. Do the same.
    let flagging = matches!(mode, EdMode::ShowAll | EdMode::ShowOverlap);
    match kind {
        Kind::Mine => None,
        Kind::Older => show_2nd.then_some(true),
        Kind::Yours => (!overlap_only).then_some(false),
        Kind::All => (!simple_only).then_some(flagging),
    }
}

/// Write lines for an ed "a"/"c" command; lines starting with '.' get an
/// extra '.', removed afterwards by undot().
fn dotlines(out: &mut impl Write, lines: &[&[u8]]) -> io::Result<bool> {
    let mut leading_dot = false;
    for line in lines {
        if line.first() == Some(&b'.') {
            leading_dot = true;
            out.write_all(b".")?;
        }
        out.write_all(line)?;
        if !line.ends_with(b"\n") {
            out.write_all(b"\n")?;
        }
    }
    Ok(leading_dot)
}

fn undot(out: &mut impl Write, leading_dot: bool, start: usize, num: usize) -> io::Result<()> {
    out.write_all(b".\n")?;
    if leading_dot {
        if num == 1 {
            writeln!(out, "{start}s/^\\.//")?;
        } else {
            writeln!(out, "{},{}s/^\\.//", start, start + num - 1)?;
        }
    }
    Ok(())
}

fn ed_output(
    out: &mut impl Write,
    files: [&[&[u8]]; 3],
    blocks: &[Block],
    mode: EdMode,
    labels: &[String; 3],
    final_write: bool,
) -> io::Result<bool> {
    let show_2nd = mode == EdMode::ShowAll;
    let mut conflicts = false;
    for b in blocks.iter().rev() {
        let Some(conflict) = selected(b.kind, mode) else {
            continue;
        };
        let (low0, high0) = (b.r[0].0 + 1, b.r[0].1);
        let older = &files[1][b.r[1].0..b.r[1].1];
        let yours = &files[2][b.r[2].0..b.r[2].1];
        if conflict {
            conflicts = true;
            writeln!(out, "{high0}a")?;
            let mut leading_dot = false;
            if b.kind == Kind::All {
                if show_2nd {
                    writeln!(out, "||||||| {}", labels[1])?;
                    leading_dot = dotlines(out, older)?;
                }
                out.write_all(b"=======\n")?;
                leading_dot |= dotlines(out, yours)?;
            }
            writeln!(out, ">>>>>>> {}", labels[2])?;
            undot(out, leading_dot, high0 + 2, older.len() + yours.len() + 1)?;
            if b.kind == Kind::All {
                write!(out, "{}a\n<<<<<<< {}\n.\n", low0 - 1, labels[0])?;
            } else {
                // A change both made (====2): OLDFILE's lines go first.
                write!(out, "{}a\n<<<<<<< {}\n", low0 - 1, labels[1])?;
                let leading_dot = dotlines(out, older)?;
                out.write_all(b"=======\n")?;
                undot(out, leading_dot, low0 + 1, older.len())?;
            }
        } else if yours.is_empty() {
            if low0 == high0 {
                writeln!(out, "{low0}d")?;
            } else {
                writeln!(out, "{low0},{high0}d")?;
            }
        } else {
            match high0 as isize - low0 as isize {
                -1 => writeln!(out, "{high0}a")?,
                0 => writeln!(out, "{high0}c")?,
                _ => writeln!(out, "{low0},{high0}c")?,
            }
            let leading_dot = dotlines(out, yours)?;
            undot(out, leading_dot, low0, yours.len())?;
        }
    }
    if final_write {
        out.write_all(b"w\nq\n")?;
    }
    Ok(conflicts)
}

fn merge_output(
    out: &mut impl Write,
    files: [&[&[u8]]; 3],
    blocks: &[Block],
    mode: EdMode,
    labels: &[String; 3],
) -> io::Result<bool> {
    let show_2nd = mode == EdMode::ShowAll;
    let mut conflicts = false;
    let mut next = 0;
    for b in blocks {
        let Some(conflict) = selected(b.kind, mode) else {
            continue;
        };
        for line in &files[0][next..b.r[0].0] {
            out.write_all(line)?;
        }
        if conflict {
            conflicts = true;
            if b.kind == Kind::All {
                writeln!(out, "<<<<<<< {}", labels[0])?;
                for line in &files[0][b.r[0].0..b.r[0].1] {
                    out.write_all(line)?;
                }
            }
            if show_2nd {
                // A change both made (====2) opens with OLDFILE's lines.
                let marker = if b.kind == Kind::All {
                    "|||||||"
                } else {
                    "<<<<<<<"
                };
                writeln!(out, "{marker} {}", labels[1])?;
                for line in &files[1][b.r[1].0..b.r[1].1] {
                    out.write_all(line)?;
                }
            }
            out.write_all(b"=======\n")?;
        }
        for line in &files[2][b.r[2].0..b.r[2].1] {
            out.write_all(line)?;
        }
        if conflict {
            writeln!(out, ">>>>>>> {}", labels[2])?;
        }
        next = b.r[0].1;
    }
    for line in &files[0][next..] {
        out.write_all(line)?;
    }
    Ok(conflicts)
}

pub fn main(mut args: Peekable<impl Iterator<Item = OsString>>) -> ExitCode {
    // The utility name.
    args.next();
    let opts = match parse(args) {
        Ok(Some(o)) => o,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => return fail(&msg),
    };
    let mut data = Vec::new();
    for f in &opts.files {
        match read_file(f, opts.strip_cr) {
            Ok(d) => data.push(d),
            Err(e) => {
                eprintln!(
                    "{}",
                    crate::utils::format_failure_to_read_input_file(
                        &OsString::from("diff3"),
                        f,
                        &e
                    )
                );
                return ExitCode::from(2);
            }
        }
    }
    let (mine, older, yours) = (
        split_lines(&data[0]),
        split_lines(&data[1]),
        split_lines(&data[2]),
    );
    let files = [&mine[..], &older[..], &yours[..]];
    let blocks = blocks(&mine, &older, &yours);
    let mut labels: [String; 3] =
        std::array::from_fn(|i| opts.files[i].to_string_lossy().into_owned());
    for (i, l) in opts.labels.iter().enumerate() {
        labels[i] = l.clone();
    }

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let result = if opts.merge {
        merge_output(
            &mut out,
            files,
            &blocks,
            opts.mode.unwrap_or(EdMode::ShowAll),
            &labels,
        )
    } else if let Some(mode) = opts.mode {
        ed_output(&mut out, files, &blocks, mode, &labels, opts.final_write)
    } else {
        normal_output(&mut out, files, &blocks, opts.initial_tab).map(|()| false)
    };
    match result.and_then(|c| out.flush().map(|()| c)) {
        Ok(true) => ExitCode::from(1),
        Ok(false) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("diff3: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mode: Option<EdMode>, merge: bool, m: &str, o: &str, y: &str) -> (String, bool) {
        let (m, o, y) = (
            split_lines(m.as_bytes()),
            split_lines(o.as_bytes()),
            split_lines(y.as_bytes()),
        );
        let files = [&m[..], &o[..], &y[..]];
        let bl = blocks(&m, &o, &y);
        let labels = ["m".to_string(), "o".to_string(), "y".to_string()];
        let mut out = Vec::new();
        let conflicts = if merge {
            merge_output(
                &mut out,
                files,
                &bl,
                mode.unwrap_or(EdMode::ShowAll),
                &labels,
            )
            .unwrap()
        } else if let Some(mode) = mode {
            ed_output(&mut out, files, &bl, mode, &labels, false).unwrap()
        } else {
            normal_output(&mut out, files, &bl, false).unwrap();
            false
        };
        (String::from_utf8(out).unwrap(), conflicts)
    }

    #[test]
    fn classifies_blocks() {
        let (out, _) = run(None, false, "a\nB\nc\nd\n", "a\nb\nc\nd\n", "a\nb\nc\nD\n");
        assert_eq!(
            out,
            "====1\n1:2c\n  B\n2:2c\n3:2c\n  b\n====3\n1:4c\n2:4c\n  d\n3:4c\n  D\n"
        );
        let (out, _) = run(None, false, "a\nX\n", "a\nb\n", "a\nX\n");
        assert_eq!(out, "====2\n1:2c\n3:2c\n  X\n2:2c\n  b\n");
    }

    #[test]
    fn merges_and_brackets_conflicts() {
        let (out, conflicts) = run(None, true, "a\nB\nc\nd\n", "a\nb\nc\nd\n", "a\nb2\nc\nD\n");
        assert!(conflicts);
        assert_eq!(
            out,
            "a\n<<<<<<< m\nB\n||||||| o\nb\n=======\nb2\n>>>>>>> y\nc\nD\n"
        );
        let (out, conflicts) = run(None, true, "a\nB\nc\nd\n", "a\nb\nc\nd\n", "a\nb\nc\nD\n");
        assert!(!conflicts);
        assert_eq!(out, "a\nB\nc\nD\n");
    }

    #[test]
    fn ed_script_is_reversed_and_dotted() {
        let (out, conflicts) = run(
            Some(EdMode::Ed),
            false,
            "a\nb\nc\n",
            "a\nb\nc\n",
            "a\n.\nc\nd\n",
        );
        assert!(!conflicts);
        assert_eq!(out, "3a\nd\n.\n2c\n..\n.\n2s/^\\.//\n");
    }
}
