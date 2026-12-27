// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! `column`: columnate lists, or format input as a table (util-linux).

// spell-checker:ignore (vars) fillrows fillcols noheadings termwidth colw

use clap::{crate_version, Arg, ArgAction, Command};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use unicode_width::UnicodeWidthStr;
use uucore::error::{set_exit_code, UResult, USimpleError};
use uucore::{format_usage, show_error};

const ABOUT: &str = "Columnate lists.";
const USAGE: &str = "{} [options] [<file>...]";

mod options {
    pub const TABLE: &str = "table";
    pub const TABLE_NAME: &str = "table-name";
    pub const TABLE_ORDER: &str = "table-order";
    pub const TABLE_COLUMNS: &str = "table-columns";
    pub const TABLE_COLUMNS_LIMIT: &str = "table-columns-limit";
    pub const TABLE_NOEXTREME: &str = "table-noextreme";
    pub const TABLE_NOHEADINGS: &str = "table-noheadings";
    pub const TABLE_MAXOUT: &str = "table-maxout";
    pub const TABLE_HEADER_REPEAT: &str = "table-header-repeat";
    pub const TABLE_HIDE: &str = "table-hide";
    pub const TABLE_RIGHT: &str = "table-right";
    pub const TABLE_TRUNCATE: &str = "table-truncate";
    pub const TABLE_WRAP: &str = "table-wrap";
    pub const KEEP_EMPTY_LINES: &str = "keep-empty-lines";
    pub const JSON: &str = "json";
    pub const OUTPUT_WIDTH: &str = "output-width";
    pub const OUTPUT_SEPARATOR: &str = "output-separator";
    pub const SEPARATOR: &str = "separator";
    pub const FILLROWS: &str = "fillrows";
    pub const USE_SPACES: &str = "use-spaces";
    pub const FILES: &str = "files";
}

const TAB: usize = 8;

fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// util-linux: the terminal's width, else $COLUMNS, else 80.
fn terminal_width() -> usize {
    #[cfg(unix)]
    {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: TIOCGWINSZ fills in a winsize.
        if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0
            && ws.ws_col > 0
        {
            return ws.ws_col as usize;
        }
    }
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.trim().parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(80)
}

fn read_lines(input: impl Read, lines: &mut Vec<String>) -> io::Result<()> {
    let mut reader = BufReader::new(input);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        lines.push(String::from_utf8_lossy(&buf).into_owned());
    }
}

/// Pads with tabs from column `from` up to the tab stop `to` (as BSD column).
fn pad_tabs(out: &mut Vec<u8>, from: usize, to: usize) {
    let mut at = from;
    loop {
        let next = (at + TAB) & !(TAB - 1);
        if next > to {
            break;
        }
        out.push(b'\t');
        at = next;
    }
}

fn pad(out: &mut Vec<u8>, entry_width: usize, colw: usize, spaces: Option<usize>) {
    if spaces.is_some() {
        out.extend(std::iter::repeat_n(b' ', colw.saturating_sub(entry_width)));
    } else {
        pad_tabs(out, entry_width, colw);
    }
}

/// The default mode: entries in columns, filled down (or across with -x).
fn columnate(
    entries: &[String],
    termwidth: usize,
    fill_rows: bool,
    spaces: Option<usize>,
) -> Vec<u8> {
    let mut out = Vec::new();
    if entries.is_empty() {
        return out;
    }
    let widths: Vec<usize> = entries.iter().map(|e| width(e)).collect();
    let longest = widths.iter().copied().max().unwrap_or(0);
    let colw = match spaces {
        Some(n) => longest + n,
        None => (longest + TAB) & !(TAB - 1),
    };
    let numcols = (termwidth / colw.max(1)).max(1);

    if fill_rows {
        for (i, entry) in entries.iter().enumerate() {
            out.extend_from_slice(entry.as_bytes());
            if (i + 1) % numcols == 0 || i + 1 == entries.len() {
                out.push(b'\n');
            } else {
                pad(&mut out, widths[i], colw, spaces);
            }
        }
    } else {
        let numrows = entries.len().div_ceil(numcols);
        for row in 0..numrows {
            let mut idx = row;
            loop {
                out.extend_from_slice(entries[idx].as_bytes());
                let next = idx + numrows;
                if next >= entries.len() {
                    break;
                }
                pad(&mut out, widths[idx], colw, spaces);
                idx = next;
            }
            out.push(b'\n');
        }
    }
    out
}

/// Splits a table line into cells. Without separators, runs of white space
/// separate (and leading or trailing ones are ignored); with them, every
/// separator character ends a cell. `limit` caps the number of cells: the
/// last one keeps the rest of the line.
fn split_cells(line: &str, separators: Option<&str>, limit: Option<usize>) -> Vec<String> {
    let is_sep = |c: char| match separators {
        Some(seps) => seps.contains(c),
        None => c.is_whitespace(),
    };
    let greedy = separators.is_none();
    let mut cells = Vec::new();
    let mut rest = line;
    if greedy {
        rest = rest.trim_start_matches(is_sep);
        if rest.is_empty() {
            return cells;
        }
    }
    loop {
        if limit.is_some_and(|l| cells.len() + 1 >= l) {
            cells.push(rest.to_string());
            return cells;
        }
        match rest.find(is_sep) {
            Some(pos) => {
                cells.push(rest[..pos].to_string());
                let sep_len = rest[pos..].chars().next().map_or(1, char::len_utf8);
                rest = &rest[pos + sep_len..];
                if greedy {
                    rest = rest.trim_start_matches(is_sep);
                    if rest.is_empty() {
                        return cells;
                    }
                }
            }
            None => {
                cells.push(rest.to_string());
                return cells;
            }
        }
    }
}

/// Resolves a comma-separated list of column names or 1-based numbers.
fn resolve_columns(spec: &str, names: &[String], count: usize) -> UResult<Vec<usize>> {
    let mut out = Vec::new();
    for item in spec.split(',').filter(|s| !s.is_empty()) {
        let idx = names.iter().position(|n| n == item).or_else(|| {
            item.parse::<usize>()
                .ok()
                .filter(|&n| n >= 1 && n <= count)
                .map(|n| n - 1)
        });
        match idx {
            Some(i) => out.push(i),
            None => {
                return Err(USimpleError::new(
                    1,
                    format!("undefined column name '{item}'"),
                ))
            }
        }
    }
    Ok(out)
}

fn json_string(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

struct Table<'a> {
    rows: Vec<Vec<String>>,
    names: Vec<String>,
    /// Visible columns, in output order.
    order: Vec<usize>,
    right: Vec<bool>,
    headings: bool,
    separator: &'a str,
}

impl Table<'_> {
    fn cell<'r>(row: &'r [String], col: usize) -> &'r str {
        row.get(col).map_or("", String::as_str)
    }

    fn render(&self) -> Vec<u8> {
        let mut widths = vec![0; self.right.len()];
        let header = self.headings.then_some(&self.names);
        for row in header.into_iter().chain(&self.rows) {
            for &col in &self.order {
                widths[col] = widths[col].max(width(Self::cell(row, col)));
            }
        }
        let mut out = Vec::new();
        for row in header.into_iter().chain(&self.rows) {
            for (i, &col) in self.order.iter().enumerate() {
                let text = Self::cell(row, col);
                let fill = widths[col] - width(text);
                let last = i + 1 == self.order.len();
                if self.right[col] {
                    out.extend(std::iter::repeat_n(b' ', fill));
                }
                out.extend_from_slice(text.as_bytes());
                if !last {
                    if !self.right[col] {
                        out.extend(std::iter::repeat_n(b' ', fill));
                    }
                    out.extend_from_slice(self.separator.as_bytes());
                }
            }
            out.push(b'\n');
        }
        out
    }

    fn render_json(&self, name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"{\n   ");
        json_string(&mut out, name);
        out.extend_from_slice(b": [\n");
        for (r, row) in self.rows.iter().enumerate() {
            out.extend_from_slice(if r == 0 { b"      {\n" } else { b"},{\n" });
            for (i, &col) in self.order.iter().enumerate() {
                out.extend_from_slice(b"         ");
                json_string(&mut out, &self.names[col]);
                out.extend_from_slice(b": ");
                match row.get(col).filter(|c| !c.is_empty()) {
                    Some(text) => json_string(&mut out, text),
                    None => out.extend_from_slice(b"null"),
                }
                if i + 1 < self.order.len() {
                    out.push(b',');
                }
                out.push(b'\n');
            }
            out.extend_from_slice(b"      ");
        }
        if !self.rows.is_empty() {
            out.extend_from_slice(b"}\n");
        }
        out.extend_from_slice(b"   ]\n}\n");
        out
    }
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    let matches = uu_app().try_get_matches_from(args)?;
    let get = |name: &str| matches.get_one::<String>(name).cloned();

    let json = matches.get_flag(options::JSON);
    let table = matches.get_flag(options::TABLE) || json;
    let names: Vec<String> = get(options::TABLE_COLUMNS)
        .map(|n| n.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    if json && names.is_empty() {
        return Err(USimpleError::new(
            1,
            "option --table-columns or --table-column required for --json",
        ));
    }
    let termwidth = match get(options::OUTPUT_WIDTH) {
        Some(w) => w
            .parse::<usize>()
            .ok()
            .filter(|&w| w > 0)
            .ok_or_else(|| USimpleError::new(1, format!("invalid columns argument: '{w}'")))?,
        None => terminal_width(),
    };
    let spaces = match get(options::USE_SPACES) {
        Some(n) => Some(
            n.parse::<usize>()
                .map_err(|_| USimpleError::new(1, format!("invalid spaces argument: '{n}'")))?,
        ),
        None => None,
    };
    let limit = match get(options::TABLE_COLUMNS_LIMIT) {
        Some(n) => Some(n.parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| {
            USimpleError::new(1, format!("invalid columns limit argument: '{n}'"))
        })?),
        None => None,
    };
    let keep_empty = matches.get_flag(options::KEEP_EMPTY_LINES);

    // Input: all files (or stdin), read before any output.
    let mut lines = Vec::new();
    match matches.get_many::<String>(options::FILES) {
        Some(files) => {
            for path in files {
                let result = File::open(path).and_then(|f| read_lines(f, &mut lines));
                if let Err(err) = result {
                    show_error!("{path}: {}", uucore::error::strip_errno(&err));
                    set_exit_code(1);
                }
            }
        }
        None => read_lines(io::stdin().lock(), &mut lines)?,
    }

    let separators = get(options::SEPARATOR);
    let rows: Vec<Vec<String>> = if table {
        lines
            .iter()
            .filter(|l| keep_empty || !l.is_empty())
            .map(|l| split_cells(l, separators.as_deref(), limit))
            .collect()
    } else {
        Vec::new()
    };
    let output = if table && rows.is_empty() {
        // No rows: no table, not even its header (as util-linux).
        Vec::new()
    } else if table {
        let count = rows
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0)
            .max(names.len());
        let mut names = names;
        names.resize(count, String::new());

        let hidden = match get(options::TABLE_HIDE) {
            Some(spec) => resolve_columns(&spec, &names, count)?,
            None => Vec::new(),
        };
        let mut right = vec![false; count];
        if let Some(spec) = get(options::TABLE_RIGHT) {
            for col in resolve_columns(&spec, &names, count)? {
                right[col] = true;
            }
        }
        let mut order = match get(options::TABLE_ORDER) {
            Some(spec) => resolve_columns(&spec, &names, count)?,
            None => Vec::new(),
        };
        order.dedup();
        for col in 0..count {
            if !order.contains(&col) {
                order.push(col);
            }
        }
        order.retain(|c| !hidden.contains(c));

        let headings_given =
            matches.contains_id(options::TABLE_COLUMNS) && names.iter().any(|n| !n.is_empty());
        let table = Table {
            rows,
            names,
            order,
            right,
            headings: headings_given && !matches.get_flag(options::TABLE_NOHEADINGS),
            separator: matches
                .get_one::<String>(options::OUTPUT_SEPARATOR)
                .map_or("  ", String::as_str),
        };
        if json {
            let name = get(options::TABLE_NAME).unwrap_or_else(|| "table".to_string());
            table.render_json(&name)
        } else {
            table.render()
        }
    } else {
        let entries: Vec<String> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        columnate(
            &entries,
            termwidth,
            matches.get_flag(options::FILLROWS),
            spaces,
        )
    };

    let mut stdout = io::stdout().lock();
    stdout.write_all(&output)?;
    stdout.flush()?;
    Ok(())
}

pub fn uu_app() -> Command {
    let value = |name: &'static str, short: char, value_name: &'static str, help: &'static str| {
        Arg::new(name)
            .short(short)
            .long(name)
            .value_name(value_name)
            .help(help)
            .action(ArgAction::Set)
    };
    let flag = |name: &'static str, short: char, help: &'static str| {
        Arg::new(name)
            .short(short)
            .long(name)
            .help(help)
            .action(ArgAction::SetTrue)
    };
    Command::new(uucore::util_name())
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(format_usage(USAGE))
        .infer_long_args(true)
        .arg(flag(options::TABLE, 't', "create a table"))
        .arg(value(
            options::TABLE_NAME,
            'n',
            "name",
            "table name for JSON output",
        ))
        .arg(value(
            options::TABLE_ORDER,
            'O',
            "columns",
            "specify order of output columns",
        ))
        .arg(value(
            options::TABLE_COLUMNS,
            'N',
            "names",
            "comma separated columns names",
        ))
        .arg(value(
            options::TABLE_COLUMNS_LIMIT,
            'l',
            "num",
            "maximal number of input columns",
        ))
        .arg(value(
            options::TABLE_NOEXTREME,
            'E',
            "columns",
            "don't count long text from the columns to column width (accepted, no effect)",
        ))
        .arg(flag(options::TABLE_NOHEADINGS, 'd', "don't print header"))
        .arg(flag(
            options::TABLE_MAXOUT,
            'm',
            "fill all available space (accepted, no effect)",
        ))
        .arg(flag(
            options::TABLE_HEADER_REPEAT,
            'e',
            "repeat header for each page (accepted, no effect)",
        ))
        .arg(value(
            options::TABLE_HIDE,
            'H',
            "columns",
            "don't print the columns",
        ))
        .arg(value(
            options::TABLE_RIGHT,
            'R',
            "columns",
            "right align text in these columns",
        ))
        .arg(value(
            options::TABLE_TRUNCATE,
            'T',
            "columns",
            "truncate text in the columns when necessary (accepted, no effect)",
        ))
        .arg(value(
            options::TABLE_WRAP,
            'W',
            "columns",
            "wrap text in the columns when necessary (accepted, no effect)",
        ))
        .arg(flag(
            options::KEEP_EMPTY_LINES,
            'L',
            "don't ignore empty lines",
        ))
        .arg(flag(options::JSON, 'J', "use JSON output format for table"))
        .arg(value(
            options::OUTPUT_WIDTH,
            'c',
            "width",
            "width of output in number of characters",
        ))
        .arg(
            value(
                options::OUTPUT_SEPARATOR,
                'o',
                "string",
                "columns separator for table output (default is two spaces)",
            )
            .allow_hyphen_values(true),
        )
        .arg(
            value(
                options::SEPARATOR,
                's',
                "string",
                "possible table delimiters",
            )
            .allow_hyphen_values(true),
        )
        .arg(flag(options::FILLROWS, 'x', "fill rows before columns"))
        .arg(value(
            options::USE_SPACES,
            'S',
            "number",
            "minimal whitespaces between columns (no tabs)",
        ))
        .arg(
            Arg::new(options::FILES)
                .value_name("FILE")
                .action(ArgAction::Append)
                .value_hint(clap::ValueHint::FilePath),
        )
}
