// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    fs::OpenOptions,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    mem::{self},
    num::NonZero,
    os::{fd::BorrowedFd, unix::process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    vec::Vec as StdVec,
};

use atoi::atoi;
use hashbrown::HashMap;
use memchr::memmem;
use parser::Redirection;
use slab::Slab;

use super::ExecMode;
use crate::{Interpreter, exactly_one_char, first_char, vm::types::Value};

#[derive(Debug)]
pub enum FilePath {
    Stdin,
    Stdout,
    Stderr,
    Fd(NonZero<i32>),
    Path(PathBuf),
}

/// An I/O operation the VM hands to the driver.
#[derive(Debug)]
pub enum IoRequest {
    Read {
        id: StreamId,
        buf: Vec<u8>,
    },
    Write {
        id: StreamId,
        buf: Vec<u8>,
    },
    Dependent(Box<[Self]>),
    Batched(Box<[Self]>),
    /// Plain `getline`: read the next record of the main input with
    /// [`Interpreter::read_getline_record`], or report its end with
    /// [`Interpreter::deliver_getline_eof`].
    NextRecord,
}

#[derive(Debug)]
pub enum IoResponse {
    Empty,
}

/// Identifies a stream in the VM's [`IoTable`]. The first three are stdio and
/// registered when the table is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamId(usize);

impl StreamId {
    pub const STDIN: Self = Self(0);
    pub const STDOUT: Self = Self(1);
    pub const STDERR: Self = Self(2);
}

/// Default buffer size for block-buffered streams.
const DEFAULT_BLOCK_SIZE: usize = 8 * 1024;

/// It is a bit unfortunate that the VM has to own the flushing logic IMO.
/// Unfortunately, it's the only sensible way to keep a fast path for buffered
/// I/O and not blow up the memory in the process. The driver could own this,
/// but perf for block-buffered I/O in hot loops would probably plummet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlushBehavior {
    Block(usize),
    Line,
    Unbuffered,
}

pub(crate) struct IoTable {
    /// Output files and commands opened by redirections, by name.
    outputs: HashMap<Box<[u8]>, StreamId>,
    slots: Slab<Stream>,
    /// Input files and commands opened by `getline`, by name.
    inputs: HashMap<Box<[u8]>, Input>,
    /// Names of open outputs and inputs, oldest first.
    opened: StdVec<Box<[u8]>>,
}

/// Where a stream's bytes go.
pub(crate) enum Sink {
    /// Standard output or error: written by the driver.
    Driver,
    File(std::fs::File),
    /// A command's standard input; `None` once it stopped reading.
    Pipe(Child, Option<ChildStdin>),
}

pub(crate) struct Stream {
    /// Bytes printed but not yet written.
    out: Vec<u8>,
    flush: FlushBehavior,
    sink: Sink,
}

/// An input opened by `getline < file` or `cmd | getline`.
pub(crate) struct Input {
    reader: BufReader<Box<dyn Read>>,
    leftover: StdVec<u8>,
    regex_cache: Option<Value<'static>>,
    child: Option<Child>,
}

/// `ERRNO` for an error: the system's message, without Rust's
/// ` (os error N)` suffix.
fn errno_text(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) if e.raw_os_error().is_some() => text[..i].to_owned(),
        _ => text,
    }
}

/// The shell that runs commands, as for gawk.
const SHELL: &str = "/bin/sh";

pub(crate) fn shell(cmd: &[u8]) -> Command {
    let mut c = Command::new(SHELL);
    c.arg("-c").arg(OsStr::from_bytes(cmd));
    c
}

/// A command's exit status as awk reports it: a signal counts as 256 + its
/// number.
pub(crate) fn exit_status(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 256 + status.signal().unwrap_or(0))
}

impl Stream {
    #[inline]
    pub(crate) const fn new(flush: FlushBehavior) -> Self {
        Self { out: Vec::new(), flush, sink: Sink::Driver }
    }

    /// Writes `buf` to a stream the VM writes itself.
    fn write_own(&mut self, buf: &[u8]) -> io::Result<()> {
        match &mut self.sink {
            Sink::Driver => unreachable!("the driver writes standard streams"),
            Sink::File(f) => f.write_all(buf),
            Sink::Pipe(_, stdin) => {
                if let Some(pipe) = stdin
                    && let Err(e) = pipe.write_all(buf)
                {
                    // The command stopped reading: drop the rest, as a writer
                    // killed by SIGPIPE would.
                    *stdin = None;
                    if e.kind() != ErrorKind::BrokenPipe {
                        return Err(e);
                    }
                }
                Ok(())
            }
        }
    }

    /// Writes out what is buffered, for streams the VM writes itself.
    fn flush_own(&mut self) -> io::Result<()> {
        if let Some(buf) = self.take() {
            self.write_own(&buf)?;
        }
        if let Sink::File(f) = &mut self.sink {
            f.flush()?;
        }
        Ok(())
    }

    /// Flushes and closes; returns the command's exit status for a pipe.
    fn close(mut self) -> io::Result<i32> {
        self.flush_own()?;
        match self.sink {
            Sink::Driver | Sink::File(_) => Ok(0),
            Sink::Pipe(mut child, stdin) => {
                drop(stdin);
                Ok(exit_status(child.wait()?))
            }
        }
    }

    /// Enables write access to the inner buffer; returns the inner buffer if it
    /// needs flushing.
    #[inline]
    pub(crate) fn fill_with(&mut self, f: impl FnOnce(&mut Vec<u8>)) -> Option<Vec<u8>> {
        let mid = self.out.len();
        f(&mut self.out);
        self.flush_new(mid)
    }

    /// Applies the flush flushing after `out[mid..]` was appended, and
    /// returns the bytes to send to the driver, if any.
    fn flush_new(&mut self, mid: usize) -> Option<Vec<u8>> {
        match self.flush {
            FlushBehavior::Unbuffered => self.take(),
            FlushBehavior::Block(n) => (self.out.len() >= n).then(|| self.take()).flatten(),
            FlushBehavior::Line => {
                let nl = memchr::memrchr(b'\n', &self.out[mid..])?;
                let end = mid + nl + 1;
                if end == self.out.len() {
                    self.take()
                } else {
                    // Keep the partial line for the next flush.
                    let tail = self.out.split_off(end);
                    Some(mem::replace(&mut self.out, tail))
                }
            }
        }
    }

    /// Replaces the inner buffer with a fresh one if it is not empty.
    pub(crate) fn take(&mut self) -> Option<Vec<u8>> {
        if self.out.is_empty() {
            return None;
        }
        let cap = match self.flush {
            FlushBehavior::Block(n) => n,
            FlushBehavior::Line | FlushBehavior::Unbuffered => 128,
        };
        Some(mem::replace(&mut self.out, Vec::with_capacity(cap)))
    }
}

impl IoTable {
    pub fn new() -> Self {
        let mut slots = Slab::new();
        for flush in [
            FlushBehavior::Unbuffered, // stdin: never written to
            FlushBehavior::Line,       // stdout: the driver sets it by tty-ness
            FlushBehavior::Unbuffered, // stderr
        ] {
            slots.insert(Stream::new(flush));
        }
        Self {
            outputs: HashMap::new(),
            slots,
            inputs: HashMap::new(),
            opened: StdVec::new(),
        }
    }

    /// The stream that `print > name` (or `>>`, `|`) writes to, opened on
    /// first use.
    pub(crate) fn output(&mut self, name: &[u8], kind: Redirection) -> io::Result<StreamId> {
        if let Some(&id) = self.outputs.get(name) {
            return Ok(id);
        }
        let sink = match kind {
            Redirection::CoprocessIn => return self.coprocess(name),
            Redirection::PipeIn => {
                let mut child = shell(name).stdin(Stdio::piped()).spawn()?;
                let stdin = child.stdin.take();
                Sink::Pipe(child, stdin)
            }
            // `-` is standard output, as for gawk.
            Redirection::WriteFile | Redirection::AppendFile if name == b"-" => {
                return Ok(self.track_output(name, StreamId::STDOUT));
            }
            Redirection::WriteFile | Redirection::AppendFile => match FilePath::from(name) {
                FilePath::Stdout => return Ok(self.track_output(name, StreamId::STDOUT)),
                FilePath::Stderr => return Ok(self.track_output(name, StreamId::STDERR)),
                FilePath::Fd(fd) => {
                    // SAFETY: only borrowed long enough to duplicate it.
                    let fd = unsafe { BorrowedFd::borrow_raw(fd.get()) };
                    Sink::File(std::fs::File::from(fd.try_clone_to_owned()?))
                }
                _ => {
                    let mut opts = OpenOptions::new();
                    if let Redirection::AppendFile = kind {
                        opts.append(true);
                    } else {
                        opts.write(true).truncate(true);
                    }
                    Sink::File(opts.create(true).open(OsStr::from_bytes(name))?)
                }
            },
        };
        let flush = FlushBehavior::Block(DEFAULT_BLOCK_SIZE);
        let id = StreamId(self.slots.insert(Stream { out: Vec::new(), flush, sink }));
        Ok(self.track_output(name, id))
    }

    /// The two-way pipe `print |& name` writes to and `name |& getline` reads
    /// from: one command, started on first use of either.
    pub(crate) fn coprocess(&mut self, name: &[u8]) -> io::Result<StreamId> {
        match (self.outputs.get(name), self.inputs.contains_key(name)) {
            (Some(&id), _) => return Ok(id),
            (None, true) => {
                return Err(io::Error::new(
                    ErrorKind::BrokenPipe,
                    "attempt to write to closed write end of two-way pipe",
                ));
            }
            (None, false) => {}
        }
        let mut child = shell(name).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout was piped");
        self.inputs.insert(
            name.into(),
            Input {
                reader: BufReader::new(Box::new(stdout)),
                leftover: StdVec::new(),
                regex_cache: None,
                child: None,
            },
        );
        // gawk flushes everything written to a coprocess.
        let flush = FlushBehavior::Unbuffered;
        let sink = Sink::Pipe(child, stdin);
        let id = StreamId(self.slots.insert(Stream { out: Vec::new(), flush, sink }));
        Ok(self.track_output(name, id))
    }

    /// `close(name, "to")` (`to`) or `close(name, "from")` of a two-way pipe:
    /// closes one end. Closing the "to" end lets the command see the end of
    /// its input; the command is waited for once the "from" end closes.
    pub(crate) fn close_end(&mut self, name: &[u8], to: bool) -> Option<io::Result<i32>> {
        if to {
            let id = self.outputs.remove(name)?;
            if self.is_driver_stream(id) || !self.inputs.contains_key(name) {
                self.outputs.insert(name.into(), id);
                return None;
            }
            let mut stream = self.slots.remove(id.0);
            let res = stream.flush_own();
            if let Sink::Pipe(child, stdin) = stream.sink {
                drop(stdin);
                self.inputs.get_mut(name).expect("checked above").child = Some(child);
            }
            Some(res.map(|()| 0))
        } else {
            let Some(&id) = self.outputs.get(name) else {
                return self.close(name);
            };
            drop(self.inputs.remove(name)?);
            // As gawk does, wait for the command (its input stays open).
            match &mut self.slots[id.0].sink {
                Sink::Pipe(child, _) => Some(child.wait().map(exit_status)),
                _ => Some(Ok(0)),
            }
        }
    }

    fn track_output(&mut self, name: &[u8], id: StreamId) -> StreamId {
        self.outputs.insert(name.into(), id);
        self.opened.push(name.into());
        id
    }

    pub(crate) fn is_output_open(&self, name: &[u8]) -> bool {
        self.outputs.contains_key(name)
    }

    pub(crate) fn is_input_open(&self, name: &[u8]) -> bool {
        self.inputs.contains_key(name)
    }

    pub(crate) fn is_driver_stream(&self, id: StreamId) -> bool {
        matches!(self.slots[id.0].sink, Sink::Driver)
    }

    /// Writes bytes that came due on a stream the VM writes itself.
    pub(crate) fn write_due(&mut self, id: StreamId, buf: &[u8]) -> io::Result<()> {
        self.get_mut(id).write_own(buf)
    }

    /// Writes out every stream the VM writes itself.
    pub(crate) fn flush_own(&mut self) -> io::Result<()> {
        for (_, s) in &mut self.slots {
            if !matches!(s.sink, Sink::Driver) {
                s.flush_own()?;
            }
        }
        Ok(())
    }

    /// `fflush(name)`: `None` if no output of that name is open.
    pub(crate) fn flush_named(&mut self, name: &[u8]) -> Option<io::Result<()>> {
        let id = *self.outputs.get(name)?;
        let s = self.get_mut(id);
        Some(if matches!(s.sink, Sink::Driver) {
            Ok(())
        } else {
            s.flush_own()
        })
    }

    /// `close(name)`: the exit status for commands, 0 for files, and `None`
    /// if nothing of that name is open.
    pub(crate) fn close(&mut self, name: &[u8]) -> Option<io::Result<i32>> {
        let mut res = None;
        self.opened.retain(|n| &**n != name);
        if let Some(mut input) = self.inputs.remove(name) {
            drop(input.reader);
            res = Some(match input.child.as_mut() {
                Some(child) => child.wait().map(exit_status),
                None => Ok(0),
            });
        }
        if let Some(id) = self.outputs.remove(name) {
            res = Some(if self.is_driver_stream(id) {
                Ok(0)
            } else {
                self.slots.remove(id.0).close()
            });
        }
        res
    }

    /// Closes the most recently opened output or input, as gawk does at exit.
    /// `None` once all are closed; `Some(Ok(Some(req)))` when the newest is
    /// standard output or error, whose bytes the driver must write.
    pub(crate) fn close_newest(&mut self) -> Option<io::Result<Option<IoRequest>>> {
        let name = self.opened.last()?.clone();
        let std = self
            .outputs
            .get(&name)
            .copied()
            .filter(|&id| self.is_driver_stream(id));
        let res = self.close(&name).unwrap_or(Ok(0));
        Some(res.map(|_| {
            let id = std?;
            self.get_mut(id)
                .take()
                .map(|buf| IoRequest::Write { id, buf })
        }))
    }

    /// Reads the next record from the file or command `name`, opened on first
    /// use. Returns `RT`, or `Ok(None)` at its end.
    pub(crate) fn read_from(
        &mut self,
        name: &[u8],
        command: bool,
        rs: &Value,
        mode: ExecMode,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<StdVec<u8>>> {
        if !self.inputs.contains_key(name) {
            let (reader, child): (Box<dyn Read>, _) = if command {
                let mut child = shell(name).stdout(Stdio::piped()).spawn()?;
                let stdout = child.stdout.take().expect("stdout was piped");
                (Box::new(stdout), Some(child))
            } else if name == b"-" || matches!(FilePath::from(name), FilePath::Stdin) {
                (Box::new(io::stdin()), None)
            } else {
                (
                    Box::new(std::fs::File::open(OsStr::from_bytes(name))?),
                    None,
                )
            };
            let input = Input {
                reader: BufReader::new(reader),
                leftover: StdVec::new(),
                regex_cache: None,
                child,
            };
            self.inputs.insert(name.into(), input);
            self.opened.push(name.into());
        }
        let input = self.inputs.get_mut(name).expect("opened above");
        let mut src = RecordSource {
            leftover: &mut input.leftover,
            regex_cache: &mut input.regex_cache,
            mode,
        };
        Ok(src
            .read(rs, &mut input.reader, out)?
            .map(|rt| rt.to_bytes().into_owned()))
    }

    pub(crate) fn get_mut(&mut self, id: StreamId) -> &mut Stream {
        &mut self.slots[id.0]
    }

    pub(crate) fn set_flush(&mut self, id: StreamId, flush: FlushBehavior) {
        self.get_mut(id).flush = flush;
    }

    /// Takes the buffered output of the first stream that has any.
    pub(crate) fn flush_one(&mut self) -> Option<IoRequest> {
        self.slots
            .iter_mut()
            .filter(|(_, s)| matches!(s.sink, Sink::Driver))
            .find_map(|(i, s)| {
                s.take()
                    .map(|buf| IoRequest::Write { id: StreamId(i), buf })
            })
    }

    /// Takes the buffered output of all open writable streams.
    pub(crate) fn flush_all(&mut self) -> IoRequest {
        IoRequest::Batched(
            self.slots
                .iter_mut()
                .filter(|(_, s)| matches!(s.sink, Sink::Driver))
                .filter_map(|(i, s)| {
                    s.take()
                        .map(|buf| IoRequest::Write { id: StreamId(i), buf })
                })
                .collect(),
        )
    }
}

impl Default for IoTable {
    fn default() -> Self {
        Self::new()
    }
}

impl From<&[u8]> for FilePath {
    fn from(value: &[u8]) -> Self {
        match value {
            b"/dev/stdin" | b"/dev/fd/0" => Self::Stdin,
            b"/dev/stdout" | b"/dev/fd/1" => Self::Stdout,
            b"/dev/stderr" | b"/dev/fd/2" => Self::Stderr,
            s if let Some(n) = s.strip_prefix(b"/dev/fd/").and_then(atoi::<i32>)
                && n.is_positive() =>
            {
                // SAFETY: The zero variant is handled in the first arm *and* in
                // the `is_positive` check.
                Self::Fd(unsafe { NonZero::new_unchecked(n) })
            }
            s => cfg_select! {
                unix => Self::Path(OsStr::from_bytes(s).into()),
                _ => Self::Path(String::from_utf8_lossy(s).into_owned().into()),
            },
        }
    }
}

impl Interpreter<'_> {
    /// A bit dirty, but does the trick.
    pub fn set_stdout_tty(&mut self, is_a_tty: bool) {
        let flush = if is_a_tty {
            FlushBehavior::Line
        } else {
            FlushBehavior::Block(DEFAULT_BLOCK_SIZE)
        };
        self.io.set_flush(StreamId::STDOUT, flush);
    }

    pub fn flush_one(&mut self) -> Option<IoRequest> {
        self.io.flush_one()
    }

    pub fn flush_all(&mut self) -> IoRequest {
        self.io.flush_all()
    }

    /// At exit: closes the files and commands the program opened, newest
    /// first, waiting for commands to finish. See [`IoTable::close_newest`].
    pub fn close_newest(&mut self) -> Option<io::Result<Option<IoRequest>>> {
        self.io.close_newest()
    }

    /// For a plain `getline`: reads the next main-input record, counts it
    /// and keeps it for the instruction. `false` at the end of `reader`.
    pub fn read_getline_record(&mut self, reader: impl BufRead) -> io::Result<bool> {
        let rs = self.symbols.rs.clone();
        let mut buf = StdVec::new();
        let mut src = RecordSource {
            leftover: &mut self.rs_leftover,
            regex_cache: &mut self.rs_regex_cache,
            mode: self.mode,
        };
        let Some(rt) = src.read(&rs, reader, &mut buf)? else {
            return Ok(false);
        };
        self.symbols.rt = rt;
        self.symbols.nr = &self.symbols.nr + &Value::new_int(1);
        self.symbols.fnr = &self.symbols.fnr + &Value::new_int(1);
        self.main_getline = Some(Some(buf));
        Ok(true)
    }

    /// Sets `ARGV[0..]` and `ARGC` before the program runs.
    pub fn set_args<'s>(&mut self, args: impl IntoIterator<Item = &'s [u8]>) {
        let mut array = Value::empty_array();
        let mut n = 0;
        for arg in args {
            array.array_insert(
                n.to_string().into_bytes(),
                Value::new_input_string(arg.into()),
            );
            n += 1;
        }
        self.symbols.argv = array;
        self.symbols.argc = Value::new_int(n);
    }

    /// `ARGC`, as the program left it.
    pub fn argc(&self) -> usize {
        let n = self.symbols.argc.to_num();
        if n > 0.0 { n as usize } else { 0 }
    }

    /// `ARGV[i]`, if the program did not delete it.
    pub fn argv(&mut self, i: usize) -> Option<StdVec<u8>> {
        let key = i.to_string().into_bytes();
        if !self.symbols.argv.has_array_elem(&key)? {
            return None;
        }
        Some(
            self.symbols
                .argv
                .get_array_elem(&key)?
                .to_bytes()
                .into_owned(),
        )
    }

    /// `ARGIND`: the index in `ARGV` of the file being read.
    pub fn set_argind(&mut self, i: usize) {
        self.symbols.argind = Value::new_int(i as i32);
    }

    /// For a plain `getline`: the main input has no more records.
    pub fn deliver_getline_eof(&mut self) {
        self.main_getline = Some(None);
    }

    pub(crate) fn set_errno(&mut self, e: &io::Error) {
        self.symbols.errno = Value::new_string(errno_text(e).into_bytes().as_slice().into());
    }

    /// sets the built-in variables about the new file and handles errors from the I/O layer
    /// appropriately. Note that the VM is sans-io, so such logic lives separated here.
    ///
    /// Gives `res` back when the open error is fatal.
    pub fn begin_file_prelude(
        &mut self,
        f: Option<&Path>,
        res: Option<io::Error>,
        has_begin_file: bool,
    ) -> io::Result<()> {
        // If path is none, this is stdin (filename `-`).
        let name = f.map_or(b"-".as_slice(), |p| p.as_os_str().as_encoded_bytes());
        self.symbols.filename = Value::new_string(name.into());
        match res {
            Some(ref e) => self.set_errno(e),
            None => self.symbols.errno = Value::new_str(b""),
        }
        self.symbols.fnr = Value::new_int(0);
        // Like gawk, BEGINFILE never sees the previous file's last record.
        // Without BEGINFILE, $0 survives an empty last file for END.
        if has_begin_file {
            self.record.clear();
        }

        // Leftover input must not leak across files.
        self.rs_leftover.clear();

        // TODO: an open error isn't fatal when `PROCINFO` marks input as non-fatal.
        res.map_or(Ok(()), |e| {
            let name = String::from_utf8_lossy(name);
            let text = format!("cannot open file `{name}' for reading: {}", errno_text(&e));
            Err(io::Error::new(e.kind(), text))
        })
    }

    // TODO: on Windows, we must strip `\r` depending on BINMODE.
    pub fn read_record(&mut self, mut reader: impl BufRead) -> io::Result<bool> {
        if self.rs_leftover.is_empty() && reader.fill_buf()?.is_empty() {
            return Ok(false);
        }

        let rs = self.symbols.rs.clone();
        let mut buf = mem::take(&mut self.read_buf);
        let mut src = RecordSource {
            leftover: &mut self.rs_leftover,
            regex_cache: &mut self.rs_regex_cache,
            mode: self.mode,
        };
        let rt = src.read(&rs, reader, &mut buf)?;
        let got = rt.is_some();
        self.symbols.rt = rt.unwrap_or_else(|| Value::new_str(b""));
        // At EOF, keep NR, FNR and $0 of the last record for END.
        if got {
            mem::swap(self.record.write_new(), &mut buf);
            self.symbols.nr = &self.symbols.nr + &Value::new_int(1);
            self.symbols.fnr = &self.symbols.fnr + &Value::new_int(1);
        }
        self.read_buf = buf;
        Ok(got)
    }
}

/// Where records come from: input not yet split into records, and the
/// compiled regex `RS` last used on it.
pub(crate) struct RecordSource<'r, 'a> {
    pub(crate) leftover: &'r mut StdVec<u8>,
    pub(crate) regex_cache: &'r mut Option<Value<'a>>,
    pub(crate) mode: ExecMode,
}

impl<'a> RecordSource<'_, 'a> {
    /// Reads the next record, as split by `rs`, into `out`. Returns the text
    /// that ended it (`RT`), or `None` at the end of the input.
    pub(crate) fn read(
        &mut self,
        rs: &Value,
        reader: impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        let rs_bytes = &*rs.to_bytes();
        let mode = self.mode;
        if rs_bytes.is_empty() {
            // Blank-line separated records (`RS = ""`).
            self.read_blank_lines(reader, out)
        } else if rs.is_regex() {
            // `@/./` is a regexp even though it is a single character.
            self.read_regex(&rs.regex_source(mode), reader, out)
        } else if mode == ExecMode::Posix {
            // POSIX: never a regexp — only the first character (or first byte).
            if let Some(c) = first_char(rs_bytes) {
                self.read_until_char(c, reader, out)
            } else {
                self.read_until_byte(rs_bytes[0], reader, out)
            }
        } else if let Some(c) = exactly_one_char(rs_bytes) {
            self.read_until_char(c, reader, out)
        } else {
            // Multi-character (or non-UTF-8) `RS` is a regexp (gawk extension).
            self.read_regex(&rs.regex_source(mode), reader, out)
        }
    }

    fn read_regex(
        &mut self,
        rs: &[u8],
        mut reader: impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        self.ensure_rs_regex(rs);

        // Grow the leftover buffer until we see a usable non-empty match or EOF.
        // Empty matches are ignored: `RS = "()"` must not split between chars.
        // A match that ends at the buffer end may still grow (e.g. `RS = "\n+"`),
        // so keep reading unless we have reached EOF.
        let mut at_eof = false;
        loop {
            let range = {
                let re = self.regex_cache.as_ref().unwrap();
                re.find_nonempty_match(self.leftover, self.mode)
                    .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?
            };
            if let Some(range) = range {
                let touches_end = range.end == self.leftover.len();
                if !touches_end || at_eof {
                    out.clear();
                    let rec = &mut *out;
                    rec.extend_from_slice(&self.leftover[..range.start]);
                    let rt = Value::new_string(self.leftover[range.start..range.end].into());
                    self.leftover.drain(..range.end);
                    return Ok(Some(rt));
                }
                // Match reaches the end of the buffered input; try to extend it.
            }

            if at_eof {
                if self.leftover.is_empty() {
                    return Ok(None);
                }
                out.clear();
                let rec = &mut *out;
                rec.append(self.leftover);
                return Ok(Some(Value::new_str(b"")));
            }

            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                at_eof = true;
                continue;
            }
            let n = buf.len();
            self.leftover.extend_from_slice(buf);
            reader.consume(n);
        }
    }

    /// Caches a regex `Value` for `RS` while the pattern is unchanged.
    ///
    /// gawk keeps `typeof(RS)` as `"string"` after regexp splitting, so we do
    /// not type-taint `symbols.rs`; the automaton lives in this cache instead.
    fn ensure_rs_regex(&mut self, rs: &[u8]) {
        let needs_compile = self
            .regex_cache
            .as_ref()
            .is_none_or(|v| v.as_str() != Some(rs));
        if needs_compile {
            *self.regex_cache = Some(Value::new_regex(rs.into()));
        }
    }

    fn read_until_char(
        &mut self,
        c: char,
        mut reader: impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        self.read_until_delim(bytes, &mut reader, out)
    }

    fn read_until_byte(
        &mut self,
        byte: u8,
        mut reader: impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        self.read_until_delim(&[byte], &mut reader, out)
    }

    /// Character / byte `RS`, consuming any `rs_leftover` from a previous regexp
    /// `RS` before reading the underlying stream.
    fn read_until_delim(
        &mut self,
        delim: &[u8],
        reader: &mut impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        // Drain leftover from a prior regexp RS first so mid-file RS changes
        // do not drop already-buffered input.
        if let Some(pos) = find_delim(self.leftover, delim) {
            out.clear();
            let rec = &mut *out;
            rec.extend_from_slice(&self.leftover[..pos]);
            let rt = Value::new_string(delim.into());
            self.leftover.drain(..pos + delim.len());
            return Ok(Some(rt));
        }

        // It is correct behavior that we terminate the record on EOF too,
        // even if the text file is malformed (no trailing newline).
        let (read_ok, found_delim) = {
            out.clear();
            let rec = &mut *out;
            rec.append(self.leftover);
            match *delim {
                [byte] => {
                    // fast path: single search
                    let read = reader.read_until(byte, rec)?;
                    let found_delim = rec.pop_if(|&mut last| last == byte).is_some();
                    (read > 0 || !rec.is_empty() || found_delim, found_delim)
                }
                [.., last] => {
                    // slow path: loop searching multiple bytes or EOF.
                    let mut found = false;
                    let mut read_any = false;
                    while reader.read_until(last, rec)? > 0 {
                        read_any = true;
                        if rec.ends_with(delim) {
                            rec.truncate(rec.len() - delim.len());
                            found = true;
                            break;
                        }
                    }
                    (found || read_any || !rec.is_empty(), found)
                }
                // This would be a bug in the std. It is often optimized away.
                _ => unreachable!(),
            }
        };
        let rt = if found_delim {
            Value::new_string(delim.into())
        } else {
            Value::new_str(b"")
        };
        Ok(read_ok.then_some(rt))
    }

    /// Blank-line record separation for `RS = ""`.
    ///
    /// Leading newlines are skipped. A record ends at the first blank line; the
    /// run of separating newlines becomes `RT`. A final newline at EOF (without
    /// a following blank line) is stripped from the record and stored in `RT`.
    ///
    /// Any `rs_leftover` from a previous regexp `RS` is consumed first.
    fn read_blank_lines(
        &mut self,
        mut reader: impl BufRead,
        out: &mut StdVec<u8>,
    ) -> io::Result<Option<Value<'a>>> {
        // Merge leftover into a working buffer so mid-file RS changes keep bytes.
        let mut pending = mem::take(self.leftover);
        let start = pending
            .iter()
            .position(|&b| b != b'\n')
            .unwrap_or(pending.len());
        pending.drain(..start);

        if pending.is_empty() {
            // Skip leading newlines on the stream (byte `\n`, not a UTF-8 char).
            loop {
                let buf = reader.fill_buf()?;
                if buf.is_empty() {
                    return Ok(None);
                }
                if let [b'\n', ..] = buf {
                    reader.consume(1);
                    continue;
                }
                break;
            }
        }

        let (rt, tail) = {
            out.clear();
            let rec = &mut *out;
            rec.append(&mut pending);

            loop {
                if let Some((content_len, rt_len)) = blank_line_split(rec) {
                    let rt = rec[content_len..content_len + rt_len].to_vec();
                    let tail = rec.split_off(content_len + rt_len);
                    rec.truncate(content_len);
                    break (rt, tail);
                }

                let n = reader.read_until(b'\n', rec)?;
                if n == 0 || !rec.ends_with(b"\n") {
                    break (Vec::new(), Vec::new());
                }

                let buf = reader.fill_buf()?;
                if buf.is_empty() {
                    rec.pop();
                    break (Vec::from(b"\n".as_slice()), Vec::new());
                }
                if let [b'\n', ..] = buf {
                    rec.pop();
                    let mut rt = Vec::from(b"\n".as_slice());
                    while {
                        let b = reader.fill_buf()?;
                        matches!(b.first(), Some(&b'\n'))
                    } {
                        rt.push(b'\n');
                        reader.consume(1);
                    }
                    break (rt, Vec::new());
                }
            }
        };

        *self.leftover = tail;
        Ok(Some(Value::new_string(rt.as_slice().into())))
    }
}

/// Finds a blank-line boundary in `buf`.
///
/// Returns `(content_len, rt_len)` where `buf[..content_len]` is the record and
/// `buf[content_len..content_len + rt_len]` is the run of separator newlines.
/// Boundaries are newline *bytes* (`0x0A`), matching awk's byte-oriented records.
fn blank_line_split(buf: &[u8]) -> Option<(usize, usize)> {
    for (i, &b) in buf.iter().enumerate() {
        if b != b'\n' || buf.get(i + 1) != Some(&b'\n') {
            continue;
        }
        let rt_len = buf[i..].iter().take_while(|&&c| c == b'\n').count();
        return Some((i, rt_len));
    }
    None
}

/// Byte offset of the first occurrence of `delim` in `haystack`.
fn find_delim(haystack: &[u8], delim: &[u8]) -> Option<usize> {
    if delim.is_empty() {
        return None;
    }
    memmem::find(haystack, delim)
}
