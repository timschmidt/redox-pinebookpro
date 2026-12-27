// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Built-in function implementations for the VM.
//!
//! Call sites lower to [`crate::ir::Instruction::IntrinsicCall`]; the VM passes
//! argument registers as a slice via [`Registers::get_range`](crate::vm::Registers)
//! and dispatches through [`Interpreter::call_builtin`]. Arity overloading
//! (e.g. `length`, `substr`, `and`) is handled per function.
//!
//! Behavior follows the [gawk built-in function](https://www.gnu.org/software/gawk/manual/html_node/Built_002din.html)
//! documentation. Non-trivial builtins are stubbed with `todo!` until implemented.

use minrx::{MatchError, RegexError};
use parser::{AriadneSpan, BuiltinFunction};
use std::{borrow::Cow, vec::Vec as StdVec};

use crate::vm::time;

use crate::{
    InterpreterError,
    vm::{
        Interpreter, format,
        regex::{self, Which},
        symbols::Record,
        types::{Value, str_to_num},
    },
};

use rc_vec::RcVec as Vec;

/// Bit width used by gawk bitwise ops on ordinary (non-MPFR) numbers.
const BIT_MASK: u64 = (1u64 << 53) - 1;

#[derive(Debug)]
pub(crate) enum BuiltinError {
    /// Wrong number of arguments; `expected` is the arity bound shown to the user.
    Arity { expected: u8, given: u8 },
    /// A negative number was passed to a bitwise function.
    NegativeOperand(f64),
    /// A format string wanted more arguments than given.
    FormatArgs,
    /// A regex failed to compile or run.
    Regex(RegexError),
    /// A scalar was passed where an array is needed.
    NotAnArray,
    /// A feature this awk does not have.
    Unsupported(String),
    /// Writing to a file or command failed.
    Io(std::io::Error),
}

impl From<RegexError> for BuiltinError {
    fn from(e: RegexError) -> Self {
        Self::Regex(e)
    }
}

impl From<MatchError> for BuiltinError {
    fn from(e: MatchError) -> Self {
        Self::Regex(e.into())
    }
}

impl BuiltinError {
    pub(crate) fn into_interpreter_error(self, span: AriadneSpan) -> InterpreterError {
        match self {
            Self::Arity { expected, given } => {
                InterpreterError::ArityMismatch(span, expected, given)
            }
            Self::NegativeOperand(n) => {
                InterpreterError::NegativeBitwiseOperand(span, n.to_string())
            }
            Self::FormatArgs => InterpreterError::FormatArgs(span),
            Self::Regex(e) => InterpreterError::Regex(span, e),
            Self::NotAnArray => InterpreterError::ArrayUseOfScalar(span),
            Self::Io(e) => InterpreterError::Io(span, e),
            Self::Unsupported(what) => InterpreterError::Unsupported(span, what),
        }
    }
}

impl<'a> Interpreter<'a> {
    /// Dispatch a built-in function over `args`.
    ///
    /// Kept on [`Interpreter`] so future builtins can use `ExecMode`, I/O, and
    /// other VM state without reshaping the call site. Currently `&self` is
    /// enough; switch to `&mut self` (and copy/own args at the call site) when
    /// a builtin needs to mutate the VM.
    pub(crate) fn call_builtin(
        &self,
        fun: BuiltinFunction,
        args: &[Value<'a>],
    ) -> Result<Value<'a>, BuiltinError> {
        match fun {
            BuiltinFunction::Int => Ok(Value::new_num(
                require_args(args, 1, 1)?[0].to_num().trunc(),
            )),
            BuiltinFunction::Sqrt => {
                Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().sqrt()))
            }
            BuiltinFunction::Exp => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().exp())),
            BuiltinFunction::Log => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().ln())),
            BuiltinFunction::Sin => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().sin())),
            BuiltinFunction::Cos => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().cos())),
            BuiltinFunction::Atan2 => {
                let args = require_args(args, 2, 2)?;
                Ok(Value::new_num(args[0].to_num().atan2(args[1].to_num())))
            }
            BuiltinFunction::Length => self.builtin_length(args),
            BuiltinFunction::Index => index(args),
            BuiltinFunction::Substr => substr(args),
            BuiltinFunction::Toupper => Ok(map_string(require_args(args, 1, 1)?, |b| {
                b.to_ascii_uppercase()
            })),
            BuiltinFunction::Tolower => Ok(map_string(require_args(args, 1, 1)?, |b| {
                b.to_ascii_lowercase()
            })),
            BuiltinFunction::And => bitwise_variadic(args, |a, b| a & b),
            BuiltinFunction::Or => bitwise_variadic(args, |a, b| a | b),
            BuiltinFunction::Xor => bitwise_variadic(args, |a, b| a ^ b),
            BuiltinFunction::Compl => {
                let n = to_bits(&require_args(args, 1, 1)?[0])?;
                Ok(Value::new_num((BIT_MASK ^ n) as f64))
            }
            BuiltinFunction::Lshift => shift(args, true),
            BuiltinFunction::Rshift => shift(args, false),
            BuiltinFunction::Strtonum => {
                Ok(Value::new_num(strtonum(&require_args(args, 1, 1)?[0])))
            }
            BuiltinFunction::Typeof => Ok(require_args(args, 1, 1)?[0].type_of()),
            BuiltinFunction::Isarray => {
                let v = &require_args(args, 1, 1)?[0];
                Ok(Value::new_int(v.is_array() as i32))
            }
            BuiltinFunction::Sprintf => {
                let args = require_args(args, 1, u8::MAX)?;
                let mut out = std::vec::Vec::new();
                format::sprintf(&args[0].to_bytes(), &args[1..], &mut out)
                    .map_err(|_| BuiltinError::FormatArgs)?;
                Ok(Value::new_string(out.as_slice().into()))
            }
            BuiltinFunction::Split => self.builtin_split(require_args(args, 2, 4)?),
            BuiltinFunction::Gensub => self.builtin_gensub(require_args(args, 3, 4)?),
            // Placeholders — call glue and dispatch exist; bodies come later.
            // These change interpreter state: see `call_builtin_mut`.
            BuiltinFunction::Sub | BuiltinFunction::Gsub | BuiltinFunction::Match => {
                unreachable!("built-in {fun} goes through call_builtin_mut")
            }
            BuiltinFunction::Close
            | BuiltinFunction::Fflush
            | BuiltinFunction::System
            | BuiltinFunction::Rand
            | BuiltinFunction::Srand => {
                unreachable!("built-in {fun} goes through call_builtin_mut")
            }
            BuiltinFunction::Patsplit => self.builtin_patsplit(require_args(args, 2, 4)?),
            BuiltinFunction::Systime => {
                require_arity(args, 0)?;
                Ok(Value::new_num(time::systime() as f64))
            }
            BuiltinFunction::Mktime => {
                let args = require_args(args, 1, 2)?;
                let utc = args.get(1).is_some_and(Value::to_bool);
                Ok(Value::new_num(time::mktime(&args[0].to_bytes(), utc) as f64))
            }
            BuiltinFunction::Strftime => {
                let args = require_args(args, 0, 3)?;
                let format = args
                    .first()
                    .map_or(Cow::Borrowed(time::DEFAULT_FORMAT), |f| f.to_bytes());
                let when = args
                    .get(1)
                    .map_or_else(time::systime, |t| t.to_num() as i64);
                let utc = args.get(2).is_some_and(Value::to_bool);
                let out = time::strftime(&format, when, utc);
                Ok(Value::new_string(out.as_slice().into()))
            }
            BuiltinFunction::Asort => self.builtin_asort(require_args(args, 1, 3)?, false),
            BuiltinFunction::Asorti => self.builtin_asort(require_args(args, 1, 3)?, true),
        }
    }

    /// Built-ins that change interpreter state (`$0`, `RSTART`, ...).
    pub(crate) fn call_builtin_mut(
        &mut self,
        fun: BuiltinFunction,
        args: &[Value<'a>],
    ) -> Result<Value<'a>, BuiltinError> {
        match fun {
            BuiltinFunction::Sub | BuiltinFunction::Gsub => {
                let args = require_args(args, 2, 3)?;
                let global = matches!(fun, BuiltinFunction::Gsub);
                if let Some(target) = args.get(2) {
                    // Not a place: gawk changes a temporary copy.
                    let (_, n) = self.substitute(global, &args[..2], &target.to_bytes())?;
                    return Ok(Value::new_int(n as i32));
                }
                let record = self.record.raw().to_vec();
                let (out, n) = self.substitute(global, args, &record)?;
                if n > 0 {
                    self.record.write_field(
                        Value::new_string(out.as_slice().into()),
                        0,
                        &mut self.symbols,
                        self.mode,
                    )?;
                }
                Ok(Value::new_int(n as i32))
            }
            BuiltinFunction::Match => self.builtin_match(require_args(args, 2, 3)?),
            BuiltinFunction::Close => {
                let args = require_args(args, 1, 2)?;
                let name = args[0].to_bytes();
                let res = match args.get(1).map(|how| how.to_bytes().to_ascii_lowercase()) {
                    None => self.io.close(&name),
                    Some(how) if how == b"to" => self.io.close_end(&name, true),
                    Some(how) if how == b"from" => self.io.close_end(&name, false),
                    Some(_) => None,
                };
                let status = match res {
                    None => -1,
                    Some(Ok(status)) => status,
                    Some(Err(e)) => {
                        self.set_errno(&e);
                        -1
                    }
                };
                Ok(Value::new_int(status))
            }
            BuiltinFunction::Fflush => {
                let args = require_args(args, 0, 1)?;
                let res = match args.first().map(|a| a.to_bytes()) {
                    // The driver's streams were handed out before the call.
                    None => Some(self.io.flush_own()),
                    Some(name) if name.is_empty() => Some(self.io.flush_own()),
                    Some(name) => match crate::io::FilePath::from(&*name) {
                        crate::io::FilePath::Stdout | crate::io::FilePath::Stderr => Some(Ok(())),
                        _ => self.io.flush_named(&name),
                    },
                };
                Ok(Value::new_int(match res {
                    None => -1,
                    Some(Ok(())) => 0,
                    Some(Err(e)) => {
                        self.set_errno(&e);
                        -1
                    }
                }))
            }
            BuiltinFunction::Rand => {
                require_arity(args, 0)?;
                Ok(Value::new_num(self.next_rand()))
            }
            BuiltinFunction::Srand => {
                let args = require_args(args, 0, 1)?;
                let seed = match args.first() {
                    Some(seed) => {
                        let n = seed.to_num();
                        if n.is_finite() { n.trunc() as i64 } else { 0 }
                    }
                    None => time::systime(),
                };
                let previous = std::mem::replace(&mut self.rand_seed, seed);
                self.rand_state = rand_state_for(seed);
                Ok(Value::new_num(previous as f64))
            }
            BuiltinFunction::System => {
                let args = require_args(args, 1, 1)?;
                self.io.flush_own().map_err(BuiltinError::Io)?;
                let status = match crate::vm::io::shell(&args[0].to_bytes()).status() {
                    Ok(status) => crate::vm::io::exit_status(status),
                    Err(e) => {
                        self.set_errno(&e);
                        -1
                    }
                };
                Ok(Value::new_int(status))
            }
            _ => self.call_builtin(fun, args),
        }
    }

    /// `rand()`: uniform in [0, 1).
    fn next_rand(&mut self) -> f64 {
        // SplitMix64.
        self.rand_state = self.rand_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rand_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }

    /// `patsplit(s, a [, fieldpat [, seps]])`: the fields are the matches of
    /// `fieldpat` (default `FPAT`); `seps[i]` is the text after field `i`,
    /// `seps[0]` the text before the first.
    fn builtin_patsplit(&self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        let s = args[0].to_bytes();
        let pattern = args.get(2).unwrap_or(&self.symbols.fpat);
        let found = pattern.with_regex(self.mode, |re| regex::find_all(re, &s))??;
        let mut arr = args[1].clone();
        arr.reset_array().ok_or(BuiltinError::NotAnArray)?;
        for (i, r) in found.iter().enumerate() {
            arr.array_insert(
                (i + 1).to_string().into_bytes(),
                Value::new_input_string(s[r.clone()].into()),
            );
        }
        if let Some(seps) = args.get(3) {
            let mut seps = seps.clone();
            seps.reset_array().ok_or(BuiltinError::NotAnArray)?;
            let mut prev = 0;
            for (i, r) in found.iter().enumerate() {
                seps.array_insert(
                    i.to_string().into_bytes(),
                    Value::new_string(s[prev..r.start].into()),
                );
                prev = r.end;
            }
            seps.array_insert(
                found.len().to_string().into_bytes(),
                Value::new_string(s[prev..].into()),
            );
        }
        Ok(Value::new_int(found.len() as i32))
    }

    /// `asort(src [, dest [, how]])` and `asorti`: sort the values (or the
    /// indices) of `src` into `dest[1..n]` (`src` itself without `dest`).
    fn builtin_asort(&self, args: &[Value<'a>], indices: bool) -> Result<Value<'a>, BuiltinError> {
        let how = match args.get(2) {
            Some(how) => how.to_bytes().into_owned(),
            None if indices => b"@ind_str_asc".to_vec(),
            None => b"@val_type_asc".to_vec(),
        };
        let order = SortOrder::parse(&how).ok_or_else(|| {
            BuiltinError::Unsupported(format!(
                "sort comparison function `{}' is not defined",
                String::from_utf8_lossy(&how)
            ))
        })?;
        let mut src = args[0].clone();
        let mut keys = src.array_keys().ok_or(BuiltinError::NotAnArray)?;
        let n = src.array_len().ok_or(BuiltinError::NotAnArray)?;
        let mut pairs = Vec::with_capacity(n);
        for i in 0..n {
            let key = keys.key_at(i).expect("in range");
            let val = src
                .get_array_elem(&key.to_bytes())
                .unwrap_or_else(|| Value::new_str(b""));
            pairs.push((key, val));
        }
        let _ = &mut keys;
        pairs.sort_by(|a, b| order.compare(a, b));
        let mut dest = args.get(1).unwrap_or(&args[0]).clone();
        dest.reset_array().ok_or(BuiltinError::NotAnArray)?;
        for (i, (key, val)) in pairs.into_iter().enumerate() {
            let out = if indices {
                Value::new_string(key.to_bytes().as_ref().into())
            } else {
                val
            };
            dest.array_insert((i + 1).to_string().into_bytes(), out);
        }
        Ok(Value::new_int(n as i32))
    }

    /// `sub`/`gsub` of `args` (regex, replacement) on `target`.
    pub(crate) fn substitute(
        &self,
        global: bool,
        args: &[Value<'a>],
        target: &[u8],
    ) -> Result<(StdVec<u8>, usize), BuiltinError> {
        let repl = args[1].to_bytes();
        let which = if global { Which::All } else { Which::Nth(1) };
        Ok(args[0].with_regex(self.mode, |re| {
            regex::substitute(re, target, &repl, which, false)
        })??)
    }

    fn builtin_gensub(&self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        let how = &args[2];
        let which = match how.to_bytes().first() {
            Some(b'g' | b'G') if !how.is_numeric() => Which::All,
            _ => Which::Nth(how.to_num().max(1.0) as usize),
        };
        let target = match args.get(3) {
            Some(t) => t.to_bytes().into_owned(),
            None => self.record.raw().to_vec(),
        };
        let repl = args[1].to_bytes();
        let (out, _) = args[0].with_regex(self.mode, |re| {
            regex::substitute(re, &target, &repl, which, true)
        })??;
        Ok(Value::new_string(out.as_slice().into()))
    }

    fn builtin_match(&mut self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        let hay = args[0].to_bytes();
        let caps = args[1].with_regex(self.mode, |re| regex::captures_at(re, &hay, 0))??;
        let (start, len) = match caps.as_ref().and_then(|c| c[0].clone()) {
            Some(m) => (m.start as i32 + 1, m.len() as i32),
            None => (0, -1),
        };
        self.symbols.rstart = Value::new_int(start);
        self.symbols.rlength = Value::new_int(len);
        if let Some(arr) = args.get(2) {
            let mut arr = arr.clone();
            arr.reset_array().ok_or(BuiltinError::NotAnArray)?;
            let subsep = self.symbols.subsep.to_bytes().into_owned();
            for (i, group) in caps.iter().flatten().enumerate() {
                let Some(r) = group else { continue };
                let key = i.to_string().into_bytes();
                let sub_key = |what: &[u8]| [key.as_slice(), &subsep, what].concat();
                arr.array_insert(sub_key(b"start"), Value::new_int(r.start as i32 + 1));
                arr.array_insert(sub_key(b"length"), Value::new_int(r.len() as i32));
                arr.array_insert(key, Value::new_input_string(hay[r.clone()].into()));
            }
        }
        Ok(Value::new_int(start))
    }

    fn builtin_split(&self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        let s = args[0].to_bytes();
        let fs = args.get(2).unwrap_or(&self.symbols.fs);
        let (fields, blanks) = Record::split_string(&s, fs, self.mode)?;
        let mut arr = args[1].clone();
        arr.reset_array().ok_or(BuiltinError::NotAnArray)?;
        for (i, r) in fields.iter().enumerate() {
            let key = (i + 1).to_string().into_bytes();
            arr.array_insert(key, Value::new_input_string(s[r.clone()].into()));
        }
        if let Some(seps) = args.get(3) {
            let mut seps = seps.clone();
            seps.reset_array().ok_or(BuiltinError::NotAnArray)?;
            let mut put = |i: usize, r: std::ops::Range<usize>| {
                if !r.is_empty() {
                    seps.array_insert(i.to_string().into_bytes(), Value::new_string(s[r].into()));
                }
            };
            for (i, w) in fields.windows(2).enumerate() {
                put(i + 1, w[0].end..w[1].start);
            }
            if blanks && let (Some(first), Some(last)) = (fields.first(), fields.last()) {
                put(0, 0..first.start);
                put(fields.len(), last.end..s.len());
            }
        }
        Ok(Value::new_int(fields.len() as i32))
    }

    fn builtin_length(&self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        match args {
            [] => {
                // `length()` — length of `$0`. Unassigned/`$0` before input → 0.
                Ok(Value::new_num(
                    value_length(&Value::new_str(self.record.raw())) as f64,
                ))
            }
            [v] => Ok(Value::new_num(value_length(v) as f64)),
            _ => Err(BuiltinError::Arity { expected: 1, given: args.len() as u8 }),
        }
    }
}

pub(crate) fn require_arity(args: &[Value], n: u8) -> Result<(), BuiltinError> {
    match require_args(args, n, n) {
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    }
}

const fn require_args<'a, 'b>(
    args: &'b [Value<'a>],
    min: u8,
    max: u8,
) -> Result<&'b [Value<'a>], BuiltinError> {
    let given = args.len() as u8;
    if given < min || given > max {
        let expected = if given > max { max } else { min };
        return Err(BuiltinError::Arity { expected, given });
    }
    Ok(args)
}

fn value_length(v: &Value) -> usize {
    if let Some(len) = v.array_len() {
        len
    } else {
        let mut buf = Vec::new();
        v.write_string(&mut buf);
        buf.len()
    }
}

fn index<'a>(args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 2)?;
    let hay = value_bytes(&args[0]);
    let needle = value_bytes(&args[1]);
    if needle.is_empty() {
        return Ok(Value::new_num(1.));
    }
    let pos = hay
        .windows(needle.len())
        .position(|w| w == needle.as_slice())
        .map_or(0, |i| i + 1);
    Ok(Value::new_num(pos as f64))
}

fn substr<'a>(args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 3)?;
    let s = value_bytes(&args[0]);
    let start = args[1].to_int();
    // gawk/POSIX: start < 1 is treated as 1.
    let start_idx = if start <= 0 {
        0
    } else {
        (start as usize).saturating_sub(1)
    };
    if start_idx >= s.len() {
        return Ok(Value::new_str(b""));
    }
    let end = if let Some(n) = args.get(2) {
        let n = n.to_int();
        if n <= 0 {
            start_idx
        } else {
            (start_idx + n as usize).min(s.len())
        }
    } else {
        s.len()
    };
    Ok(Value::new_string(s[start_idx..end].into()))
}

fn map_string<'a>(args: &[Value<'a>], map: impl Fn(u8) -> u8) -> Value<'a> {
    let mut buf = value_bytes(&args[0]);
    for b in &mut buf {
        *b = map(*b);
    }
    Value::new_string(buf)
}

fn bitwise_variadic<'a>(
    args: &[Value<'a>],
    op: impl Fn(u64, u64) -> u64,
) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, u8::MAX)?;
    let mut acc = to_bits(&args[0])?;
    for arg in &args[1..] {
        acc = op(acc, to_bits(arg)?) & BIT_MASK;
    }
    Ok(Value::new_num(acc as f64))
}

fn shift<'a>(args: &[Value<'a>], left: bool) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 2)?;
    let n = to_bits(&args[0])?;
    let count = args[1].to_num();
    if count < 0. {
        return Err(BuiltinError::NegativeOperand(count.trunc()));
    }
    let shift = args[1].to_int() as u32;
    let result = if shift >= 64 {
        0
    } else if left {
        (n << shift) & BIT_MASK
    } else {
        n >> shift
    };
    Ok(Value::new_num(result as f64))
}

fn to_bits(v: &Value) -> Result<u64, BuiltinError> {
    let n = v.to_num();
    if n < 0. {
        return Err(BuiltinError::NegativeOperand(n.trunc()));
    }
    if !n.is_finite() {
        return Ok(0);
    }
    Ok((n.trunc() as u64) & BIT_MASK)
}

fn strtonum(v: &Value) -> f64 {
    let bytes = value_bytes(v);
    // As in gawk, a hex or octal prefix only counts at the very start; an 8,
    // 9, `.` or exponent after the leading 0 makes it a decimal number.
    match bytes.as_slice() {
        [b'0', b'x' | b'X', rest @ ..] => rest
            .iter()
            .map_while(|&b| char::from(b).to_digit(16))
            .fold(0., |n, d| n * 16. + f64::from(d)),
        [b'0', rest @ ..] => {
            let octal = rest
                .iter()
                .take_while(|b| (b'0'..=b'7').contains(*b))
                .count();
            match rest.get(octal) {
                Some(b'8' | b'9' | b'.' | b'e' | b'E') => str_to_num(&bytes),
                _ => rest[..octal]
                    .iter()
                    .fold(0., |n, &d| n * 8. + f64::from(d - b'0')),
            }
        }
        _ => str_to_num(&bytes),
    }
}

fn value_bytes(v: &Value) -> Vec<u8> {
    let mut buf = Vec::with_capacity(v.string_size_hint());
    v.write_string(&mut buf);
    buf
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use bumpalo::Bump;
    use parser::{MetadataStore, Span};

    use super::*;
    use crate::{ExecMode, ir::lower::CodeGen, vm::types::Value};

    fn with_intrp(f: impl FnOnce(&mut Interpreter)) {
        let arena = Bump::new();
        let cg = CodeGen::new(&arena);
        let mut intrp = Interpreter::new(ExecMode::Uu, cg, MetadataStore::new());
        f(&mut intrp);
    }

    #[test]
    fn int_truncates_toward_zero() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(3.7)])
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(-3.7)])
                    .unwrap()
                    .to_num(),
                -3.
            );
            // Values beyond the i32 range, and NaN, are kept as they are.
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(3e9 + 0.5)])
                    .unwrap()
                    .to_num(),
                3e9
            );
            assert!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(f64::NAN)])
                    .unwrap()
                    .to_num()
                    .is_nan()
            );
        });
    }

    #[test]
    fn length_of_string_and_empty_record() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Length,
                        &[Value::new_string(b"abc".as_slice().into())]
                    )
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Length, &[])
                    .unwrap()
                    .to_num(),
                0.
            );
        });
    }

    #[test]
    fn index_and_substr() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Index,
                        &[
                            Value::new_string(b"foobar".as_slice().into()),
                            Value::new_string(b"bar".as_slice().into())
                        ],
                    )
                    .unwrap()
                    .to_num(),
                4.
            );
            let s = intrp
                .call_builtin(
                    BuiltinFunction::Substr,
                    &[
                        Value::new_string(b"abcdef".as_slice().into()),
                        Value::new_int(2),
                        Value::new_int(3),
                    ],
                )
                .unwrap();
            let mut buf = Vec::new();
            s.write_string(&mut buf);
            assert_eq!(buf, b"bcd");
        });
    }

    #[test]
    fn bitwise_and_or_xor_compl() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::And,
                        &[Value::new_int(7), Value::new_int(3)]
                    )
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Or,
                        &[Value::new_int(1), Value::new_int(2), Value::new_int(4)],
                    )
                    .unwrap()
                    .to_num(),
                7.
            );
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Xor,
                        &[Value::new_int(7), Value::new_int(3)]
                    )
                    .unwrap()
                    .to_num(),
                4.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Compl, &[Value::new_int(0)])
                    .unwrap()
                    .to_num(),
                BIT_MASK as f64
            );
        });
    }

    #[test]
    fn arity_mismatch_is_reported() {
        with_intrp(|intrp| {
            let err = intrp
                .call_builtin(BuiltinFunction::And, &[Value::new_int(1)])
                .unwrap_err();
            assert!(matches!(err, BuiltinError::Arity { expected: 2, given: 1 }));
        });
    }

    #[test]
    fn builtin_error_converts_with_span() {
        let err = BuiltinError::Arity { expected: 2, given: 1 };
        let span = AriadneSpan(parser::FileCache::Cli(0), Span::new(0, 1));
        assert!(matches!(
            err.into_interpreter_error(span),
            InterpreterError::ArityMismatch(_, 2, 1)
        ));
    }

    #[test]
    fn negative_shift_is_fatal() {
        with_intrp(|intrp| {
            let err = intrp.call_builtin(
                BuiltinFunction::Lshift,
                &[Value::new_int(1), Value::new_int(-1)],
            );
            assert!(
                err.is_err(),
                "expected fatal for negative shift, got {err:?}"
            );
        });
    }

    #[test]
    fn negative_bitwise_operand_is_fatal() {
        with_intrp(|intrp| {
            let err = intrp.call_builtin(
                BuiltinFunction::And,
                &[Value::new_int(-1), Value::new_int(1)],
            );
            assert!(
                err.is_err(),
                "expected fatal for negative bitwise operand, got {err:?}"
            );
        });
    }
}

/// The `rand` state for `srand(seed)`.
pub(crate) const fn rand_state_for(seed: i64) -> u64 {
    (seed as u64) ^ 0x5851_f42d_4c95_7f2d
}

/// A predefined `asort`/`asorti` ordering (`@ind_str_asc` and the like).
pub(crate) struct SortOrder {
    by_index: bool,
    kind: SortKind,
    descending: bool,
}

#[derive(Clone, Copy)]
enum SortKind {
    Str,
    Num,
    Type,
}

impl SortOrder {
    pub(crate) fn parse(how: &[u8]) -> Option<Self> {
        let how = std::str::from_utf8(how).ok()?;
        let mut parts = how.strip_prefix('@')?.split('_');
        let by_index = match parts.next()? {
            "ind" => true,
            "val" => false,
            _ => return None,
        };
        let kind = match parts.next()? {
            "str" => SortKind::Str,
            "num" => SortKind::Num,
            "type" => SortKind::Type,
            _ => return None,
        };
        let descending = match parts.next()? {
            "asc" => false,
            "desc" => true,
            _ => return None,
        };
        parts
            .next()
            .is_none()
            .then_some(Self { by_index, kind, descending })
    }

    pub(crate) fn compare<'v>(
        &self,
        a: &(Value<'v>, Value<'v>),
        b: &(Value<'v>, Value<'v>),
    ) -> std::cmp::Ordering {
        let (x, y) = if self.by_index {
            (&a.0, &b.0)
        } else {
            (&a.1, &b.1)
        };
        let by_str = || x.to_bytes().cmp(&y.to_bytes());
        let by_num = || x.to_num().total_cmp(&y.to_num());
        // Numbers, then strings, then arrays.
        let rank = |v: &Value| match (v.is_array(), v.is_numeric()) {
            (true, _) => 2,
            (false, true) => 0,
            (false, false) => 1,
        };
        let ord = match self.kind {
            SortKind::Str => by_str(),
            SortKind::Num => by_num().then_with(by_str),
            SortKind::Type => rank(x).cmp(&rank(y)).then_with(|| match rank(x) {
                0 => by_num().then_with(by_str),
                1 => by_str(),
                _ => std::cmp::Ordering::Equal,
            }),
        };
        // Equal values are ordered by their index strings.
        let ord = if self.by_index {
            ord
        } else {
            ord.then_with(|| a.0.to_bytes().cmp(&b.0.to_bytes()))
        };
        if self.descending { ord.reverse() } else { ord }
    }
}
