//! The engine behind `regcomp()` and `regexec()`: POSIX basic and extended
//! regular expressions over UTF-8 text.
//!
//! Kept free of relibc internals (case mapping and character classes come in
//! through [`Env`]) so that it can be tested on its own.
//!
//! The pattern is parsed into a syntax tree and compiled into a Thompson NFA.
//! `exec` finds the leftmost-longest match by simulating the NFA over the
//! decoded string, in O(n·m) time for an n-character string and m NFA states.
//! Subexpressions are then recovered by splitting the match along the tree,
//! top-down: each split point is found by a forward simulation of the left
//! piece intersected with a backward simulation of the rest, which keeps that
//! polynomial too (O(n·m) per tree node on the path, more for repeated
//! subexpressions, at worst O(n²·m)).
//!
//! Back-references are not regular, so patterns that use them are matched by
//! a backtracking search over the tree instead, which can be exponential.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec,
    vec::Vec,
};

/// Character services from the C library.
#[derive(Clone, Copy)]
pub struct Env {
    pub lower: fn(u32) -> u32,
    pub upper: fn(u32) -> u32,
    /// Looks up a character class by name (`wctype()`); `None` if unknown.
    pub class: fn(&[u8]) -> Option<usize>,
    /// Whether the character is in the class (`iswctype()`).
    pub in_class: fn(u32, usize) -> bool,
}

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub extended: bool,
    pub icase: bool,
    pub newline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Collate,
    CType,
    Escape,
    SubReg,
    Brack,
    Paren,
    Brace,
    BadBr,
    Range,
    Space,
    BadRpt,
}

/// The largest repetition count accepted in an interval.
const DUP_MAX: u32 = 0x7fff;
const MAX_DEPTH: usize = 128;
const MAX_STATES: usize = 1 << 18;

/// A decoded character: a code point, or `INVALID | byte` for a byte that
/// is not part of valid UTF-8.
type Unit = u32;
const INVALID: Unit = 0x8000_0000;
const NL: Unit = b'\n' as Unit;
const NONE: usize = usize::MAX;

/// The unit at the start of `b` (not empty) and its length in bytes.
fn decode(b: &[u8]) -> (Unit, usize) {
    let lead = b[0];
    let (len, min, init) = match lead {
        0x00..=0x7f => return (Unit::from(lead), 1),
        0xc2..=0xdf => (2, 0x80, Unit::from(lead & 0x1f)),
        0xe0..=0xef => (3, 0x800, Unit::from(lead & 0x0f)),
        0xf0..=0xf4 => (4, 0x1_0000, Unit::from(lead & 0x07)),
        _ => return (INVALID | Unit::from(lead), 1),
    };
    let mut c = init;
    for i in 1..len {
        match b.get(i) {
            Some(&cont) if cont & 0xc0 == 0x80 => c = (c << 6) | Unit::from(cont & 0x3f),
            _ => return (INVALID | Unit::from(lead), 1),
        }
    }
    if c < min || c > 0x10_ffff || (0xd800..=0xdfff).contains(&c) {
        return (INVALID | Unit::from(lead), 1);
    }
    (c, len)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Assert {
    Bol,
    Eol,
    WordBoundary,
    NotWordBoundary,
    WordStart,
    WordEnd,
    BufStart,
    BufEnd,
}

/// Something that matches one character.
#[derive(Clone, Copy)]
enum Atom {
    /// A unit, with its lower and upper case forms under `REG_ICASE`.
    Lit(Unit, Unit, Unit),
    Any,
    Set(u32),
}

/// A bracket expression (or `\w`, `\s` and their complements).
struct Set {
    neg: bool,
    /// The answer for each ASCII character, with case and newline rules applied.
    ascii: [u64; 2],
    chars: Vec<Unit>,
    ranges: Vec<(Unit, Unit)>,
    classes: Vec<usize>,
}

impl Set {
    fn hit(&self, env: &Env, c: Unit) -> bool {
        self.chars.binary_search(&c).is_ok()
            || self.ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi)
            || self.classes.iter().any(|&k| (env.in_class)(c, k))
    }

    fn finish(&mut self, env: &Env, flags: Flags) {
        self.chars.sort_unstable();
        self.chars.dedup();
        for c in 0..128 {
            let mut h = self.hit(env, c);
            if flags.icase && !h {
                h = self.hit(env, (env.lower)(c)) || self.hit(env, (env.upper)(c));
            }
            if h != self.neg && !(self.neg && flags.newline && c == NL) {
                self.ascii[(c / 64) as usize] |= 1 << (c % 64);
            }
        }
    }
}

enum Node {
    Empty,
    Atom(Atom),
    Assert(Assert),
    Backref(usize),
    Cat(Vec<usize>),
    Alt(Vec<usize>),
    /// Subexpression number, contents, and how many subexpressions it contains.
    Group(usize, usize, usize),
    /// Contents, minimum and maximum (`u32::MAX`: unbounded) count.
    Repeat(usize, u32, u32),
}

#[derive(Clone, Copy)]
enum State {
    Atom(Atom, u32),
    Assert(Assert, u32),
    Split(u32, u32),
    Eps(u32),
    Match,
}

/// Where a node's (first) copy landed in the NFA: its entry state, the range
/// of states it occupies, and states of interest inside it (see `compile`).
#[derive(Clone, Default)]
struct Frag {
    start: u32,
    lo: u32,
    hi: u32,
    marks: Vec<u32>,
}

pub struct Regex {
    pub nsub: usize,
    flags: Flags,
    env: Env,
    word: Option<usize>,
    nodes: Vec<Node>,
    sets: Vec<Set>,
    root: usize,
    has_group: Vec<bool>,
    backrefs: bool,
    /// Whether every match must start at the beginning of the string.
    anchored: bool,
    states: Vec<State>,
    frags: Vec<Frag>,
    /// Predecessors of each state (CSR layout).
    pred_idx: Vec<u32>,
    preds: Vec<u32>,
    /// Characters that can start a match: an ASCII bitmap and whether any
    /// non-ASCII character can. `None` if it is not that simple.
    first: Option<([u64; 2], bool)>,
}

// ---------------------------------------------------------------- parsing

struct Parser<'a> {
    p: &'a [u8],
    i: usize,
    flags: Flags,
    env: &'a Env,
    nodes: Vec<Node>,
    sets: Vec<Set>,
    ngroups: usize,
    closed: Vec<bool>,
    backrefs: bool,
    depth: usize,
}

enum Elem {
    Char(Unit),
    Equiv(Unit),
    Class(usize),
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.p.get(self.i).copied()
    }

    fn at(&self, s: &[u8]) -> bool {
        self.p[self.i..].starts_with(s)
    }

    fn push(&mut self, n: Node) -> usize {
        self.nodes.push(n);
        self.nodes.len() - 1
    }

    fn lit(&mut self, c: Unit) -> usize {
        let (lc, uc) = if self.flags.icase && c < INVALID {
            ((self.env.lower)(c), (self.env.upper)(c))
        } else {
            (c, c)
        };
        self.push(Node::Atom(Atom::Lit(c, lc, uc)))
    }

    /// A literal character starting at the current position.
    fn char_lit(&mut self) -> usize {
        let (c, len) = decode(&self.p[self.i..]);
        self.i += len;
        self.lit(c)
    }

    fn enter(&mut self) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Error::Space);
        }
        Ok(())
    }

    fn cat(&mut self, mut items: Vec<usize>) -> usize {
        match items.len() {
            0 => self.push(Node::Empty),
            1 => items.pop().unwrap(),
            _ => self.push(Node::Cat(items)),
        }
    }

    /// Alternatives up to the end of the pattern or of the subexpression.
    fn alt(&mut self, in_group: bool) -> Result<usize, Error> {
        self.enter()?;
        let mut v = vec![self.branch(in_group)?];
        loop {
            if self.flags.extended && self.peek() == Some(b'|') {
                self.i += 1;
            } else if !self.flags.extended && self.at(b"\\|") {
                self.i += 2;
            } else {
                break;
            }
            v.push(self.branch(in_group)?);
        }
        self.depth -= 1;
        Ok(if v.len() == 1 {
            v[0]
        } else {
            self.push(Node::Alt(v))
        })
    }

    fn branch(&mut self, in_group: bool) -> Result<usize, Error> {
        if self.flags.extended {
            self.branch_ere(in_group)
        } else {
            self.branch_bre(in_group)
        }
    }

    fn branch_ere(&mut self, in_group: bool) -> Result<usize, Error> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'|') => break,
                Some(b')') if in_group => break,
                _ => {}
            }
            let atom = self.atom_ere()?;
            let piece = self.dupls(atom)?;
            items.push(piece);
        }
        Ok(self.cat(items))
    }

    fn atom_ere(&mut self) -> Result<usize, Error> {
        let c = self.peek().unwrap();
        match c {
            b'(' => {
                self.i += 1;
                self.group(b")")
            }
            b'*' | b'+' | b'?' => Err(Error::BadRpt),
            b'{' => {
                // An interval with nothing to repeat; otherwise a literal.
                let save = self.i;
                self.i += 1;
                if self.interval().is_ok() {
                    return Err(Error::BadRpt);
                }
                self.i = save + 1;
                Ok(self.lit(Unit::from(b'{')))
            }
            b'^' => {
                self.i += 1;
                Ok(self.push(Node::Assert(Assert::Bol)))
            }
            b'$' => {
                self.i += 1;
                Ok(self.push(Node::Assert(Assert::Eol)))
            }
            b'.' => {
                self.i += 1;
                Ok(self.push(Node::Atom(Atom::Any)))
            }
            b'[' => self.bracket(),
            b'\\' => self.escape(),
            _ => Ok(self.char_lit()),
        }
    }

    fn branch_bre(&mut self, in_group: bool) -> Result<usize, Error> {
        let mut items = Vec::new();
        if self.peek() == Some(b'^') {
            self.i += 1;
            items.push(self.push(Node::Assert(Assert::Bol)));
        }
        let mut first = true;
        loop {
            if self.i == self.p.len() || self.at(b"\\|") {
                break;
            }
            if self.at(b"\\)") {
                if in_group {
                    break;
                }
                return Err(Error::Paren);
            }
            if self.peek() == Some(b'$') {
                let rest = &self.p[self.i + 1..];
                if rest.is_empty()
                    || rest.starts_with(b"\\|")
                    || (in_group && rest.starts_with(b"\\)"))
                {
                    self.i += 1;
                    items.push(self.push(Node::Assert(Assert::Eol)));
                    continue;
                }
            }
            let atom = if first && self.peek() == Some(b'*') {
                self.i += 1;
                self.lit(Unit::from(b'*'))
            } else {
                self.atom_bre()?
            };
            first = false;
            let piece = self.dupls(atom)?;
            items.push(piece);
        }
        Ok(self.cat(items))
    }

    fn atom_bre(&mut self) -> Result<usize, Error> {
        match self.peek().unwrap() {
            b'\\' => match self.p.get(self.i + 1) {
                Some(b'(') => {
                    self.i += 2;
                    self.group(b"\\)")
                }
                Some(b'{') => Err(Error::BadRpt),
                _ => self.escape(),
            },
            b'.' => {
                self.i += 1;
                Ok(self.push(Node::Atom(Atom::Any)))
            }
            b'[' => self.bracket(),
            _ => Ok(self.char_lit()),
        }
    }

    fn group(&mut self, close: &[u8]) -> Result<usize, Error> {
        self.ngroups += 1;
        let g = self.ngroups;
        self.closed.push(false);
        let inner = self.alt(true)?;
        if !self.at(close) {
            return Err(Error::Paren);
        }
        self.i += close.len();
        self.closed[g] = true;
        let n = self.ngroups - g;
        Ok(self.push(Node::Group(g, inner, n)))
    }

    /// A backslash sequence outside a bracket expression, other than the
    /// grouping and interval operators.
    fn escape(&mut self) -> Result<usize, Error> {
        self.i += 1;
        let Some(c) = self.peek() else {
            return Err(Error::Escape);
        };
        let assert = match c {
            b'1'..=b'9' => {
                let n = usize::from(c - b'0');
                if !self.closed.get(n).copied().unwrap_or(false) {
                    return Err(Error::SubReg);
                }
                self.i += 1;
                self.backrefs = true;
                return Ok(self.push(Node::Backref(n)));
            }
            b'w' | b'W' | b's' | b'S' => {
                self.i += 1;
                let mut set = Set {
                    neg: c.is_ascii_uppercase(),
                    ascii: [0; 2],
                    chars: Vec::new(),
                    ranges: Vec::new(),
                    classes: Vec::new(),
                };
                let name: &[u8] = if c.eq_ignore_ascii_case(&b'w') {
                    b"alnum"
                } else {
                    b"space"
                };
                set.classes.extend((self.env.class)(name));
                if c.eq_ignore_ascii_case(&b'w') {
                    set.chars.push(Unit::from(b'_'));
                }
                return Ok(self.set(set));
            }
            b'b' => Assert::WordBoundary,
            b'B' => Assert::NotWordBoundary,
            b'<' => Assert::WordStart,
            b'>' => Assert::WordEnd,
            b'`' => Assert::BufStart,
            b'\'' => Assert::BufEnd,
            _ => return Ok(self.char_lit()),
        };
        self.i += 1;
        Ok(self.push(Node::Assert(assert)))
    }

    fn set(&mut self, mut set: Set) -> usize {
        set.finish(self.env, self.flags);
        self.sets.push(set);
        let k = (self.sets.len() - 1) as u32;
        self.push(Node::Atom(Atom::Set(k)))
    }

    /// Repetition operators after an atom.
    fn dupls(&mut self, mut atom: usize) -> Result<usize, Error> {
        let ere = self.flags.extended;
        let mut stacked = 0;
        loop {
            let (min, max) = match self.peek() {
                Some(b'*') => {
                    self.i += 1;
                    (0, u32::MAX)
                }
                Some(b'+') if ere => {
                    self.i += 1;
                    (1, u32::MAX)
                }
                Some(b'?') if ere => {
                    self.i += 1;
                    (0, 1)
                }
                Some(b'{') if ere => {
                    self.i += 1;
                    self.interval()?
                }
                Some(b'\\') if !ere => match self.p.get(self.i + 1) {
                    Some(b'+') => {
                        self.i += 2;
                        (1, u32::MAX)
                    }
                    Some(b'?') => {
                        self.i += 2;
                        (0, 1)
                    }
                    Some(b'{') => {
                        self.i += 2;
                        self.interval()?
                    }
                    _ => break,
                },
                _ => break,
            };
            // X** and the like are X*, with the same subexpression matches.
            if let Node::Repeat(_, m, u32::MAX) = &mut self.nodes[atom] {
                if *m <= 1 && min <= 1 && max == u32::MAX {
                    *m = (*m).min(min);
                    continue;
                }
            }
            stacked += 1;
            if self.depth + stacked > MAX_DEPTH {
                return Err(Error::Space);
            }
            atom = self.push(Node::Repeat(atom, min, max));
        }
        Ok(atom)
    }

    /// The bounds of an interval, after its opening brace.
    fn interval(&mut self) -> Result<(u32, u32), Error> {
        let close: &[u8] = if self.flags.extended { b"}" } else { b"\\}" };
        let bounds = self.bounds(close);
        if bounds.is_none() && !self.p[self.i..].windows(close.len()).any(|w| w == close) {
            return Err(Error::Brace);
        }
        bounds.ok_or(Error::BadBr)
    }

    fn bounds(&mut self, close: &[u8]) -> Option<(u32, u32)> {
        let min = self.number();
        let max = if self.peek() == Some(b',') {
            self.i += 1;
            self.number().unwrap_or(u32::MAX)
        } else {
            min?
        };
        let min = min.unwrap_or(0);
        if !self.at(close) || min > max || min > DUP_MAX || (max != u32::MAX && max > DUP_MAX) {
            return None;
        }
        self.i += close.len();
        Some((min, max))
    }

    fn number(&mut self) -> Option<u32> {
        let mut n: Option<u32> = None;
        while let Some(d @ b'0'..=b'9') = self.peek() {
            self.i += 1;
            n = Some(
                n.unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(u32::from(d - b'0')),
            );
        }
        n
    }

    fn bracket(&mut self) -> Result<usize, Error> {
        if self.at(b"[[:<:]]") || self.at(b"[[:>:]]") {
            let k = if self.p[self.i + 3] == b'<' {
                Assert::WordStart
            } else {
                Assert::WordEnd
            };
            self.i += 7;
            return Ok(self.push(Node::Assert(k)));
        }
        self.i += 1;
        let mut set = Set {
            neg: false,
            ascii: [0; 2],
            chars: Vec::new(),
            ranges: Vec::new(),
            classes: Vec::new(),
        };
        if self.peek() == Some(b'^') {
            self.i += 1;
            set.neg = true;
        }
        let mut first = true;
        loop {
            match self.peek() {
                None => return Err(Error::Brack),
                Some(b']') if !first => {
                    self.i += 1;
                    break;
                }
                _ => {}
            }
            first = false;
            let elem = self.bracket_elem()?;
            let range_follows =
                self.peek() == Some(b'-') && !matches!(self.p.get(self.i + 1), Some(b']') | None);
            if !range_follows {
                match elem {
                    Elem::Char(c) | Elem::Equiv(c) => set.chars.push(c),
                    Elem::Class(k) => set.classes.push(k),
                }
                continue;
            }
            self.i += 1;
            let (Elem::Char(lo), Elem::Char(hi)) = (elem, self.bracket_elem()?) else {
                return Err(Error::Range);
            };
            if lo > hi || hi >= INVALID {
                return Err(Error::Range);
            }
            set.ranges.push((lo, hi));
            if self.peek() == Some(b'-') && !matches!(self.p.get(self.i + 1), Some(b']') | None) {
                return Err(Error::Range);
            }
        }
        // Invalid bytes are never matched by bracket expressions.
        set.chars.retain(|&c| c < INVALID);
        Ok(self.set(set))
    }

    fn bracket_elem(&mut self) -> Result<Elem, Error> {
        if self.peek() == Some(b'[') {
            if let Some(&kind @ (b'.' | b'=' | b':')) = self.p.get(self.i + 1) {
                let body = self.i + 2;
                let end = self.p[body..]
                    .windows(2)
                    .position(|w| w[0] == kind && w[1] == b']')
                    .ok_or(Error::Brack)?;
                let name = &self.p[body..body + end];
                self.i = body + end + 2;
                if kind == b':' {
                    return (self.env.class)(name).map(Elem::Class).ok_or(Error::CType);
                }
                if name.is_empty() {
                    return Err(Error::Collate);
                }
                let (c, len) = decode(name);
                if len != name.len() {
                    return Err(Error::Collate);
                }
                return Ok(if kind == b'.' {
                    Elem::Char(c)
                } else {
                    Elem::Equiv(c)
                });
            }
        }
        let (c, len) = decode(&self.p[self.i..]);
        self.i += len;
        Ok(Elem::Char(c))
    }
}

// ---------------------------------------------------------------- compiling

struct Compiler<'a> {
    nodes: &'a [Node],
    states: Vec<State>,
    frags: Vec<Option<Frag>>,
}

impl Compiler<'_> {
    fn push(&mut self, s: State) -> Result<u32, Error> {
        if self.states.len() >= MAX_STATES {
            return Err(Error::Space);
        }
        self.states.push(s);
        Ok((self.states.len() - 1) as u32)
    }

    /// Compiles a copy of node `id` leading to state `next`, returning its
    /// entry state. Each copy occupies a contiguous range of states, and
    /// every edge leaving that range goes to `next`.
    ///
    /// The first copy is remembered in `frags`, with `marks` holding: for
    /// concatenations, each child's entry; for alternations, each
    /// alternative's entry; for repetitions, the state where iteration t
    /// (from 1) begins, so that being there means t-1 iterations are done.
    fn compile(&mut self, id: usize, next: u32) -> Result<u32, Error> {
        let lo = self.states.len() as u32;
        let mut marks = Vec::new();
        let nodes = self.nodes;
        let start = match &nodes[id] {
            Node::Empty => self.push(State::Eps(next))?,
            Node::Atom(a) => self.push(State::Atom(*a, next))?,
            Node::Assert(k) => self.push(State::Assert(*k, next))?,
            Node::Backref(_) => unreachable!(),
            Node::Group(_, c, _) => self.compile(*c, next)?,
            Node::Cat(v) => {
                let mut cur = next;
                marks = vec![0; v.len()];
                for k in (0..v.len()).rev() {
                    cur = self.compile(v[k], cur)?;
                    marks[k] = cur;
                }
                cur
            }
            Node::Alt(v) => {
                for &a in v {
                    let s = self.compile(a, next)?;
                    marks.push(s);
                }
                let mut cur = *marks.last().unwrap();
                for k in (0..marks.len() - 1).rev() {
                    cur = self.push(State::Split(marks[k], cur))?;
                }
                cur
            }
            &Node::Repeat(c, min, max) => {
                let mut cur = next;
                if max == u32::MAX {
                    let l = self.push(State::Split(0, next))?;
                    let body = self.compile(c, l)?;
                    self.states[l as usize] = State::Split(body, next);
                    cur = l;
                    marks.push(l);
                } else {
                    for _ in min..max {
                        let s = self.push(State::Split(0, next))?;
                        let body = self.compile(c, cur)?;
                        self.states[s as usize] = State::Split(body, next);
                        cur = s;
                        marks.push(s);
                    }
                    if max == 0 {
                        cur = self.push(State::Eps(next))?;
                    }
                }
                for _ in 0..min {
                    cur = self.compile(c, cur)?;
                    marks.push(cur);
                }
                marks.reverse();
                cur
            }
        };
        let hi = self.states.len() as u32;
        if self.frags[id].is_none() {
            self.frags[id] = Some(Frag {
                start,
                lo,
                hi,
                marks,
            });
        }
        Ok(start)
    }
}

pub fn compile(pattern: &[u8], flags: Flags, env: &Env) -> Result<Regex, Error> {
    let mut p = Parser {
        p: pattern,
        i: 0,
        flags,
        env,
        nodes: Vec::new(),
        sets: Vec::new(),
        ngroups: 0,
        closed: vec![true],
        backrefs: false,
        depth: 0,
    };
    let root = p.alt(false)?;
    let nodes = p.nodes;
    let mut has_group = vec![false; nodes.len()];
    // Children are always created before their parents.
    for id in 0..nodes.len() {
        has_group[id] = match &nodes[id] {
            Node::Group(..) => true,
            Node::Cat(v) | Node::Alt(v) => v.iter().any(|&c| has_group[c]),
            &Node::Repeat(c, _, max) => max > 0 && has_group[c],
            _ => false,
        };
    }
    let anchored = !flags.newline && starts_with_bol(&nodes, root);
    let mut re = Regex {
        nsub: p.ngroups,
        flags,
        env: *env,
        word: (env.class)(b"alnum"),
        nodes,
        sets: p.sets,
        root,
        has_group,
        backrefs: p.backrefs,
        anchored,
        states: Vec::new(),
        frags: Vec::new(),
        pred_idx: Vec::new(),
        preds: Vec::new(),
        first: None,
    };
    if !re.backrefs {
        let mut c = Compiler {
            nodes: &re.nodes,
            states: vec![State::Match],
            frags: vec![None; re.nodes.len()],
        };
        c.compile(root, 0)?;
        re.states = c.states;
        re.frags = c.frags.into_iter().map(Option::unwrap_or_default).collect();
        re.build_preds();
        re.first = re.first_set();
    }
    Ok(re)
}

fn starts_with_bol(nodes: &[Node], id: usize) -> bool {
    match &nodes[id] {
        Node::Assert(Assert::Bol) => true,
        Node::Cat(v) => starts_with_bol(nodes, v[0]),
        Node::Alt(v) => v.iter().all(|&a| starts_with_bol(nodes, a)),
        Node::Group(_, c, _) => starts_with_bol(nodes, *c),
        &Node::Repeat(c, min, _) => min > 0 && starts_with_bol(nodes, c),
        _ => false,
    }
}

fn succs(s: State) -> [Option<u32>; 2] {
    match s {
        State::Atom(_, n) | State::Assert(_, n) | State::Eps(n) => [Some(n), None],
        State::Split(a, b) => [Some(a), Some(b)],
        State::Match => [None, None],
    }
}

impl Regex {
    fn build_preds(&mut self) {
        let n = self.states.len();
        let mut count = vec![0_u32; n + 1];
        for &s in &self.states {
            for t in succs(s).into_iter().flatten() {
                count[t as usize + 1] += 1;
            }
        }
        for k in 0..n {
            count[k + 1] += count[k];
        }
        let mut fill = count.clone();
        let mut preds = vec![0; count[n] as usize];
        for (k, &s) in self.states.iter().enumerate() {
            for t in succs(s).into_iter().flatten() {
                preds[fill[t as usize] as usize] = k as u32;
                fill[t as usize] += 1;
            }
        }
        self.pred_idx = count;
        self.preds = preds;
    }

    /// Which characters can start a match, if a match cannot be empty.
    fn first_set(&self) -> Option<([u64; 2], bool)> {
        let mut seen = vec![false; self.states.len()];
        let mut stack = vec![self.frags[self.root].start];
        let mut ascii = [0_u64; 2];
        let mut other = false;
        while let Some(s) = stack.pop() {
            if core::mem::replace(&mut seen[s as usize], true) {
                continue;
            }
            match self.states[s as usize] {
                State::Match => return None,
                State::Split(a, b) => stack.extend([a, b]),
                State::Eps(n) | State::Assert(_, n) => stack.push(n),
                State::Atom(Atom::Any, _) => return None,
                State::Atom(Atom::Set(k), _) => {
                    let set = &self.sets[k as usize];
                    ascii[0] |= set.ascii[0];
                    ascii[1] |= set.ascii[1];
                    other = true;
                }
                State::Atom(Atom::Lit(c, lc, uc), _) => {
                    for x in 0..128 {
                        let env = &self.env;
                        if x == c
                            || (self.flags.icase && ((env.lower)(x) == lc || (env.upper)(x) == uc))
                        {
                            ascii[(x / 64) as usize] |= 1 << (x % 64);
                        }
                    }
                    other |= c >= 128 || self.flags.icase;
                }
            }
        }
        Some((ascii, other))
    }

    /// Matches `s`, returning the byte offsets of the match and of the first
    /// `nsub` subexpressions (`None` for those that did not take part), or
    /// `None` if there is no match. With `subs` false only the overall match
    /// is reported.
    pub fn exec(
        &self,
        s: &[u8],
        notbol: bool,
        noteol: bool,
        subs: bool,
    ) -> Option<Vec<Option<(usize, usize)>>> {
        let mut units = Vec::with_capacity(s.len());
        let mut offs = Vec::with_capacity(s.len() + 1);
        let mut i = 0;
        while i < s.len() {
            let (c, len) = decode(&s[i..]);
            units.push(c);
            offs.push(i);
            i += len;
        }
        offs.push(s.len());
        let fold = if self.flags.icase {
            units
                .iter()
                .map(|&c| {
                    if c < INVALID {
                        ((self.env.lower)(c), (self.env.upper)(c))
                    } else {
                        (c, c)
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let ctx = Ctx {
            re: self,
            units: &units,
            fold,
            notbol,
            noteol,
        };
        let subs = subs && self.nsub > 0;
        let caps = if self.backrefs {
            ctx.backtrack()?
        } else {
            let mut sim = Sim::new(self.states.len());
            let (a, b) = ctx.search(&mut sim)?;
            let mut caps = vec![NONE; 2 * (self.nsub + 1)];
            caps[0] = a;
            caps[1] = b;
            if subs {
                ctx.split(&mut sim, self.root, a, b, &mut caps);
            }
            caps
        };
        let n = if subs { self.nsub + 1 } else { 1 };
        Some(
            (0..n)
                .map(|g| (caps[2 * g] != NONE).then(|| (offs[caps[2 * g]], offs[caps[2 * g + 1]])))
                .collect(),
        )
    }
}

// ---------------------------------------------------------------- matching

struct Ctx<'a> {
    re: &'a Regex,
    units: &'a [Unit],
    fold: Vec<(Unit, Unit)>,
    notbol: bool,
    noteol: bool,
}

/// Scratch space for NFA simulations.
struct Sim {
    mark: Vec<u32>,
    epoch: u32,
    stack: Vec<u32>,
    cur: Vec<u32>,
    next: Vec<u32>,
    watch: Vec<u32>,
}

impl Sim {
    fn new(n: usize) -> Self {
        Sim {
            mark: vec![0; n],
            epoch: 0,
            stack: Vec::new(),
            cur: Vec::new(),
            next: Vec::new(),
            watch: vec![u32::MAX; n],
        }
    }

    fn bump(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.mark.fill(0);
            self.epoch = 1;
        }
    }

    /// Marks state `s` as visited in this epoch; false if it already was.
    fn visit(&mut self, s: u32) -> bool {
        let m = &mut self.mark[s as usize];
        if *m == self.epoch {
            return false;
        }
        *m = self.epoch;
        true
    }
}

/// A set of positions `base..base + len`.
struct Bits {
    base: usize,
    w: Vec<u64>,
}

impl Bits {
    fn new(base: usize, end: usize) -> Self {
        Bits {
            base,
            w: vec![0; (end - base) / 64 + 1],
        }
    }
    fn set(&mut self, p: usize) {
        let k = p - self.base;
        self.w[k / 64] |= 1 << (k % 64);
    }
    fn get(&self, p: usize) -> bool {
        let k = p - self.base;
        self.w[k / 64] & (1 << (k % 64)) != 0
    }
}

impl Ctx<'_> {
    fn is_word(&self, p: usize) -> bool {
        match self.units.get(p) {
            Some(&c) if c < 128 => (c as u8).is_ascii_alphanumeric() || c == Unit::from(b'_'),
            Some(&c) if c < INVALID => self.re.word.is_some_and(|k| (self.re.env.in_class)(c, k)),
            _ => false,
        }
    }

    fn holds(&self, k: Assert, p: usize) -> bool {
        let n = self.units.len();
        let nl = self.re.flags.newline;
        match k {
            Assert::Bol => (p == 0 && !self.notbol) || (nl && p > 0 && self.units[p - 1] == NL),
            Assert::Eol => (p == n && !self.noteol) || (nl && p < n && self.units[p] == NL),
            Assert::WordBoundary => (p > 0 && self.is_word(p - 1)) != self.is_word(p),
            Assert::NotWordBoundary => !self.holds(Assert::WordBoundary, p),
            Assert::WordStart => (p == 0 || !self.is_word(p - 1)) && self.is_word(p),
            Assert::WordEnd => p > 0 && self.is_word(p - 1) && !self.is_word(p),
            Assert::BufStart => p == 0,
            Assert::BufEnd => p == n,
        }
    }

    /// Whether the atom matches the character at `p` (which exists).
    fn atom(&self, a: Atom, p: usize) -> bool {
        let c = self.units[p];
        match a {
            Atom::Lit(l, ll, ul) => {
                c == l
                    || (!self.fold.is_empty()
                        && c < INVALID
                        && (self.fold[p].0 == ll || self.fold[p].1 == ul))
            }
            Atom::Any => c < INVALID && !(c == NL && self.re.flags.newline),
            Atom::Set(k) => {
                let set = &self.re.sets[k as usize];
                if c < 128 {
                    return set.ascii[(c / 64) as usize] & (1 << (c % 64)) != 0;
                }
                if c >= INVALID {
                    return false;
                }
                let env = &self.re.env;
                let mut h = set.hit(env, c);
                if !h && !self.fold.is_empty() {
                    h = set.hit(env, self.fold[p].0) || set.hit(env, self.fold[p].1);
                }
                h != set.neg
            }
        }
    }

    fn can_start(&self, p: usize) -> bool {
        if self.re.anchored && p > 0 {
            return false;
        }
        match self.re.first {
            None => true,
            Some((ascii, other)) => match self.units.get(p) {
                None => false,
                Some(&c) if c < 128 => ascii[(c / 64) as usize] & (1 << (c % 64)) != 0,
                Some(_) => other,
            },
        }
    }

    /// Finds the leftmost-longest match, as (start, end) positions.
    fn search(&self, sim: &mut Sim) -> Option<(usize, usize)> {
        let re = self.re;
        let n = self.units.len();
        let mut best: Option<(usize, usize)> = None;
        // Threads in order of their start position (leftmost first); a state
        // reached by several threads keeps the earliest.
        let mut cur: Vec<(u32, usize)> = Vec::new();
        let mut next: Vec<(u32, usize)> = Vec::new();
        let mut stack = core::mem::take(&mut sim.stack);
        let mut add = |sim: &mut Sim,
                       list: &mut Vec<(u32, usize)>,
                       best: &mut Option<(usize, usize)>,
                       s: u32,
                       p: usize,
                       tag: usize| {
            stack.push(s);
            while let Some(s) = stack.pop() {
                if !sim.visit(s) {
                    continue;
                }
                match re.states[s as usize] {
                    State::Match => {
                        if best.is_none_or(|(bs, be)| tag < bs || (tag == bs && p > be)) {
                            *best = Some((tag, p));
                        }
                    }
                    State::Split(a, b) => stack.extend([b, a]),
                    State::Eps(t) => stack.push(t),
                    State::Assert(k, t) => {
                        if self.holds(k, p) {
                            stack.push(t);
                        }
                    }
                    State::Atom(..) => list.push((s, tag)),
                }
            }
        };
        let start = re.frags[re.root].start;
        let mut p = 0;
        sim.bump();
        loop {
            if best.is_none() && self.can_start(p) {
                add(sim, &mut cur, &mut best, start, p, p);
            }
            if p == n {
                break;
            }
            if cur.is_empty() {
                if best.is_some() || re.anchored {
                    break;
                }
                // Skip to the next place a match can start.
                p += 1;
                while p < n && !self.can_start(p) {
                    p += 1;
                }
                sim.bump();
                continue;
            }
            sim.bump();
            next.clear();
            for &(s, tag) in &cur {
                if best.is_some_and(|(bs, _)| tag > bs) {
                    continue;
                }
                if let State::Atom(a, t) = re.states[s as usize] {
                    if self.atom(a, p) {
                        add(sim, &mut next, &mut best, t, p + 1, tag);
                    }
                }
            }
            core::mem::swap(&mut cur, &mut next);
            p += 1;
        }
        best
    }

    /// The positions in `i..=j` where a match of the fragment entered at
    /// `start` at `i` can end, in increasing order.
    fn forward(&self, sim: &mut Sim, f: &Frag, start: u32, i: usize, j: usize) -> Vec<usize> {
        let re = self.re;
        let (lo, hi) = (f.lo, f.hi);
        let mut ends = Vec::new();
        let mut cur = core::mem::take(&mut sim.cur);
        let mut next = core::mem::take(&mut sim.next);
        let mut stack = core::mem::take(&mut sim.stack);
        cur.clear();
        let mut add =
            |sim: &mut Sim, list: &mut Vec<u32>, ends: &mut Vec<usize>, s: u32, p: usize| {
                stack.push(s);
                while let Some(s) = stack.pop() {
                    if s < lo || s >= hi {
                        if ends.last() != Some(&p) {
                            ends.push(p);
                        }
                        continue;
                    }
                    if !sim.visit(s) {
                        continue;
                    }
                    match re.states[s as usize] {
                        State::Split(a, b) => stack.extend([b, a]),
                        State::Eps(t) => stack.push(t),
                        State::Assert(k, t) => {
                            if self.holds(k, p) {
                                stack.push(t);
                            }
                        }
                        State::Atom(..) => list.push(s),
                        State::Match => {}
                    }
                }
            };
        sim.bump();
        add(sim, &mut cur, &mut ends, start, i);
        let mut p = i;
        while p < j && !cur.is_empty() {
            sim.bump();
            next.clear();
            for &s in &cur {
                if let State::Atom(a, t) = re.states[s as usize] {
                    if self.atom(a, p) {
                        add(sim, &mut next, &mut ends, t, p + 1);
                    }
                }
            }
            core::mem::swap(&mut cur, &mut next);
            p += 1;
        }
        sim.cur = cur;
        sim.next = next;
        sim.stack = stack;
        ends
    }

    /// For each state in `marks`, the positions p in `i..=j` such that the
    /// fragment, entered at that state at p, can be left at j.
    fn backward(&self, sim: &mut Sim, f: &Frag, marks: &[u32], i: usize, j: usize) -> Vec<Bits> {
        let re = self.re;
        let (lo, hi) = (f.lo, f.hi);
        let inside = |s: u32| lo <= s && s < hi;
        let mut out: Vec<Bits> = marks.iter().map(|_| Bits::new(i, j)).collect();
        for (k, &m) in marks.iter().enumerate() {
            sim.watch[m as usize] = k as u32;
        }
        let mut cur = core::mem::take(&mut sim.cur);
        let mut next = core::mem::take(&mut sim.next);
        let mut stack = core::mem::take(&mut sim.stack);
        cur.clear();
        next.clear();
        // States that leave the fragment.
        for s in lo..hi {
            let st = re.states[s as usize];
            if !succs(st).into_iter().flatten().any(|t| !inside(t)) {
                continue;
            }
            match st {
                State::Atom(a, _) => {
                    if j > i && self.atom(a, j - 1) {
                        next.push(s);
                    }
                }
                State::Assert(k, _) => {
                    if self.holds(k, j) {
                        cur.push(s);
                    }
                }
                _ => cur.push(s),
            }
        }
        let mut p = j;
        loop {
            sim.bump();
            stack.extend_from_slice(&cur);
            cur.clear();
            let mut below = core::mem::take(&mut next);
            while let Some(s) = stack.pop() {
                if !sim.visit(s) {
                    continue;
                }
                let w = sim.watch[s as usize];
                if w != u32::MAX {
                    out[w as usize].set(p);
                }
                let (a, b) = (
                    re.pred_idx[s as usize] as usize,
                    re.pred_idx[s as usize + 1] as usize,
                );
                for &t in &re.preds[a..b] {
                    if !inside(t) {
                        continue;
                    }
                    match re.states[t as usize] {
                        State::Atom(at, _) => {
                            if p > i && self.atom(at, p - 1) {
                                below.push(t);
                            }
                        }
                        State::Assert(k, _) => {
                            if self.holds(k, p) {
                                stack.push(t);
                            }
                        }
                        _ => stack.push(t),
                    }
                }
            }
            if p == i || below.is_empty() {
                next = below;
                break;
            }
            cur = below;
            p -= 1;
        }
        for &m in marks {
            sim.watch[m as usize] = u32::MAX;
        }
        sim.cur = cur;
        sim.next = next;
        sim.stack = stack;
        out
    }

    /// Records the subexpressions inside node `id`, which matched `i..j`.
    fn split(&self, sim: &mut Sim, id: usize, i: usize, j: usize, caps: &mut [usize]) {
        let re = self.re;
        if !re.has_group[id] {
            return;
        }
        match &re.nodes[id] {
            &Node::Group(g, c, inner) => {
                // Subexpressions inside report matches within this one only.
                caps[2 * g + 2..2 * (g + inner) + 2].fill(NONE);
                caps[2 * g] = i;
                caps[2 * g + 1] = j;
                self.split(sim, c, i, j, caps);
            }
            Node::Alt(v) => {
                let f = &re.frags[id];
                let ok = self.backward(sim, f, &f.marks, i, j);
                if let Some(k) = (0..v.len()).find(|&k| ok[k].get(i)) {
                    self.split(sim, v[k], i, j, caps);
                }
            }
            Node::Cat(v) => {
                // Each element, from the left, takes the longest match that
                // lets the rest match. Runs of single characters and anchors
                // leave no choice, so they are taken together; elements after
                // the last subexpression need no splitting.
                let last = v.iter().rposition(|&c| re.has_group[c]).unwrap();
                let fixed =
                    |c: usize| matches!(re.nodes[c], Node::Atom(_) | Node::Assert(_) | Node::Empty);
                let mut segs: Vec<(usize, usize)> = Vec::new();
                let mut k = 0;
                while k <= last {
                    let mut e = k + 1;
                    if fixed(v[k]) {
                        while e < last && fixed(v[e]) {
                            e += 1;
                        }
                    }
                    segs.push((k, e));
                    k = e;
                }
                let f = &re.frags[id];
                let marks: Vec<u32> = segs[1..]
                    .iter()
                    .map(|&(a, _)| f.marks[a])
                    .chain((last + 1 < v.len()).then(|| f.marks[last + 1]))
                    .collect();
                let rest = self.backward(sim, f, &marks, i, j);
                let mut pos = i;
                for (n, &(a, e)) in segs.iter().enumerate() {
                    let seg = Frag {
                        start: f.marks[a],
                        lo: v[a..e].iter().map(|&c| re.frags[c].lo).min().unwrap(),
                        hi: v[a..e].iter().map(|&c| re.frags[c].hi).max().unwrap(),
                        marks: Vec::new(),
                    };
                    let ends = self.forward(sim, &seg, seg.start, pos, j);
                    let then = rest.get(n);
                    let end = ends
                        .iter()
                        .rev()
                        .copied()
                        .find(|&q| then.map_or(q == j, |b| b.get(q)));
                    let Some(end) = end else { return };
                    if e == a + 1 {
                        self.split(sim, v[a], pos, end, caps);
                    }
                    pos = end;
                }
            }
            &Node::Repeat(c, min, max) => {
                let f = &re.frags[id];
                let ok = self.backward(sim, f, &f.marks, i, j);
                let cf = &re.frags[c];
                // Whether t iterations done at p leave a valid rest.
                let after = |t: usize, p: usize| match ok.get(t) {
                    Some(b) => b.get(p),
                    None if max == u32::MAX => ok.last().unwrap().get(p),
                    None => p == j,
                };
                // A subexpression reports its last iteration, but one inside
                // a repeated repetition may have last taken part in an
                // earlier iteration of the outer one.
                let every = !matches!(re.nodes[c], Node::Group(..));
                let mut last = None;
                let mut pos = i;
                let mut t = 0;
                while (t as u32) < max && (pos < j || (t as u32) < min) {
                    let ends = self.forward(sim, cf, cf.start, pos, j);
                    let need = (t as u32) >= min;
                    let Some(end) = ends
                        .iter()
                        .rev()
                        .copied()
                        .find(|&q| (!need || q > pos) && after(t + 1, q))
                    else {
                        break;
                    };
                    if every {
                        self.split(sim, c, pos, end, caps);
                    }
                    last = Some((pos, end));
                    pos = end;
                    t += 1;
                }
                if last.is_none() && i == j && max > 0 {
                    // A null match is preferred to none at all.
                    if self.forward(sim, cf, cf.start, i, i).contains(&i) {
                        last = Some((i, i));
                        if every {
                            self.split(sim, c, i, i, caps);
                        }
                    }
                }
                if let (false, Some((a, b))) = (every, last) {
                    self.split(sim, c, a, b, caps);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ backrefs

    fn backtrack(&self) -> Option<Vec<usize>> {
        let re = self.re;
        let n = self.units.len();
        let init = vec![NONE; 2 * (re.nsub + 1)];
        for s in 0..=n {
            if re.anchored && s > 0 {
                break;
            }
            let outs = self.outcomes(re.root, s, init.clone());
            let Some(e) = outs.iter().map(|o| o.0).max() else {
                continue;
            };
            let mut caps = outs.into_iter().find(|o| o.0 == e).unwrap().1;
            caps[0] = s;
            caps[1] = e;
            return Some(caps);
        }
        None
    }

    fn same(&self, a: usize, b: usize) -> bool {
        let (x, y) = (self.units[a], self.units[b]);
        x == y
            || (!self.fold.is_empty()
                && x < INVALID
                && y < INVALID
                && (self.fold[a].0 == self.fold[b].0 || self.fold[a].1 == self.fold[b].1))
    }

    /// Every way node `id` can match from `pos`, as (end, subexpressions),
    /// most preferred first.
    fn outcomes(&self, id: usize, pos: usize, caps: Vec<usize>) -> Vec<(usize, Vec<usize>)> {
        let re = self.re;
        let n = self.units.len();
        match &re.nodes[id] {
            Node::Empty => vec![(pos, caps)],
            &Node::Atom(a) => {
                if pos < n && self.atom(a, pos) {
                    vec![(pos + 1, caps)]
                } else {
                    vec![]
                }
            }
            &Node::Assert(k) => {
                if self.holds(k, pos) {
                    vec![(pos, caps)]
                } else {
                    vec![]
                }
            }
            &Node::Backref(g) => {
                let (a, b) = (caps[2 * g], caps[2 * g + 1]);
                if a == NONE || pos + (b - a) > n || !(0..b - a).all(|k| self.same(a + k, pos + k))
                {
                    return vec![];
                }
                vec![(pos + (b - a), caps)]
            }
            &Node::Group(g, c, inner) => {
                let mut caps = caps;
                caps[2 * g + 2..2 * (g + inner) + 2].fill(NONE);
                let mut outs = self.outcomes(c, pos, caps);
                for o in &mut outs {
                    o.1[2 * g] = pos;
                    o.1[2 * g + 1] = o.0;
                }
                outs
            }
            Node::Alt(v) => {
                let mut out = Vec::new();
                for &a in v {
                    out.extend(self.outcomes(a, pos, caps.clone()));
                }
                dedup(out)
            }
            Node::Cat(v) => {
                let mut cur = vec![(pos, caps)];
                for &c in v {
                    let mut next = Vec::new();
                    for (p, cp) in cur {
                        next.extend(longest_first(self.outcomes(c, p, cp)));
                    }
                    cur = dedup(next);
                    if cur.is_empty() {
                        break;
                    }
                }
                cur
            }
            &Node::Repeat(c, min, max) => self.repeat(c, min, max, pos, caps),
        }
    }

    fn repeat(
        &self,
        c: usize,
        min: u32,
        max: u32,
        pos: usize,
        caps: Vec<usize>,
    ) -> Vec<(usize, Vec<usize>)> {
        type Out = (usize, Vec<usize>);
        if let Node::Atom(a) = self.re.nodes[c] {
            let n = self.units.len();
            let mut end = pos;
            while end < n && ((end - pos) as u32) < max && self.atom(a, end) {
                end += 1;
            }
            let least = pos + min as usize;
            return (least..=end).rev().map(|e| (e, caps.clone())).collect();
        }
        // The ways to go on after t iterations at p, before stopping there,
        // are worked out once per (t, p) without recursion. A subexpression
        // overwrites its own captures on every iteration, so for one these
        // do not depend on the captures so far.
        let group = matches!(self.re.nodes[c], Node::Group(..)) || !self.re.has_group[c];
        let key = |t: u32, p: usize, cp: &Vec<usize>| {
            let t = if max == u32::MAX { t.min(min) } else { t };
            (t, p, if group { Vec::new() } else { cp.clone() })
        };
        let steps = |t: u32, p: usize, cp: &Vec<usize>| -> Vec<Out> {
            if t >= max {
                return Vec::new();
            }
            let all = longest_first(self.outcomes(c, p, cp.clone()));
            all.into_iter().filter(|o| t < min || o.0 > p).collect()
        };
        let stop = |t: u32, p: usize, cp: Vec<usize>| -> Vec<Out> {
            let mut v = Vec::new();
            if t >= min {
                // A null iteration is preferred to none at all.
                if t == 0 && max > 0 {
                    v.extend(
                        self.outcomes(c, p, cp.clone())
                            .into_iter()
                            .filter(|o| o.0 == p),
                    );
                }
                v.push((p, cp));
            }
            v
        };
        let mut memo: BTreeMap<(u32, usize, Vec<usize>), Vec<Out>> = BTreeMap::new();
        let mut moves: BTreeMap<(u32, usize, Vec<usize>), Vec<Out>> = BTreeMap::new();
        let mut stack = vec![(0, pos, caps.clone())];
        while let Some((t, p, cp)) = stack.last().cloned() {
            let k = key(t, p, &cp);
            if memo.contains_key(&k) {
                stack.pop();
                continue;
            }
            let xs = moves.entry(k.clone()).or_insert_with(|| steps(t, p, &cp));
            let todo: Vec<_> = xs
                .iter()
                .filter(|o| !memo.contains_key(&key(t + 1, o.0, &o.1)))
                .map(|o| (t + 1, o.0, o.1.clone()))
                .collect();
            if !todo.is_empty() {
                stack.extend(todo);
                continue;
            }
            let mut out = Vec::new();
            for (e, cp) in moves.remove(&k).unwrap() {
                out.extend(memo[&key(t + 1, e, &cp)].iter().cloned());
                out.extend(stop(t + 1, e, cp));
            }
            memo.insert(k, dedup(out));
            stack.pop();
        }
        let mut out = memo.remove(&key(0, pos, &caps)).unwrap();
        out.extend(stop(0, pos, caps));
        dedup(out)
    }
}

fn longest_first(mut v: Vec<(usize, Vec<usize>)>) -> Vec<(usize, Vec<usize>)> {
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v
}

fn dedup(v: Vec<(usize, Vec<usize>)>) -> Vec<(usize, Vec<usize>)> {
    if v.len() < 2 {
        return v;
    }
    let mut seen = BTreeSet::new();
    v.into_iter().filter(|o| seen.insert(o.clone())).collect()
}
