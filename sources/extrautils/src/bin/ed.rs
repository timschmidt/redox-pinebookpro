// ed: the POSIX line editor (with GNU ed's common extensions: H, h, P, z,
// #, -p, -s, \< \> \+ \? \| in regular expressions).
//
// Text is kept byte for byte: each byte is held as the char of the same
// value (Latin-1), so files that are not UTF-8 survive editing, and regular
// expressions work on bytes as in the C locale.

extern crate fancy_regex;

use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{self, Command, Stdio};

use fancy_regex::Regex;

type EdResult<T> = Result<T, &'static str>;

const E_ADDR: &str = "Invalid address";
const E_CMD: &str = "Unknown command";
const E_SUFFIX: &str = "Invalid command suffix";
const E_UNEXP_ADDR: &str = "Unexpected address";
const E_NOMATCH: &str = "No match";
const E_NOPREV: &str = "No previous pattern";
const E_NOSUB: &str = "No previous substitution";
const E_MODIFIED: &str = "Warning: buffer modified";
const E_NOFILE: &str = "No current filename";
const E_OPEN: &str = "Cannot open input file";
const E_WRITE: &str = "Cannot open output file";
const E_DEST: &str = "Invalid destination";
const E_NESTED: &str = "Cannot nest global commands";
const E_UNDO: &str = "Nothing to undo";
const E_MARK: &str = "Invalid mark character";
const E_REGEX: &str = "Invalid regular expression";
const E_DELIM: &str = "Missing pattern delimiter";
const E_SHELL: &str = "Cannot run the shell";
const E_NOPREVCMD: &str = "No previous command";
const E_FILENAME: &str = "Invalid filename";

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn to_bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

#[derive(Clone)]
struct Line {
    id: u64,
    text: String,
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<Line>,
    cur: usize,
    modified: bool,
}

#[derive(Clone)]
enum RepPart {
    Lit(String),
    Whole,
    Group(usize),
}

/// Converts a POSIX basic regular expression (with GNU's \< \> \+ \? \|)
/// to the syntax of the regex engine.
fn bre_to_regex(bre: &str) -> EdResult<String> {
    let cs: Vec<char> = bre.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    // At the start of the RE or of a group: ^ anchors and * is literal.
    let mut at_start = true;
    while i < cs.len() {
        let c = cs[i];
        i += 1;
        let mut starts = false;
        match c {
            '\\' => {
                let Some(&n) = cs.get(i) else {
                    return Err(E_REGEX);
                };
                i += 1;
                match n {
                    '(' => {
                        out.push('(');
                        starts = true;
                    }
                    ')' => out.push(')'),
                    '{' => out.push('{'),
                    '}' => out.push('}'),
                    '+' => out.push('+'),
                    '?' => out.push('?'),
                    '|' => {
                        out.push('|');
                        starts = true;
                    }
                    '<' | '>' => out.push_str("\\b"),
                    '1'..='9' => {
                        out.push_str("(?:\\");
                        out.push(n);
                        out.push(')');
                    }
                    'n' => out.push_str("\\n"),
                    't' => out.push_str("\\t"),
                    'w' | 'W' | 's' | 'S' | 'b' | 'B' => {
                        out.push('\\');
                        out.push(n);
                    }
                    _ => push_literal(&mut out, n),
                }
            }
            '*' if at_start => out.push_str("\\*"),
            '^' if at_start => {
                out.push('^');
                starts = true;
            }
            '^' => out.push_str("\\^"),
            '$' => {
                let at_end = i == cs.len()
                    || (cs[i] == '\\' && matches!(cs.get(i + 1), Some(')') | Some('|')));
                if at_end {
                    out.push('$');
                } else {
                    out.push_str("\\$");
                }
            }
            '[' => {
                i = bracket(&cs, i, &mut out)?;
            }
            '.' | '*' => out.push(c),
            _ => push_literal(&mut out, c),
        }
        at_start = starts;
    }
    Ok(out)
}

/// A character that stands for itself.
fn push_literal(out: &mut String, c: char) {
    if "\\.+*?()|[]{}^$#&-~ ".contains(c) {
        out.push('\\');
    }
    out.push(c);
}

/// Copies the bracket expression starting after `[` at `i`; returns the
/// index after its `]`.
fn bracket(cs: &[char], mut i: usize, out: &mut String) -> EdResult<usize> {
    out.push('[');
    if cs.get(i) == Some(&'^') {
        out.push('^');
        i += 1;
    }
    if cs.get(i) == Some(&']') {
        out.push_str("\\]");
        i += 1;
    }
    loop {
        let Some(&c) = cs.get(i) else {
            return Err(E_REGEX);
        };
        i += 1;
        match c {
            ']' => {
                out.push(']');
                return Ok(i);
            }
            '[' if matches!(cs.get(i), Some(':') | Some('.') | Some('=')) => {
                let kind = cs[i];
                let start = i + 1;
                let mut j = start;
                while j + 1 < cs.len() && !(cs[j] == kind && cs[j + 1] == ']') {
                    j += 1;
                }
                if j + 1 >= cs.len() {
                    return Err(E_REGEX);
                }
                let name: String = cs[start..j].iter().collect();
                if kind == ':' {
                    out.push_str("[:");
                    out.push_str(&name);
                    out.push_str(":]");
                } else {
                    for ch in name.chars() {
                        out.push('\\');
                        out.push(ch);
                    }
                }
                i = j + 2;
            }
            '\\' | '[' | '&' | '~' => {
                out.push('\\');
                out.push(c);
            }
            '-' if cs.get(i) == Some(&'-') => {
                out.push_str("\\-");
            }
            _ => out.push(c),
        }
    }
}

/// Reads text delimited by `delim` from `cs` at `*pos` (the delimiter
/// itself excluded). `\delim` stands for the delimiter; bracket
/// expressions may contain it. Returns the text and whether the closing
/// delimiter was there.
fn delimited(cs: &[char], pos: &mut usize, delim: char, regex: bool) -> (String, bool) {
    let mut s = String::new();
    let mut in_bracket = false;
    while *pos < cs.len() {
        let c = cs[*pos];
        *pos += 1;
        if in_bracket {
            s.push(c);
            if c == ']' && !(s.ends_with("[]") || s.ends_with("[^]")) {
                in_bracket = false;
            }
            continue;
        }
        if c == delim {
            return (s, true);
        }
        if c == '\\' && *pos < cs.len() {
            let n = cs[*pos];
            *pos += 1;
            if n == delim {
                if regex && ".*[]^$\\".contains(n) {
                    s.push('\\');
                }
                s.push(n);
            } else {
                s.push('\\');
                s.push(n);
            }
            continue;
        }
        if regex && c == '[' {
            in_bracket = true;
        }
        if c == '\n' {
            return (s, false);
        }
        s.push(c);
    }
    (s, false)
}

/// `l` output of one line: escapes, `$` at the end, folded at 72 columns.
fn list_line(text: &str) -> String {
    let mut out = String::new();
    let mut col = 0;
    for c in text.chars() {
        let b = c as u32 as u8;
        let esc = match b {
            b'\\' => "\\\\".to_string(),
            0x07 => "\\a".to_string(),
            0x08 => "\\b".to_string(),
            0x0c => "\\f".to_string(),
            b'\r' => "\\r".to_string(),
            b'\t' => "\\t".to_string(),
            0x0b => "\\v".to_string(),
            b'$' => "\\$".to_string(),
            0x20..=0x7e => (b as char).to_string(),
            _ => format!("\\{:03o}", b),
        };
        if col + esc.len() > 71 {
            out.push_str("\\\n");
            col = 0;
        }
        col += esc.len();
        out.push_str(&esc);
    }
    out.push_str("$\n");
    out
}

struct Ed {
    lines: Vec<Line>,
    cur: usize,
    next_id: u64,
    marks: [Option<u64>; 26],
    modified: bool,
    warned: bool,
    filename: Option<String>,
    last_re: Option<Regex>,
    last_rep: Option<Vec<RepPart>>,
    last_sub: Option<(Regex, Vec<RepPart>, bool, usize)>,
    undo: Option<Snapshot>,
    prompt: String,
    show_prompt: bool,
    verbose: bool,
    quiet: bool,
    last_error: Option<&'static str>,
    errors: bool,
    last_shell: Option<String>,
    window: usize,
    stdin: Box<dyn BufRead>,
    queue: Option<VecDeque<String>>,
    in_global: bool,
    out: io::Stdout,
}

impl Ed {
    fn new(quiet: bool, prompt: Option<String>) -> Ed {
        Ed {
            lines: Vec::new(),
            cur: 0,
            next_id: 1,
            marks: [None; 26],
            modified: false,
            warned: false,
            filename: None,
            last_re: None,
            last_rep: None,
            last_sub: None,
            undo: None,
            show_prompt: prompt.is_some(),
            prompt: prompt.unwrap_or_else(|| "*".to_string()),
            verbose: false,
            quiet,
            last_error: None,
            errors: false,
            last_shell: None,
            window: 22,
            stdin: Box::new(BufReader::new(io::stdin())),
            queue: None,
            in_global: false,
            out: io::stdout(),
        }
    }

    fn print(&mut self, s: &str) {
        let _ = self.out.write_all(&to_bytes(s));
        let _ = self.out.flush();
    }

    fn new_line(&mut self, text: String) -> Line {
        let id = self.next_id;
        self.next_id += 1;
        Line { id, text }
    }

    fn checkpoint(&mut self) {
        self.undo = Some(Snapshot {
            lines: self.lines.clone(),
            cur: self.cur,
            modified: self.modified,
        });
    }

    /// The next input line, without its newline (None at end of input).
    fn read_line(&mut self) -> Option<String> {
        if let Some(q) = self.queue.as_mut() {
            return q.pop_front();
        }
        let mut buf = Vec::new();
        match self.stdin.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                Some(latin1(&buf))
            }
        }
    }

    /// Text lines for a, i and c, up to a line holding only ".".
    fn read_text(&mut self) -> Vec<String> {
        let mut text = Vec::new();
        while let Some(line) = self.read_line() {
            if line == "." {
                break;
            }
            text.push(line);
        }
        text
    }

    fn line_of_mark(&self, c: char) -> EdResult<usize> {
        if !c.is_ascii_lowercase() {
            return Err(E_MARK);
        }
        let id = self.marks[(c as u8 - b'a') as usize].ok_or(E_ADDR)?;
        self.lines
            .iter()
            .position(|l| l.id == id)
            .map(|p| p + 1)
            .ok_or(E_ADDR)
    }

    fn compile(&mut self, bre: &str) -> EdResult<Regex> {
        if bre.is_empty() {
            return self.last_re.clone().ok_or(E_NOPREV);
        }
        let re = Regex::new(&bre_to_regex(bre)?).map_err(|_| E_REGEX)?;
        self.last_re = Some(re.clone());
        Ok(re)
    }

    fn matches(re: &Regex, text: &str) -> bool {
        re.is_match(text).unwrap_or(false)
    }

    /// One address (with offsets) at `*pos`, or None if there is none.
    fn address(&mut self, cs: &[char], pos: &mut usize) -> EdResult<Option<usize>> {
        let skip = |pos: &mut usize| {
            while *pos < cs.len() && (cs[*pos] == ' ' || cs[*pos] == '\t') {
                *pos += 1;
            }
        };
        skip(pos);
        let number = |pos: &mut usize| -> Option<usize> {
            let start = *pos;
            while *pos < cs.len() && cs[*pos].is_ascii_digit() {
                *pos += 1;
            }
            if *pos > start {
                cs[start..*pos].iter().collect::<String>().parse().ok()
            } else {
                None
            }
        };
        let len = self.lines.len();
        let mut value: Option<i64> = match cs.get(*pos) {
            Some('.') => {
                *pos += 1;
                Some(self.cur as i64)
            }
            Some('$') => {
                *pos += 1;
                Some(len as i64)
            }
            Some(c) if c.is_ascii_digit() => number(pos).map(|n| n as i64),
            Some('\'') => {
                *pos += 1;
                let c = *cs.get(*pos).ok_or(E_MARK)?;
                *pos += 1;
                Some(self.line_of_mark(c)? as i64)
            }
            Some(&d) if d == '/' || d == '?' => {
                *pos += 1;
                let (bre, _) = delimited(cs, pos, d, true);
                let re = self.compile(&bre)?;
                let n = self.lines.len();
                let mut found = None;
                for k in 1..=n {
                    let line = if d == '/' {
                        (self.cur + k - 1) % n + 1
                    } else {
                        (self.cur + n * 2 - k - 1) % n + 1
                    };
                    if Ed::matches(&re, &self.lines[line - 1].text) {
                        found = Some(line);
                        break;
                    }
                }
                Some(found.ok_or(E_NOMATCH)? as i64)
            }
            Some('+') | Some('-') | Some('^') => Some(self.cur as i64),
            _ => None,
        };
        loop {
            skip(pos);
            match cs.get(*pos) {
                Some(&c) if c == '+' || c == '-' || c == '^' => {
                    *pos += 1;
                    let n = number(pos).unwrap_or(1) as i64;
                    let base = value.unwrap_or(self.cur as i64);
                    value = Some(if c == '+' { base + n } else { base - n });
                }
                Some(c) if c.is_ascii_digit() && value.is_some() => {
                    let n = number(pos).unwrap() as i64;
                    value = Some(value.unwrap() + n);
                }
                _ => break,
            }
        }
        match value {
            Some(v) if v < 0 || v > len as i64 => Err(E_ADDR),
            Some(v) => Ok(Some(v as usize)),
            None => Ok(None),
        }
    }

    /// The addresses before a command: (count, first, second).
    fn addresses(&mut self, cs: &[char], pos: &mut usize) -> EdResult<(usize, usize, usize)> {
        let mut addrs: Vec<usize> = Vec::new();
        loop {
            let a = self.address(cs, pos)?;
            match cs.get(*pos) {
                Some(&sep) if sep == ',' || sep == ';' => {
                    *pos += 1;
                    let explicit = a.is_some();
                    let first = match a {
                        Some(a) => a,
                        None if addrs.is_empty() => {
                            if sep == ',' {
                                1.min(self.lines.len())
                            } else {
                                self.cur
                            }
                        }
                        None => return Err(E_ADDR),
                    };
                    addrs.push(first);
                    if sep == ';' {
                        self.cur = first;
                    }
                    // A separator with no address after it: the same
                    // address again after an explicit one, else $.
                    let save = *pos;
                    let next = self.address(cs, pos)?;
                    *pos = save;
                    if next.is_none() && !matches!(cs.get(*pos), Some(',') | Some(';')) {
                        addrs.push(if explicit { first } else { self.lines.len() });
                        break;
                    }
                }
                _ => {
                    if let Some(a) = a {
                        addrs.push(a);
                    }
                    break;
                }
            }
        }
        let n = addrs.len();
        match n {
            0 => Ok((0, self.cur, self.cur)),
            1 => Ok((1, addrs[0], addrs[0])),
            _ => {
                let (a, b) = (addrs[n - 2], addrs[n - 1]);
                if a > b {
                    return Err(E_ADDR);
                }
                Ok((2, a, b))
            }
        }
    }

    /// The print suffixes (p, l, n) and the end of the command.
    fn suffix(cs: &[char], pos: &mut usize) -> EdResult<(bool, bool, bool)> {
        let (mut p, mut l, mut n) = (false, false, false);
        while *pos < cs.len() {
            match cs[*pos] {
                'p' => p = true,
                'l' => l = true,
                'n' => n = true,
                _ => return Err(E_SUFFIX),
            }
            *pos += 1;
        }
        Ok((p, l, n))
    }

    fn print_lines(&mut self, a: usize, b: usize, list: bool, number: bool) -> EdResult<()> {
        if a == 0 || b > self.lines.len() {
            return Err(E_ADDR);
        }
        let mut s = String::new();
        for i in a..=b {
            if number {
                s.push_str(&format!("{}\t", i));
            }
            if list {
                s.push_str(&list_line(&self.lines[i - 1].text));
            } else {
                s.push_str(&self.lines[i - 1].text);
                s.push('\n');
            }
        }
        self.print(&s);
        self.cur = b;
        Ok(())
    }

    fn print_flags(&mut self, flags: (bool, bool, bool)) -> EdResult<()> {
        if flags.0 || flags.1 || flags.2 {
            let c = self.cur;
            self.print_lines(c, c, flags.1, flags.2)?;
        }
        Ok(())
    }

    /// The rest of the command line as a file name (or !command).
    fn file_arg(cs: &[char], pos: usize) -> EdResult<Option<String>> {
        let rest: String = cs[pos..].iter().collect();
        if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('!') {
            return Err(E_SUFFIX);
        }
        let rest = rest.trim_start().to_string();
        Ok(if rest.is_empty() { None } else { Some(rest) })
    }

    fn shell_command(&mut self, cmd: &str) -> EdResult<String> {
        // % is the remembered file name, !! the previous command.
        let mut out = String::new();
        let mut changed = false;
        let cs: Vec<char> = cmd.chars().collect();
        let mut i = 0;
        if cs.first() == Some(&'!') {
            out.push_str(self.last_shell.as_deref().ok_or(E_NOPREVCMD)?);
            changed = true;
            i = 1;
        }
        while i < cs.len() {
            match cs[i] {
                '\\' if cs.get(i + 1) == Some(&'%') => {
                    out.push('%');
                    i += 1;
                }
                '%' => {
                    out.push_str(self.filename.as_deref().ok_or(E_NOFILE)?);
                    changed = true;
                }
                c => out.push(c),
            }
            i += 1;
        }
        if changed {
            let shown = format!("{}\n", out);
            self.print(&shown);
        }
        self.last_shell = Some(out.clone());
        Ok(out)
    }

    fn shell() -> Command {
        let mut c = Command::new("sh");
        c.arg("-c");
        c
    }

    /// Lines of a file or of a command's output, and the byte count.
    fn read_source(&mut self, name: &str) -> EdResult<(Vec<String>, usize)> {
        let data = if let Some(cmd) = name.strip_prefix('!') {
            let cmd = self.shell_command(cmd)?;
            let out = Ed::shell()
                .arg(to_bytes_os(&cmd))
                .stdin(Stdio::null())
                .output()
                .map_err(|_| E_SHELL)?;
            out.stdout
        } else {
            let mut data = Vec::new();
            match File::open(to_bytes_os(name)) {
                Ok(mut f) => {
                    if f.read_to_end(&mut data).is_err() {
                        return Err(E_OPEN);
                    }
                }
                Err(e) => {
                    eprintln!("{}: {}", name, os_error(&e));
                    return Err(E_OPEN);
                }
            }
            data
        };
        let size = data.len();
        let mut lines: Vec<String> = data.split(|&b| b == b'\n').map(latin1).collect();
        if data.last() == Some(&b'\n') || data.is_empty() {
            lines.pop();
        } else {
            eprintln!("Newline appended");
            return Ok((lines, size + 1));
        }
        Ok((lines, size))
    }

    fn write_dest(&mut self, a: usize, b: usize, name: &str, append: bool) -> EdResult<usize> {
        let mut data = Vec::new();
        if a > 0 {
            for i in a..=b {
                data.extend_from_slice(&to_bytes(&self.lines[i - 1].text));
                data.push(b'\n');
            }
        }
        if let Some(cmd) = name.strip_prefix('!') {
            let cmd = self.shell_command(cmd)?;
            let mut child = Ed::shell()
                .arg(to_bytes_os(&cmd))
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|_| E_SHELL)?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&data);
            }
            let _ = child.wait();
        } else {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .append(append)
                .truncate(!append)
                .open(to_bytes_os(name))
                .map_err(|e| {
                    eprintln!("{}: {}", name, os_error(&e));
                    E_WRITE
                })?;
            f.write_all(&data).map_err(|_| E_WRITE)?;
        }
        Ok(data.len())
    }

    fn insert_lines(&mut self, after: usize, text: Vec<String>) {
        let n = text.len();
        let new: Vec<Line> = text.into_iter().map(|t| self.new_line(t)).collect();
        let tail = self.lines.split_off(after);
        self.lines.extend(new);
        self.lines.extend(tail);
        if n > 0 {
            self.cur = after + n;
            self.modified = true;
        }
    }

    fn delete_lines(&mut self, a: usize, b: usize) {
        self.lines.drain(a - 1..b);
        self.modified = true;
        self.cur = if a <= self.lines.len() {
            a
        } else {
            self.lines.len()
        };
    }

    fn parse_replacement(
        &mut self,
        cs: &[char],
        pos: &mut usize,
        delim: char,
    ) -> (Vec<RepPart>, bool) {
        // A replacement of just % is the previous one.
        if cs.get(*pos) == Some(&'%') && (cs.get(*pos + 1) == Some(&delim) || *pos + 1 == cs.len())
        {
            if let Some(prev) = self.last_rep.clone() {
                *pos += 1;
                let closed = cs.get(*pos) == Some(&delim);
                if closed {
                    *pos += 1;
                }
                return (prev, closed);
            }
        }
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut closed = false;
        while *pos < cs.len() {
            let c = cs[*pos];
            *pos += 1;
            if c == delim {
                closed = true;
                break;
            }
            match c {
                '&' => {
                    if !lit.is_empty() {
                        parts.push(RepPart::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(RepPart::Whole);
                }
                '\\' if *pos < cs.len() => {
                    let n = cs[*pos];
                    *pos += 1;
                    if n.is_ascii_digit() && n != '0' {
                        if !lit.is_empty() {
                            parts.push(RepPart::Lit(std::mem::take(&mut lit)));
                        }
                        parts.push(RepPart::Group(n as usize - '0' as usize));
                    } else {
                        lit.push(n);
                    }
                }
                _ => lit.push(c),
            }
        }
        if !lit.is_empty() {
            parts.push(RepPart::Lit(lit));
        }
        (parts, closed)
    }

    /// Substitutes in one line: Some(new text) if anything was replaced.
    fn substitute_line(
        re: &Regex,
        rep: &[RepPart],
        global: bool,
        nth: usize,
        text: &str,
    ) -> Option<String> {
        let mut out = String::new();
        let mut last = 0;
        let mut count = 0;
        let mut done = false;
        for caps in re.captures_iter(text) {
            let Ok(caps) = caps else { break };
            let m = caps.get(0).unwrap();
            count += 1;
            if count < nth {
                continue;
            }
            out.push_str(&text[last..m.start()]);
            for part in rep {
                match part {
                    RepPart::Lit(s) => out.push_str(s),
                    RepPart::Whole => out.push_str(m.as_str()),
                    RepPart::Group(g) => {
                        if let Some(g) = caps.get(*g) {
                            out.push_str(g.as_str());
                        }
                    }
                }
            }
            last = m.end();
            done = true;
            if !global {
                break;
            }
        }
        if !done {
            return None;
        }
        out.push_str(&text[last..]);
        Some(out)
    }

    fn substitute(&mut self, a: usize, b: usize, cs: &[char], mut pos: usize) -> EdResult<()> {
        if a == 0 {
            return Err(E_ADDR);
        }
        let (re, rep, mut global, mut nth, mut flags);
        let at_end_or_flag = pos >= cs.len() || "gpln0123456789r".contains(cs[pos]);
        if at_end_or_flag {
            // s alone (or with flags) repeats the last substitution.
            let (r, p, g, n) = self.last_sub.clone().ok_or(E_NOSUB)?;
            re = r;
            rep = p;
            global = g;
            nth = n;
            flags = (false, false, false);
            while pos < cs.len() {
                match cs[pos] {
                    'g' => global = !global,
                    'p' => flags.0 = true,
                    'l' => flags.1 = true,
                    'n' => flags.2 = true,
                    'r' => {}
                    c if c.is_ascii_digit() => {
                        let start = pos;
                        while pos < cs.len() && cs[pos].is_ascii_digit() {
                            pos += 1;
                        }
                        nth = cs[start..pos]
                            .iter()
                            .collect::<String>()
                            .parse()
                            .map_err(|_| E_SUFFIX)?;
                        continue;
                    }
                    _ => return Err(E_SUFFIX),
                }
                pos += 1;
            }
        } else {
            let delim = cs[pos];
            if delim == ' ' || delim == '\n' {
                return Err(E_DELIM);
            }
            pos += 1;
            let (bre, closed) = delimited(cs, &mut pos, delim, true);
            if !closed {
                return Err(E_DELIM);
            }
            re = self.compile(&bre)?;
            // A replacement ending with \ continues on the next line.
            let mut cs_owned: Vec<char> = cs.to_vec();
            loop {
                let mut k = pos;
                let mut escaped = false;
                let mut closes = false;
                while k < cs_owned.len() {
                    if escaped {
                        escaped = false;
                    } else if cs_owned[k] == '\\' {
                        escaped = true;
                    } else if cs_owned[k] == delim {
                        closes = true;
                        break;
                    }
                    k += 1;
                }
                if closes || !escaped {
                    break;
                }
                // Trailing backslash: replace it with a newline.
                cs_owned.pop();
                cs_owned.push('\\');
                cs_owned.push('\n');
                match self.read_line() {
                    Some(next) => cs_owned.extend(next.chars()),
                    None => break,
                }
            }
            let cs = &cs_owned[..];
            let (parts, closed) = self.parse_replacement(cs, &mut pos, delim);
            rep = parts;
            self.last_rep = Some(rep.clone());
            global = false;
            nth = 1;
            flags = (false, false, false);
            if !closed {
                flags.0 = true;
            }
            while pos < cs.len() {
                match cs[pos] {
                    'g' => global = true,
                    'p' => flags.0 = true,
                    'l' => flags.1 = true,
                    'n' => flags.2 = true,
                    c if c.is_ascii_digit() => {
                        let start = pos;
                        while pos < cs.len() && cs[pos].is_ascii_digit() {
                            pos += 1;
                        }
                        nth = cs[start..pos]
                            .iter()
                            .collect::<String>()
                            .parse()
                            .map_err(|_| E_SUFFIX)?;
                        if nth == 0 {
                            return Err(E_SUFFIX);
                        }
                        continue;
                    }
                    _ => return Err(E_SUFFIX),
                }
                pos += 1;
            }
            self.last_sub = Some((re.clone(), rep.clone(), global, nth));
        }
        if !self.in_global {
            self.checkpoint();
        }
        let mut changed = false;
        let mut i = a;
        let mut end = b;
        while i <= end {
            let text = self.lines[i - 1].text.clone();
            if let Some(new) = Ed::substitute_line(&re, &rep, global, nth, &text) {
                changed = true;
                let mut pieces: Vec<String> = new.split('\n').map(|s| s.to_string()).collect();
                let first = pieces.remove(0);
                self.lines[i - 1].text = first;
                let extra = pieces.len();
                let new_lines: Vec<Line> = pieces.into_iter().map(|t| self.new_line(t)).collect();
                let tail = self.lines.split_off(i);
                self.lines.extend(new_lines);
                self.lines.extend(tail);
                self.cur = i + extra;
                i += extra;
                end += extra;
                self.modified = true;
            }
            i += 1;
        }
        if !changed && !self.in_global {
            return Err(E_NOMATCH);
        }
        if changed {
            self.print_flags(flags)?;
        }
        Ok(())
    }

    fn global(
        &mut self,
        a: usize,
        b: usize,
        cs: &[char],
        mut pos: usize,
        invert: bool,
        interactive: bool,
    ) -> EdResult<()> {
        if self.in_global {
            return Err(E_NESTED);
        }
        let delim = *cs.get(pos).ok_or(E_DELIM)?;
        if delim == ' ' || delim == '\n' {
            return Err(E_DELIM);
        }
        pos += 1;
        let (bre, closed) = delimited(cs, &mut pos, delim, true);
        if !closed && !bre.is_empty() && !interactive {
            return Err(E_DELIM);
        }
        let re = self.compile(&bre)?;
        let mut list: Vec<String> = Vec::new();
        if !interactive {
            let mut first: String = cs[pos..].iter().collect();
            // Lines ending with \ continue the command list.
            loop {
                if first.ends_with('\\') {
                    first.pop();
                    list.push(first);
                    match self.read_line() {
                        Some(next) => first = next,
                        None => break,
                    }
                } else {
                    list.push(first);
                    break;
                }
            }
            if list.len() == 1 && list[0].is_empty() {
                list[0] = "p".to_string();
            }
        }
        if a == 0 && self.lines.is_empty() {
            return Ok(());
        }
        if a == 0 {
            return Err(E_ADDR);
        }
        let marked: Vec<u64> = (a..=b)
            .filter(|&i| Ed::matches(&re, &self.lines[i - 1].text) != invert)
            .map(|i| self.lines[i - 1].id)
            .collect();
        let marked_set: HashSet<u64> = marked.iter().cloned().collect();
        self.checkpoint();
        let undo = self.undo.clone();
        self.in_global = true;
        let mut last_interactive: Option<String> = None;
        let mut result = Ok(());
        for id in marked {
            if !marked_set.contains(&id) {
                continue;
            }
            let Some(p) = self.lines.iter().position(|l| l.id == id) else {
                continue;
            };
            self.cur = p + 1;
            let cmds: Vec<String> = if interactive {
                let c = self.cur;
                if let Err(e) = self.print_lines(c, c, false, false) {
                    result = Err(e);
                    break;
                }
                // Interactive commands are read from the real input.
                let saved = self.queue.take();
                let line = self.read_line();
                self.queue = saved;
                match line {
                    None => break,
                    Some(l) if l.is_empty() => continue,
                    Some(l) if l == "&" => match last_interactive.clone() {
                        Some(prev) => vec![prev],
                        None => {
                            result = Err(E_NOPREVCMD);
                            break;
                        }
                    },
                    Some(l) => {
                        last_interactive = Some(l.clone());
                        vec![l]
                    }
                }
            } else {
                list.clone()
            };
            let saved = self.queue.replace(cmds.into_iter().collect());
            let mut r = Ok(false);
            while let Some(cmd) = self.read_line() {
                r = self.execute(&cmd);
                if r.is_err() {
                    break;
                }
            }
            self.queue = saved;
            if let Err(e) = r {
                result = Err(e);
                break;
            }
        }
        self.in_global = false;
        self.undo = undo;
        result
    }

    /// Runs one command line; Ok(true) means quit.
    fn execute(&mut self, line: &str) -> EdResult<bool> {
        let cs: Vec<char> = line.chars().collect();
        let mut pos = 0;
        let (count, a, b) = self.addresses(&cs, &mut pos)?;
        while pos < cs.len() && (cs[pos] == ' ' || cs[pos] == '\t') {
            pos += 1;
        }
        let cmd = cs.get(pos).cloned();
        if cmd.is_some() {
            pos += 1;
        }
        let len = self.lines.len();
        let no_addr = |count: usize| if count > 0 { Err(E_UNEXP_ADDR) } else { Ok(()) };
        if !matches!(cmd, Some('q') | Some('Q') | Some('e')) {
            self.warned = false;
        }
        match cmd {
            None => {
                // A bare address prints that line; nothing prints the next
                // (in a global command list: the current line).
                let line = if count > 0 {
                    b
                } else if self.in_global {
                    self.cur
                } else {
                    self.cur + 1
                };
                if line == 0 || line > len {
                    return Err(E_ADDR);
                }
                self.print_lines(line, line, false, false)?;
            }
            Some('a') | Some('i') => {
                let flags = Ed::suffix(&cs, &mut pos)?;
                let at = if cmd == Some('a') {
                    b
                } else {
                    b.saturating_sub(1)
                };
                let text = self.read_text();
                if !self.in_global {
                    self.checkpoint();
                }
                if text.is_empty() {
                    self.cur = if cmd == Some('a') {
                        b
                    } else {
                        b.max(1).min(len)
                    };
                } else {
                    self.insert_lines(at, text);
                }
                self.print_flags(flags)?;
            }
            Some('c') => {
                let flags = Ed::suffix(&cs, &mut pos)?;
                let a = a.max(1);
                if a > b || b > len || b == 0 {
                    return Err(E_ADDR);
                }
                let text = self.read_text();
                if !self.in_global {
                    self.checkpoint();
                }
                self.delete_lines(a, b);
                if text.is_empty() {
                    if self.lines.is_empty() {
                        self.cur = 0;
                    }
                } else {
                    self.insert_lines(a - 1, text);
                }
                self.modified = true;
                self.print_flags(flags)?;
            }
            Some('d') => {
                let flags = Ed::suffix(&cs, &mut pos)?;
                if a == 0 || b > len {
                    return Err(E_ADDR);
                }
                if !self.in_global {
                    self.checkpoint();
                }
                self.delete_lines(a, b);
                self.print_flags(flags)?;
            }
            Some('e') | Some('E') => {
                no_addr(count)?;
                let name = Ed::file_arg(&cs, pos)?;
                if cmd == Some('e') && self.modified && !self.warned {
                    self.warned = true;
                    return Err(E_MODIFIED);
                }
                let name = match name {
                    Some(n) => n,
                    None => self.filename.clone().ok_or(E_NOFILE)?,
                };
                let (text, size) = self.read_source(&name)?;
                if !name.starts_with('!') {
                    self.filename = Some(name);
                }
                self.lines.clear();
                self.marks = [None; 26];
                self.undo = None;
                self.insert_lines(0, text);
                self.modified = false;
                self.cur = self.lines.len();
                if !self.quiet {
                    self.print(&format!("{}\n", size));
                }
            }
            Some('f') => {
                no_addr(count)?;
                if let Some(name) = Ed::file_arg(&cs, pos)? {
                    if name.starts_with('!') {
                        return Err(E_FILENAME);
                    }
                    self.filename = Some(name);
                }
                let name = self.filename.clone().ok_or(E_NOFILE)?;
                self.print(&format!("{}\n", name));
            }
            Some('g') | Some('v') | Some('G') | Some('V') => {
                let (a, b) = if count == 0 {
                    (1.min(len), len)
                } else {
                    (a, b)
                };
                let c = cmd.unwrap();
                self.global(a, b, &cs, pos, c == 'v' || c == 'V', c == 'G' || c == 'V')?;
            }
            Some('h') => {
                no_addr(count)?;
                Ed::suffix(&cs, &mut pos)?;
                if let Some(e) = self.last_error {
                    self.print(&format!("{}\n", e));
                }
            }
            Some('H') => {
                no_addr(count)?;
                Ed::suffix(&cs, &mut pos)?;
                self.verbose = !self.verbose;
                if self.verbose {
                    if let Some(e) = self.last_error {
                        self.print(&format!("{}\n", e));
                    }
                }
            }
            Some('j') => {
                let flags = Ed::suffix(&cs, &mut pos)?;
                let (a, b) = if count == 0 {
                    (self.cur, self.cur + 1)
                } else {
                    (a, b)
                };
                if a == 0 || b > len {
                    return Err(E_ADDR);
                }
                if a < b {
                    if !self.in_global {
                        self.checkpoint();
                    }
                    let joined: String = self.lines[a - 1..b]
                        .iter()
                        .map(|l| l.text.as_str())
                        .collect();
                    self.lines.drain(a..b);
                    self.lines[a - 1].text = joined;
                    self.modified = true;
                    self.cur = a;
                }
                self.print_flags(flags)?;
            }
            Some('k') => {
                let c = *cs.get(pos).ok_or(E_MARK)?;
                pos += 1;
                Ed::suffix(&cs, &mut pos)?;
                if !c.is_ascii_lowercase() {
                    return Err(E_MARK);
                }
                if b == 0 || b > len {
                    return Err(E_ADDR);
                }
                self.marks[(c as u8 - b'a') as usize] = Some(self.lines[b - 1].id);
            }
            Some('l') | Some('n') | Some('p') => {
                let (mut p, mut l, mut n) = Ed::suffix(&cs, &mut pos)?;
                match cmd {
                    Some('l') => l = true,
                    Some('n') => n = true,
                    _ => p = true,
                }
                let _ = p;
                self.print_lines(a, b, l, n)?;
            }
            Some('m') | Some('t') => {
                let dest = self.address(&cs, &mut pos)?.ok_or(E_DEST)?;
                let flags = Ed::suffix(&cs, &mut pos)?;
                if a == 0 || b > len {
                    return Err(E_ADDR);
                }
                if !self.in_global {
                    self.checkpoint();
                }
                if cmd == Some('m') {
                    if dest >= a && dest < b {
                        return Err(E_DEST);
                    }
                    if dest == b || dest == a - 1 {
                        self.cur = b;
                    } else {
                        let moved: Vec<Line> = self.lines.drain(a - 1..b).collect();
                        let n = moved.len();
                        let at = if dest > b { dest - n } else { dest };
                        let tail = self.lines.split_off(at);
                        self.lines.extend(moved);
                        self.lines.extend(tail);
                        self.cur = at + n;
                        self.modified = true;
                    }
                } else {
                    let copied: Vec<String> = self.lines[a - 1..b]
                        .iter()
                        .map(|l| l.text.clone())
                        .collect();
                    self.insert_lines(dest, copied);
                }
                self.print_flags(flags)?;
            }
            Some('P') => {
                no_addr(count)?;
                Ed::suffix(&cs, &mut pos)?;
                self.show_prompt = !self.show_prompt;
            }
            Some('q') | Some('Q') => {
                no_addr(count)?;
                Ed::suffix(&cs, &mut pos)?;
                if cmd == Some('q') && self.modified && !self.warned {
                    self.warned = true;
                    return Err(E_MODIFIED);
                }
                return Ok(true);
            }
            Some('r') => {
                let name = Ed::file_arg(&cs, pos)?;
                let at = if count == 0 { len } else { b };
                let name = match name {
                    Some(n) => n,
                    None => self.filename.clone().ok_or(E_NOFILE)?,
                };
                let (text, size) = self.read_source(&name)?;
                if self.filename.is_none() && !name.starts_with('!') {
                    self.filename = Some(name);
                }
                if !self.in_global {
                    self.checkpoint();
                }
                self.insert_lines(at, text);
                if !self.quiet {
                    self.print(&format!("{}\n", size));
                }
            }
            Some('s') => {
                let (a, b) = if count == 0 {
                    (self.cur, self.cur)
                } else {
                    (a, b)
                };
                self.substitute(a, b, &cs, pos)?;
            }
            Some('u') => {
                no_addr(count)?;
                Ed::suffix(&cs, &mut pos)?;
                let snap = self.undo.take().ok_or(E_UNDO)?;
                let current = Snapshot {
                    lines: std::mem::replace(&mut self.lines, snap.lines),
                    cur: self.cur,
                    modified: self.modified,
                };
                self.cur = snap.cur.min(self.lines.len());
                self.modified = true;
                let _ = snap.modified;
                self.undo = Some(current);
            }
            Some('w') | Some('W') => {
                let mut quit = false;
                if cmd == Some('w') && cs.get(pos) == Some(&'q') {
                    quit = true;
                    pos += 1;
                }
                let name = Ed::file_arg(&cs, pos)?;
                let (a, b) = if count == 0 {
                    (1.min(len), len)
                } else {
                    (a, b)
                };
                if count > 0 && (a == 0 || b > len) {
                    return Err(E_ADDR);
                }
                let name = match name {
                    Some(n) => n,
                    None => self.filename.clone().ok_or(E_NOFILE)?,
                };
                let size = self.write_dest(a, b, &name, cmd == Some('W'))?;
                if self.filename.is_none() && !name.starts_with('!') {
                    self.filename = Some(name.clone());
                }
                if !name.starts_with('!') && a <= 1 && b == len {
                    self.modified = false;
                }
                if !self.quiet {
                    self.print(&format!("{}\n", size));
                }
                if quit {
                    return Ok(true);
                }
            }
            Some('z') => {
                let start = if count == 0 { self.cur + 1 } else { b };
                let rest: String = cs[pos..].iter().collect();
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                pos += digits.len();
                if !digits.is_empty() {
                    self.window = digits.parse().map_err(|_| E_SUFFIX)?;
                }
                let flags = Ed::suffix(&cs, &mut pos)?;
                if start == 0 || start > len {
                    return Err(E_ADDR);
                }
                let end = (start + self.window.max(1) - 1).min(len);
                self.print_lines(start, end, flags.1, flags.2)?;
            }
            Some('=') => {
                Ed::suffix(&cs, &mut pos)?;
                let n = if count == 0 { len } else { b };
                self.print(&format!("{}\n", n));
            }
            Some('!') if count > 0 => {
                // Filter the lines through the command (GNU extension).
                if a == 0 || b > len {
                    return Err(E_ADDR);
                }
                let rest: String = cs[pos..].iter().collect();
                let cmd = self.shell_command(&rest)?;
                let mut data = Vec::new();
                for i in a..=b {
                    data.extend_from_slice(&to_bytes(&self.lines[i - 1].text));
                    data.push(b'\n');
                }
                let mut child = Ed::shell()
                    .arg(to_bytes_os(&cmd))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .map_err(|_| E_SHELL)?;
                let mut stdin = child.stdin.take().unwrap();
                let writer = std::thread::spawn(move || {
                    let _ = stdin.write_all(&data);
                });
                let out = child.wait_with_output().map_err(|_| E_SHELL)?;
                let _ = writer.join();
                let mut text: Vec<String> = out.stdout.split(|&b| b == b'\n').map(latin1).collect();
                if out.stdout.last() == Some(&b'\n') || out.stdout.is_empty() {
                    text.pop();
                }
                if !self.in_global {
                    self.checkpoint();
                }
                self.delete_lines(a, b);
                let n = text.len();
                self.insert_lines(a - 1, text);
                self.cur = if n > 0 {
                    a - 1 + n
                } else {
                    (a - 1).max(1).min(self.lines.len())
                };
                self.modified = true;
                if !self.quiet {
                    self.print(&format!("{}\n", out.stdout.len()));
                }
            }
            Some('!') => {
                let rest: String = cs[pos..].iter().collect();
                let cmd = self.shell_command(&rest)?;
                let _ = io::stdout().flush();
                Ed::shell()
                    .arg(to_bytes_os(&cmd))
                    .status()
                    .map_err(|_| E_SHELL)?;
                if !self.quiet {
                    self.print("!\n");
                }
            }
            Some('#') => {}
            Some(_) => return Err(E_CMD),
        }
        Ok(false)
    }

    fn error(&mut self, e: &'static str) {
        self.last_error = Some(e);
        self.errors = true;
        self.print("?\n");
        if self.verbose {
            self.print(&format!("{}\n", e));
        }
    }

    fn run(&mut self) -> i32 {
        loop {
            if self.show_prompt {
                let p = self.prompt.clone();
                self.print(&p);
            }
            let Some(line) = self.read_line() else {
                // End of input: as q, warning once about unsaved changes.
                if self.modified && !self.warned {
                    self.warned = true;
                    self.error(E_MODIFIED);
                    return 2;
                }
                return if self.errors { 1 } else { 0 };
            };
            match self.execute(&line) {
                Ok(true) => return if self.errors { 1 } else { 0 },
                Ok(false) => {}
                Err(e) => self.error(e),
            }
        }
    }
}

/// An I/O error as C programs print it, without Rust's "(os error N)".
fn os_error(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

#[cfg(unix)]
fn to_bytes_os(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(to_bytes(s))
}

fn main() {
    // Die quietly on a closed pipe, like C tools.
    #[cfg(unix)]
    unsafe {
        extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
        }
        signal(13, 0);
    }
    let mut quiet = false;
    let mut prompt = None;
    let mut file = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let arg_s = arg.to_string_lossy().into_owned();
        if arg_s == "-s" || arg_s == "-" || arg_s == "--quiet" || arg_s == "--silent" {
            quiet = true;
        } else if arg_s == "-p" || arg_s == "--prompt" {
            prompt = args.next().map(|p| p.to_string_lossy().into_owned());
        } else if let Some(p) = arg_s.strip_prefix("-p") {
            prompt = Some(p.to_string());
        } else if arg_s == "-h" || arg_s == "--help" {
            println!("Usage: ed [-s] [-p prompt] [file]");
            return;
        } else if arg_s == "-G" || arg_s == "-v" || arg_s == "--verbose" {
        } else if arg_s.starts_with('-') && arg_s.len() > 1 {
            eprintln!("ed: invalid option -- '{}'", &arg_s[1..]);
            eprintln!("Usage: ed [-s] [-p prompt] [file]");
            process::exit(1);
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                file = Some(latin1(arg.as_bytes()));
            }
            #[cfg(not(unix))]
            {
                file = Some(arg_s);
            }
        }
    }
    let mut ed = Ed::new(quiet, prompt);
    if let Some(name) = file {
        if !name.starts_with('!') {
            ed.filename = Some(name.clone());
        }
        match ed.read_source(&name) {
            Ok((text, size)) => {
                ed.insert_lines(0, text);
                ed.modified = false;
                ed.cur = ed.lines.len();
                if !ed.quiet {
                    ed.print(&format!("{}\n", size));
                }
            }
            Err(_) => {
                // The message has been printed; start with an empty buffer.
                ed.errors = false;
            }
        }
    }
    let code = ed.run();
    process::exit(code);
}
