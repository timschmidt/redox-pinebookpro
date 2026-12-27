// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    convert::Infallible,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Result, StdinLock, Write, stderr, stdin},
    mem::ManuallyDrop,
    path::Path,
    process::exit,
};

use interpreter::{
    Bytecode, CodeRange, CtrlSig, Interpreter, InterpreterError, Signal, Task,
    io::{IoRequest, IoResponse, StreamId},
};
use parser::{DiagnosticStore, StaticInterner};

use crate::{
    cli::{ArgQueueItem, KeyValue},
    utils::{AWK_FATAL_CODE, exit_err},
};

pub struct AwkRt<'a, 'b> {
    intrp: &'b mut Interpreter<'a>,
    /// The task every rule chunk runs on. Today the driver is sequential, so a
    /// single task is reused (see [`Task::recycle`]); a concurrent driver
    /// would keep a set of these instead.
    task: Task<'a>,
    // Owned (not `&'a Bytecode<'a>`) so arena-invariant values like
    // `Rc<RefCell<_>>` arrays do not force a self-borrow of a local.
    bc: Bytecode<'a>,
    diagnostics: DiagnosticStore,
    /// The next `ARGV` index to look at, and whether an input was read.
    next_arg: usize,
    saw_input: bool,
    /// `--posix`: how escapes in operand assignments are decoded.
    posix: bool,
    /// The main input: the file being read, if one is open.
    reader: BufReader<ReadSource<'static>>,
    input_open: bool,
}

impl<'a, 'b> AwkRt<'a, 'b> {
    pub fn new(
        intrp: &'b mut Interpreter<'a>,
        bc: Bytecode<'a>,
        diagnostics: DiagnosticStore,
        posix: bool,
    ) -> Self {
        let task = intrp.spawn(CodeRange::default());
        intrp.set_stdout_tty(stdout().is_terminal());
        Self {
            intrp,
            task,
            bc,
            diagnostics,
            next_arg: 1,
            saw_input: false,
            posix,
            reader: BufReader::new(ReadSource::None),
            input_open: false,
        }
    }

    pub fn main_event_loop(&mut self) -> Result<()> {
        // Only fatal errors are `?` up the call stack. These include I/O errors
        // the VM does not handle, as well as runtime errors like div by zero.
        let res = self.run_phases();
        // A fatal error must not lose the output that came before it.
        let closed = self.shutdown();
        res.and(closed)
    }

    /// Closes what the program opened, newest first, then writes out standard
    /// output and error, in gawk's order.
    fn shutdown(&mut self) -> Result<()> {
        let mut res = Ok(());
        while let Some(step) = self.intrp.close_newest() {
            match step {
                Ok(Some(req)) => {
                    self.perform_io(&req)?;
                }
                Ok(None) => {}
                Err(e) => res = res.and(Err(e)),
            }
        }
        self.flush_streams()?;
        res
    }

    fn run_phases(&mut self) -> Result<()> {
        self.begin_event_loop()?;
        self.rule_event_loop()?;
        match self.end_event_loop(None)? {}
    }

    /// Flushes the output and exits.
    fn finish(&mut self, code: i32) -> ! {
        match self.shutdown() {
            Ok(()) => exit(code),
            Err(err) => exit_err(Some(err), AWK_FATAL_CODE),
        }
    }

    /// Runs `code` to completion, dispatching I/O signals from the VM.
    fn drive(&mut self, code: CodeRange) -> Result<CtrlSig> {
        self.task.recycle(code);
        let mut wake = None;
        loop {
            match self.intrp.poll(&mut self.task, &self.bc, wake.take()) {
                Ok(Signal::Suspend(req)) => wake = Some(self.perform_io(&req)),
                Ok(Signal::Terminal(t)) => return Ok(t),
                Err(err) => return self.report(&err),
            }
        }
    }

    /// Reports a runtime error. The task that raised it is dead, so the chunk
    /// is abandoned either way; all errors are fatal today, but if one is ever
    /// not, execution carries on with the next chunk.
    fn report(&mut self, err: &InterpreterError) -> Result<CtrlSig> {
        // Keep stdout and stderr in program order.
        let _ = self.flush_streams();
        err.emit_diagnostic(&mut self.diagnostics);
        self.diagnostics.flush()?;
        if self.diagnostics.is_unrecoverable() {
            exit_err(Option::<io::Error>::None, AWK_FATAL_CODE);
        }
        Ok(CtrlSig::End)
    }

    pub fn begin_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.begin_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| ()),
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "BEGIN").into())
            }
        }
    }

    /// Called by [`Self::rule_event_loop`] each time a file or stdin is processed. This is
    /// important since the VM must set some variables and handle I/O errors logic.
    #[must_use = "Handle file skipping"]
    pub fn begin_file_event_loop(
        &mut self,
        path: Option<&Path>,
        res: Option<io::Error>,
    ) -> Result<bool> {
        let code = self.bc.begin_file_code();
        let open_res = self.intrp.begin_file_prelude(path, res, !code.is_empty());
        match self.drive(code)? {
            // Like gawk, BEGINFILE may skip a file that didn't open; if it doesn't, that's fatal.
            CtrlSig::NextFile => Ok(true),
            CtrlSig::End => open_res.map(|_| false),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| false),
            sig @ CtrlSig::Next => Err(misplaced_ctrl_sig(&sig, "BEGINFILE").into()),
        }
    }

    pub fn end_file_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.end_file_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| ()),
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "ENDFILE").into())
            }
        }
    }

    /// Runs the END rules and exits. `code` is the status of an earlier `exit`, if any; a bare
    /// `exit` in END keeps it, and with neither the status is 0.
    pub fn end_event_loop(&mut self, code: Option<i32>) -> Result<Infallible> {
        match self.drive(self.bc.end_code())? {
            CtrlSig::Exit(end_code) => self.finish(end_code.or(code).unwrap_or(0)),
            CtrlSig::End => self.finish(code.unwrap_or(0)),
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "END").into())
            }
        }
    }

    /// Executes the user's regular rules. Will consume the arguments queue and dispatch as needed.
    pub fn rule_event_loop(&mut self) -> Result<()> {
        let range = self.bc.rules_code();
        // Input is read unless the program has only BEGIN rules
        if range.is_empty()
            && self.bc.end_code().is_empty()
            && self.bc.begin_file_code().is_empty()
            && self.bc.end_file_code().is_empty()
        {
            return Ok(());
        }

        loop {
            if !self.input_open && !self.open_next_input()? {
                return Ok(());
            }
            // File event loop: read record, wrap rule event loop, endfile.
            // A `getline` in the rules may move on to the next file.
            while self.input_open && self.intrp.read_record(&mut self.reader)? {
                match self.drive(range.clone())? {
                    CtrlSig::End | CtrlSig::Next => {} // read next record & run rules
                    CtrlSig::NextFile => break,        // clean-up & read next file
                    CtrlSig::Exit(code) => return self.end_event_loop(code).map(|_| ()),
                }
            }
            if self.input_open {
                self.end_file_event_loop()?;
                self.close_input();
            }
        }
    }

    /// Opens the next input file of the queue and runs BEGINFILE; `false`
    /// when none is left.
    /// The operands are `ARGV[1]` to `ARGV[ARGC-1]` as the program left them
    /// (empty or deleted ones are skipped); with no input operand, standard
    /// input is read.
    fn open_next_input(&mut self) -> Result<bool> {
        loop {
            let item = if self.next_arg < self.intrp.argc() {
                let i = self.next_arg;
                self.next_arg += 1;
                match self.intrp.argv(i) {
                    Some(arg) if !arg.is_empty() => {
                        self.intrp.set_argind(i);
                        ArgQueueItem::from_operand(&operand(&arg))
                    }
                    _ => continue,
                }
            } else if !self.saw_input {
                ArgQueueItem::Stdio
            } else {
                return Ok(false);
            };
            let (path, res) = match &item {
                ArgQueueItem::File(path) => {
                    (Some(path.as_path()), File::open(path).map(ReadSource::File))
                }
                ArgQueueItem::Stdio => (None, Ok(ReadSource::Stdin(stdin().lock()))),
                ArgQueueItem::Assignment(KeyValue { var, value }) => {
                    let value = StaticInterner::resolve(*value, |s| lexer::unescape(s, self.posix));
                    self.intrp
                        .assign_variable(*var, &value)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    continue;
                }
            };
            self.saw_input = true;
            let src = match res {
                Ok(src) => {
                    if self.begin_file_event_loop(path, None)? {
                        // gawk still runs ENDFILE for a file that opened.
                        self.end_file_event_loop()?;
                        continue;
                    }
                    src
                }
                Err(err) => {
                    // Not returning an error here implies `Ok(true)`.
                    self.begin_file_event_loop(path, Some(err))?;
                    continue;
                }
            };
            self.reader.consume(self.reader.buffer().len());
            *self.reader.get_mut() = src;
            self.input_open = true;
            return Ok(true);
        }
    }

    /// Runs `f`, which may run rules, while the task waiting in `getline`
    /// is set aside.
    fn on_side_task<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let side = self.intrp.spawn(CodeRange::default());
        let waiting = std::mem::replace(&mut self.task, side);
        let res = f(self);
        self.task = waiting;
        res
    }

    /// Closes the main input file before the next one is opened.
    fn close_input(&mut self) {
        *self.reader.get_mut() = ReadSource::None;
        self.input_open = false;
    }

    /// Plain `getline`: reads the next record of the main input for the VM,
    /// moving on to the next file at the end of one. As in gawk, that runs
    /// the ENDFILE and BEGINFILE rules.
    fn getline_main(&mut self) -> Result<()> {
        loop {
            if !self.input_open && !self.on_side_task(Self::open_next_input)? {
                self.intrp.deliver_getline_eof();
                return Ok(());
            }
            if self.intrp.read_getline_record(&mut self.reader)? {
                return Ok(());
            }
            self.on_side_task(Self::end_file_event_loop)?;
            self.close_input();
        }
    }

    /// Writes out everything the VM still buffers.
    fn flush_streams(&mut self) -> Result<()> {
        // on a sync driver, draining each stream is less wasteful since it
        // doesn't incur the batched request for io_uring.
        while let Some(req) = self.intrp.flush_one() {
            self.perform_io(&req)?;
        }
        Ok(())
    }

    fn perform_io(&mut self, req: &IoRequest) -> Result<IoResponse> {
        match req {
            IoRequest::Write { id: StreamId::STDOUT, buf } => {
                stdout().write_all(buf).map(|()| IoResponse::Empty)
            }
            IoRequest::Write { id: StreamId::STDERR, buf } => {
                stderr().write_all(buf).map(|()| IoResponse::Empty)
            }
            IoRequest::NextRecord => self.getline_main().map(|()| IoResponse::Empty),
            IoRequest::Batched(reqs) | IoRequest::Dependent(reqs) => {
                for req in reqs {
                    self.perform_io(req)?;
                }
                Ok(IoResponse::Empty)
            }
            _ => todo!(),
        }
    }
}

/// An `ARGV` element as an operand.
fn operand(arg: &[u8]) -> std::ffi::OsString {
    cfg_select! {
        unix => {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(arg).to_owned()
        }
        _ => String::from_utf8_lossy(arg).into_owned().into(),
    }
}

#[inline]
fn stdout() -> ManuallyDrop<File> {
    cfg_select! {
        windows => {
            use std::os::windows::io::{AsRawHandle, FromRawHandle};
            // SAFETY: stdout handle stays open; ManuallyDrop never closes it (assumes it is valid).
            ManuallyDrop::new(unsafe { File::from_raw_handle(io::stdout().as_raw_handle()) })
        }
        _ => {
            use std::os::fd::{AsRawFd, FromRawFd};
            // SAFETY: fd 1 stays open; ManuallyDrop never closes it (assumes it was open at start).
            ManuallyDrop::new(unsafe { File::from_raw_fd(io::stdout().as_raw_fd()) })
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum EventError {
    /// `next` and `nextfile` are rejected by the parser in BEGIN, END, BEGINFILE and ENDFILE, but
    /// a function called from there can still reach one. gawk makes that fatal at run time.
    #[error("fatal: `{stmt}' cannot be called from a `{rule}' rule")]
    MisplacedCtrlSig { stmt: &'static str, rule: &'static str },
}

impl From<EventError> for io::Error {
    fn from(err: EventError) -> Self {
        Self::other(err)
    }
}

const fn misplaced_ctrl_sig(sig: &CtrlSig, rule: &'static str) -> EventError {
    let stmt = if matches!(sig, CtrlSig::Next) {
        "next"
    } else {
        "nextfile"
    };
    EventError::MisplacedCtrlSig { stmt, rule }
}

enum ReadSource<'a> {
    Stdin(StdinLock<'a>),
    File(File),
    None,
}

impl Read for ReadSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Stdin(f) => f.read(buf),
            Self::None => Ok(0),
        }
    }
}
