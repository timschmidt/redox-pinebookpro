extern crate termion;

use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process;

use termion::event::Key;
use termion::input::TermRead;
use termion::raw::IntoRawMode;

static MAN_PAGE: &str = /* @MANSTART{less} */ r#"
NAME
    less - view a text file.

SYNOPSIS
    less [options] [+G | +/pattern | +N] [file...]

DESCRIPTION
    This utility views text files, one screen at a time. If no file is given, or the file is "-",
    standard input is used. When standard output is not a terminal, the input is copied to it
    unchanged.

    Options are also read from the LESS environment variable, before the command line (git sets
    LESS=FRX for its pager).

OPTIONS
    --help, -h
        Print this manual page.
    --version, -V
        Print the version.
    -r, -R, --raw-control-chars, --RAW-CONTROL-CHARS
        Display escape sequences (colours) as-is instead of as ^[.
    -F, --quit-if-one-screen
        Print the text and exit if it fits on one screen.
    -X, --no-init
        Do not switch to the alternate screen; the text stays visible after exit.
    -S, --chop-long-lines
        Cut long lines at the screen edge instead of wrapping them.
    -i, --ignore-case
        Searches ignore case unless the pattern contains upper case letters.
    -I, --IGNORE-CASE
        Searches always ignore case.
    +G, +/pattern, +N
        Start at the end, at the first match of pattern, or at line N.

    Other options of GNU less are accepted and ignored.

COMMANDS
    q Q                     quit (to the next file, if any)
    j k  Down Up  Enter y   one line down / up
    Space f b  PgDn PgUp    one screen down / up
    d u                     half a screen down / up
    g < Home    G > End     first / last line (Ng: line N)
    /pattern  ?pattern      search forward / backward
    n N                     repeat the search / in the other direction
    r ^L                    redraw
    h                       show the commands

AUTHOR
    This program was written by MovingtoMars and Ticki for Redox OS. Bugs, issues, or feature
    requests should be reported in the Gitlab repository, 'redox-os/extrautils'.

COPYRIGHT
    Copyright (c) 2016 MovingtoMars

    Permission is hereby granted, free of charge, to any person obtaining a copy of this software
    and associated documentation files (the "Software"), to deal in the Software without
    restriction, including without limitation the rights to use, copy, modify, merge, publish,
    distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
    Software is furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in all copies or
    substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
    BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
    NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
    DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
    OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
"#; /* @MANEND */

const HELP_LINE: &str =
    "q quit  j/k line  Space/b page  d/u half  g/G top/end  /? search  n/N next/prev";

#[derive(Clone, Copy, PartialEq)]
enum CaseMode {
    Sensitive,
    Smart,
    Insensitive,
}

#[derive(Clone)]
enum Start {
    Top,
    End,
    Line(usize),
    Search(String),
}

struct Options {
    raw: bool,
    quit_if_one_screen: bool,
    no_init: bool,
    chop: bool,
    case: CaseMode,
    start: Start,
    files: Vec<String>,
}

/// GNU less options that take a value (as `-xN` or `-x N`).
const OPTS_WITH_VALUE: &str = "bhjkoOpPtTxyzD#";

fn parse_options(args: &[String], opts: &mut Options, allow_files: bool) {
    let mut i = 0;
    let mut only_files = false;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if only_files || arg == "-" || !(arg.starts_with('-') || arg.starts_with('+')) {
            if allow_files {
                opts.files.push(arg.clone());
            }
            continue;
        }
        if arg == "--" {
            only_files = true;
            continue;
        }
        if let Some(cmd) = arg.strip_prefix('+') {
            opts.start = if cmd == "G" {
                Start::End
            } else if let Some(pattern) = cmd.strip_prefix('/') {
                Start::Search(pattern.to_string())
            } else if let Ok(n) = cmd.parse::<usize>() {
                Start::Line(n)
            } else {
                opts.start.clone()
            };
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or("");
            match name {
                "help" => {
                    print!("{}", MAN_PAGE);
                    process::exit(0);
                }
                "version" => {
                    println!("less (Redox extrautils) {}", env!("CARGO_PKG_VERSION"));
                    process::exit(0);
                }
                "raw-control-chars" | "RAW-CONTROL-CHARS" => opts.raw = true,
                "quit-if-one-screen" => opts.quit_if_one_screen = true,
                "no-init" => opts.no_init = true,
                "chop-long-lines" => opts.chop = true,
                "ignore-case" => opts.case = CaseMode::Smart,
                "IGNORE-CASE" => opts.case = CaseMode::Insensitive,
                _ => {}
            }
            continue;
        }
        for (pos, c) in arg.char_indices().skip(1) {
            match c {
                'h' if arg == "-h" => {
                    print!("{}", MAN_PAGE);
                    process::exit(0);
                }
                'V' => {
                    println!("less (Redox extrautils) {}", env!("CARGO_PKG_VERSION"));
                    process::exit(0);
                }
                'r' | 'R' => opts.raw = true,
                'F' => opts.quit_if_one_screen = true,
                'X' => opts.no_init = true,
                'S' => opts.chop = true,
                'i' => opts.case = CaseMode::Smart,
                'I' => opts.case = CaseMode::Insensitive,
                _ if OPTS_WITH_VALUE.contains(c) => {
                    // The value is the rest of this argument, or the next one.
                    if pos + c.len_utf8() == arg.len() {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
        }
    }
}

/// One screen row: what to print, and its text without escape sequences.
struct Row {
    text: String,
    plain: String,
    line: usize,
}

/// Remove backspace overstrikes ("a\x08a" bold, "_\x08a" underline), as man pages use.
fn strip_overstrike(line: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(line.len());
    for c in line.chars() {
        if c == '\x08' {
            out.pop();
        } else {
            out.push(c);
        }
    }
    out.into_iter().collect()
}

fn layout(content: &str, width: usize, opts: &Options) -> Vec<Row> {
    let width = width.max(1);
    let mut rows = Vec::new();
    // Colours set and not yet reset, re-sent at the start of each row so a
    // row shown on its own (after scrolling) keeps them.
    let mut active_sgr = String::new();

    for (line_no, line) in content.split_inclusive('\n').enumerate() {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line = if line.contains('\x08') {
            strip_overstrike(line)
        } else {
            line.to_string()
        };

        let mut text = active_sgr.clone();
        let mut plain = String::new();
        let mut col = 0;
        let mut chopped = false;
        let mut chars = line.chars().peekable();

        let finish_row = |text: &mut String, plain: &mut String, rows: &mut Vec<Row>| {
            if opts.raw {
                text.push_str("\x1b[0m");
            }
            rows.push(Row {
                text: std::mem::take(text),
                plain: std::mem::take(plain),
                line: line_no,
            });
        };

        while let Some(c) = chars.next() {
            if c == '\x1b' && opts.raw {
                // Escape sequence: CSI (ESC [ ... final), OSC (ESC ] ... BEL
                // or ESC \), or a two-character one. Zero width.
                let mut seq = String::from(c);
                match chars.next() {
                    Some('[') => {
                        seq.push('[');
                        for c in chars.by_ref() {
                            seq.push(c);
                            if ('\x40'..='\x7e').contains(&c) {
                                break;
                            }
                        }
                        if seq.ends_with('m') {
                            if seq == "\x1b[m" || seq == "\x1b[0m" {
                                active_sgr.clear();
                            } else {
                                active_sgr.push_str(&seq);
                            }
                        }
                    }
                    Some(']') => {
                        seq.push(']');
                        while let Some(c) = chars.next() {
                            seq.push(c);
                            if c == '\x07' {
                                break;
                            }
                            if c == '\x1b' && chars.peek() == Some(&'\\') {
                                seq.push(chars.next().unwrap());
                                break;
                            }
                        }
                    }
                    Some(c) => seq.push(c),
                    None => {}
                }
                text.push_str(&seq);
                continue;
            }

            let (shown, w): (String, usize) = match c {
                '\t' => (" ".repeat(8 - col % 8), 8 - col % 8),
                c if (c as u32) < 0x20 || c == '\x7f' => {
                    let caret = if c == '\x7f' { '?' } else { (c as u8 + b'@') as char };
                    (format!("^{}", caret), 2)
                }
                c => (c.to_string(), 1),
            };

            if col + w > width {
                if opts.chop {
                    chopped = true;
                    continue;
                }
                finish_row(&mut text, &mut plain, &mut rows);
                text.push_str(&active_sgr);
                col = 0;
            }
            if !chopped {
                text.push_str(&shown);
                plain.push_str(&shown);
                col += w;
            }
        }
        finish_row(&mut text, &mut plain, &mut rows);
    }
    rows
}

fn terminal_size() -> (usize, usize) {
    let env_num = |name| env::var(name).ok().and_then(|v| v.parse::<usize>().ok());
    match termion::terminal_size() {
        Ok((w, h)) if w > 0 && h > 1 => (w as usize, h as usize),
        _ => (
            env_num("COLUMNS").filter(|&w| w > 0).unwrap_or(80),
            env_num("LINES").filter(|&h| h > 1).unwrap_or(24),
        ),
    }
}

fn matches(plain: &str, pattern: &str, case: CaseMode) -> bool {
    let fold = match case {
        CaseMode::Sensitive => false,
        CaseMode::Insensitive => true,
        CaseMode::Smart => !pattern.chars().any(char::is_uppercase),
    };
    if fold {
        plain.to_lowercase().contains(&pattern.to_lowercase())
    } else {
        plain.contains(pattern)
    }
}

/// Index of the next row (after `from` going forward, before it going
/// backward) whose text contains `pattern`.
fn search(rows: &[Row], from: usize, pattern: &str, forward: bool, case: CaseMode) -> Option<usize> {
    if forward {
        (from + 1..rows.len()).find(|&i| matches(&rows[i].plain, pattern, case))
    } else {
        (0..from.min(rows.len())).rev().find(|&i| matches(&rows[i].plain, pattern, case))
    }
}

struct Pager<'a, W: Write> {
    out: W,
    rows: &'a [Row],
    title: &'a str,
    width: usize,
    body: usize,
    top: usize,
    message: Option<String>,
}

impl<'a, W: Write> Pager<'a, W> {
    fn max_top(&self) -> usize {
        self.rows.len().saturating_sub(self.body)
    }

    fn scroll_to(&mut self, top: isize) {
        self.top = top.clamp(0, self.max_top() as isize) as usize;
    }

    fn draw(&mut self) -> io::Result<()> {
        write!(self.out, "{}", termion::cursor::Goto(1, 1))?;
        for i in 0..self.body {
            write!(self.out, "{}", termion::clear::CurrentLine)?;
            match self.rows.get(self.top + i) {
                Some(row) => write!(self.out, "{}", row.text)?,
                None => write!(self.out, "~")?,
            }
            write!(self.out, "\r\n")?;
        }
        self.draw_status()
    }

    fn draw_status(&mut self) -> io::Result<()> {
        let status = match self.message.take() {
            Some(message) => message,
            None => {
                let first = self.rows.get(self.top).map_or(0, |r| r.line + 1);
                let last_row = (self.top + self.body).min(self.rows.len());
                let last = last_row
                    .checked_sub(1)
                    .and_then(|i| self.rows.get(i))
                    .map_or(0, |r| r.line + 1);
                let total = self.rows.last().map_or(0, |r| r.line + 1);
                if last_row >= self.rows.len() {
                    format!("{} lines {}-{}/{} (END)", self.title, first, last, total)
                } else {
                    let pct = last_row * 100 / self.rows.len().max(1);
                    format!("{} lines {}-{}/{} {}%", self.title, first, last, total, pct)
                }
            }
        };
        let status: String = status.chars().take(self.width.saturating_sub(1)).collect();
        write!(
            self.out,
            "{}{}{}{}{}",
            termion::cursor::Goto(1, (self.body + 1) as u16),
            termion::clear::CurrentLine,
            termion::style::Invert,
            status,
            termion::style::Reset
        )?;
        self.out.flush()
    }

    /// Read a search pattern on the status line. None if cancelled.
    fn prompt(&mut self, keys: &mut dyn Iterator<Item = io::Result<Key>>, lead: char) -> io::Result<Option<String>> {
        let mut pattern = String::new();
        loop {
            write!(
                self.out,
                "{}{}{}{}",
                termion::cursor::Goto(1, (self.body + 1) as u16),
                termion::clear::CurrentLine,
                lead,
                pattern
            )?;
            self.out.flush()?;
            match keys.next() {
                Some(Ok(Key::Char('\n'))) => return Ok(Some(pattern)),
                Some(Ok(Key::Char(c))) => pattern.push(c),
                Some(Ok(Key::Backspace)) => {
                    if pattern.pop().is_none() {
                        return Ok(None);
                    }
                }
                Some(Ok(Key::Esc)) | Some(Ok(Key::Ctrl('c'))) | Some(Ok(Key::Ctrl('g'))) => {
                    return Ok(None)
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(err),
                None => return Ok(None),
            }
        }
    }
}

fn page<W: Write>(
    out: W,
    tty: &mut dyn Read,
    rows: &[Row],
    title: &str,
    size: (usize, usize),
    opts: &Options,
) -> io::Result<W> {
    let mut pager = Pager {
        out,
        rows,
        title,
        width: size.0,
        body: size.1 - 1,
        top: 0,
        message: None,
    };
    let mut last_search: Option<(String, bool)> = None;

    let do_search = |pager: &mut Pager<W>, pattern: &str, forward: bool| {
        // Search from the top row (forward: rows below it).
        match search(pager.rows, pager.top, pattern, forward, opts.case) {
            Some(row) => pager.scroll_to(row as isize),
            None => pager.message = Some("Pattern not found".to_string()),
        }
    };

    match &opts.start {
        Start::Top => {}
        Start::End => pager.top = pager.max_top(),
        Start::Line(n) => {
            let row = rows.iter().position(|r| r.line + 1 >= *n).unwrap_or(rows.len());
            pager.scroll_to(row as isize);
        }
        Start::Search(pattern) => {
            if rows.first().is_some_and(|r| matches(&r.plain, pattern, opts.case)) {
                // The first row matches: stay at the top.
            } else {
                do_search(&mut pager, pattern, true);
            }
            last_search = Some((pattern.clone(), true));
        }
    }
    pager.draw()?;

    let mut keys = tty.keys();
    let mut count: Option<usize> = None;
    while let Some(key) = keys.next() {
        let key = key?;
        let body = pager.body as isize;
        let n = count.take();
        let times = n.unwrap_or(1) as isize;
        let top = pager.top as isize;
        match key {
            Key::Char(c) if c.is_ascii_digit() => {
                count = Some(n.unwrap_or(0) * 10 + c.to_digit(10).unwrap() as usize);
                continue;
            }
            Key::Char('q') | Key::Char('Q') | Key::Ctrl('c') => break,
            Key::Down | Key::Char('j') | Key::Char('\n') | Key::Char('e') | Key::Ctrl('n')
            | Key::Ctrl('e') => pager.scroll_to(top + times),
            Key::Up | Key::Char('k') | Key::Char('y') | Key::Ctrl('p') | Key::Ctrl('y') => {
                pager.scroll_to(top - times)
            }
            Key::PageDown | Key::Char(' ') | Key::Char('f') | Key::Ctrl('f') | Key::Ctrl('v') => {
                pager.scroll_to(top + times * body)
            }
            Key::PageUp | Key::Char('b') | Key::Ctrl('b') => pager.scroll_to(top - times * body),
            Key::Char('d') | Key::Ctrl('d') => pager.scroll_to(top + times * (body / 2).max(1)),
            Key::Char('u') | Key::Ctrl('u') => pager.scroll_to(top - times * (body / 2).max(1)),
            Key::Char('g') | Key::Char('<') | Key::Home => match n {
                Some(line) => {
                    let row = rows.iter().position(|r| r.line + 1 >= line).unwrap_or(rows.len());
                    pager.scroll_to(row as isize)
                }
                None => pager.scroll_to(0),
            },
            Key::Char('G') | Key::Char('>') | Key::End => match n {
                Some(line) => {
                    let row = rows.iter().position(|r| r.line + 1 >= line).unwrap_or(rows.len());
                    pager.scroll_to(row as isize)
                }
                None => pager.scroll_to(pager.max_top() as isize),
            },
            Key::Char(lead @ ('/' | '?')) => {
                let forward = lead == '/';
                match pager.prompt(&mut keys, lead)? {
                    Some(pattern) => {
                        let pattern = if pattern.is_empty() {
                            match &last_search {
                                Some((p, _)) => p.clone(),
                                None => String::new(),
                            }
                        } else {
                            pattern
                        };
                        if !pattern.is_empty() {
                            do_search(&mut pager, &pattern, forward);
                            last_search = Some((pattern, forward));
                        }
                    }
                    None => {}
                }
            }
            Key::Char(c @ ('n' | 'N')) => match &last_search {
                Some((pattern, forward)) => {
                    let forward = if c == 'n' { *forward } else { !*forward };
                    let pattern = pattern.clone();
                    do_search(&mut pager, &pattern, forward);
                }
                None => pager.message = Some("No previous search".to_string()),
            },
            Key::Char('h') | Key::Char('H') => pager.message = Some(HELP_LINE.to_string()),
            Key::Char('r') | Key::Ctrl('l') | Key::Ctrl('r') => {}
            _ => continue,
        }
        pager.draw()?;
    }
    Ok(pager.out)
}

fn read_input(name: &str) -> io::Result<String> {
    let mut bytes = Vec::new();
    if name == "-" {
        io::stdin().lock().read_to_end(&mut bytes)?;
    } else {
        File::open(name)?.read_to_end(&mut bytes)?;
    }
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

/// Where keys come from: the terminal on stderr (as less falls back to), or
/// on stdin when the text does not come from stdin, else termion's tty. On
/// Redox termion opens $TTY, which a program started on another terminal
/// (a pty, a terminal emulator) can inherit stale: keys then never arrive.
fn keyboard(opts: &Options) -> io::Result<File> {
    use std::os::fd::AsFd;
    let stderr = io::stderr();
    if termion::is_tty(&stderr) {
        return Ok(File::from(stderr.as_fd().try_clone_to_owned()?));
    }
    let stdin = io::stdin();
    if termion::is_tty(&stdin) && !opts.files.iter().any(|f| f == "-") {
        return Ok(File::from(stdin.as_fd().try_clone_to_owned()?));
    }
    termion::get_tty()
}

fn main() {
    let mut opts = Options {
        raw: false,
        quit_if_one_screen: false,
        no_init: false,
        chop: false,
        case: CaseMode::Sensitive,
        start: Start::Top,
        files: Vec::new(),
    };
    if let Ok(less_env) = env::var("LESS") {
        let words: Vec<String> = less_env
            .split_whitespace()
            .map(|w| if w.starts_with('-') || w.starts_with('+') { w.to_string() } else { format!("-{}", w) })
            .collect();
        parse_options(&words, &mut opts, false);
    }
    let args: Vec<String> = env::args().skip(1).collect();
    parse_options(&args, &mut opts, true);
    if opts.files.is_empty() {
        opts.files.push("-".to_string());
    }

    let stdout = io::stdout();
    let mut status = 0;

    // Not a terminal: behave like cat, as less does.
    if !termion::is_tty(&stdout) {
        let mut out = stdout.lock();
        for name in &opts.files {
            let result = if name == "-" {
                io::copy(&mut io::stdin().lock(), &mut out).map(|_| ())
            } else {
                File::open(name).and_then(|mut f| io::copy(&mut f, &mut out).map(|_| ()))
            };
            if let Err(err) = result {
                if err.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                eprintln!("less: {}: {}", name, err);
                status = 1;
            }
        }
        process::exit(status);
    }

    let mut tty = match keyboard(&opts) {
        Ok(tty) => tty,
        Err(err) => {
            eprintln!("less: cannot open the terminal: {}", err);
            process::exit(1);
        }
    };

    for name in opts.files.clone() {
        let content = match read_input(&name) {
            Ok(content) => content,
            Err(err) => {
                eprintln!("less: {}: {}", name, err);
                status = 1;
                continue;
            }
        };
        let size = terminal_size();
        let rows = layout(&content, size.0, &opts);
        let title = if name == "-" { "(stdin)" } else { name.as_str() };

        if opts.quit_if_one_screen && rows.len() < size.1 {
            let mut out = stdout.lock();
            for row in &rows {
                let _ = write!(out, "{}\n", row.text);
            }
            let _ = out.flush();
            continue;
        }

        let result = (|| -> io::Result<()> {
            let mut out = stdout.lock().into_raw_mode()?;
            if !opts.no_init {
                write!(out, "\x1b[?1049h")?;
            }
            write!(out, "{}", termion::cursor::Hide)?;
            let mut out = page(out, &mut tty, &rows, title, size, &opts)?;
            if opts.no_init {
                write!(
                    out,
                    "\r{}{}",
                    termion::clear::CurrentLine,
                    termion::cursor::Show
                )?;
            } else {
                write!(out, "{}\x1b[?1049l", termion::cursor::Show)?;
            }
            out.flush()
        })();
        if let Err(err) = result {
            let _ = write!(io::stdout(), "{}\x1b[?1049l", termion::cursor::Show);
            eprintln!("less: {}", err);
            status = 1;
        }
    }
    process::exit(status);
}
