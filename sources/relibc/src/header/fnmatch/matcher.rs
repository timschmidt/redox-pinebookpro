//! The pattern matcher behind `fnmatch()`, working on UTF-8 text.
//!
//! Kept free of relibc internals (case mapping and character classes come
//! in through [`Env`]) so that it can be tested on its own.

pub(crate) const FNM_NOESCAPE: i32 = 1;
pub(crate) const FNM_PATHNAME: i32 = 2;
pub(crate) const FNM_PERIOD: i32 = 4;
pub(crate) const FNM_CASEFOLD: i32 = 8;

/// Character services from the C library.
pub struct Env {
    pub lower: fn(u32) -> u32,
    pub upper: fn(u32) -> u32,
    /// Whether the character is in the named class; `None` for an unknown
    /// class name.
    pub class: fn(&[u8], u32) -> Option<bool>,
}

/// A character of a pattern or string: a code point, or a byte that isn't
/// part of valid UTF-8.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ch {
    Valid(u32),
    Invalid(u8),
}

/// The character at the start of `b` (not empty) and its length in bytes.
fn decode(b: &[u8]) -> (Ch, usize) {
    let lead = b[0];
    let (len, min, init) = match lead {
        0x00..=0x7f => return (Ch::Valid(u32::from(lead)), 1),
        0xc0..=0xdf => (2, 0x80, u32::from(lead & 0x1f)),
        0xe0..=0xef => (3, 0x800, u32::from(lead & 0x0f)),
        0xf0..=0xf7 => (4, 0x1_0000, u32::from(lead & 0x07)),
        _ => return (Ch::Invalid(lead), 1),
    };
    let mut c = init;
    for i in 1..len {
        match b.get(i) {
            Some(&cont) if cont & 0xc0 == 0x80 => c = (c << 6) | u32::from(cont & 0x3f),
            _ => return (Ch::Invalid(lead), 1),
        }
    }
    if c < min || c > 0x10_ffff || (0xd800..=0xdfff).contains(&c) {
        return (Ch::Invalid(lead), 1);
    }
    (Ch::Valid(c), len)
}

struct Matcher<'a> {
    flags: i32,
    env: &'a Env,
}

impl Matcher<'_> {
    fn has(&self, flag: i32) -> bool {
        self.flags & flag != 0
    }

    /// Whether `s[i]` is a period that only a literal period may match.
    fn leading_period(&self, s: &[u8], i: usize) -> bool {
        self.has(FNM_PERIOD)
            && s.get(i) == Some(&b'.')
            && (i == 0 || (self.has(FNM_PATHNAME) && s[i - 1] == b'/'))
    }

    fn same(&self, a: Ch, b: Ch) -> bool {
        match (a, b) {
            (Ch::Valid(a), Ch::Valid(b)) => {
                a == b
                    || (self.has(FNM_CASEFOLD)
                        && ((self.env.lower)(a) == (self.env.lower)(b)
                            || (self.env.upper)(a) == (self.env.upper)(b)))
            }
            (a, b) => a == b,
        }
    }

    /// `c` and, ignoring case, its other cases.
    fn variants(&self, c: u32) -> [u32; 3] {
        if self.has(FNM_CASEFOLD) {
            [c, (self.env.lower)(c), (self.env.upper)(c)]
        } else {
            [c; 3]
        }
    }

    /// Matches the bracket expression whose body starts at `p[i]` (after
    /// the `[`) against `c`. Returns where the expression ends and whether
    /// `c` matched, or `None` if it's not a bracket expression (no `]`).
    fn bracket(&self, p: &[u8], mut i: usize, c: Ch) -> Option<(usize, bool)> {
        let invert = matches!(p.get(i), Some(b'!' | b'^'));
        if invert {
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        loop {
            match p.get(i) {
                None => return None,
                Some(b']') if !first => break,
                _ => {}
            }
            first = false;
            let lo = self.element(p, &mut i, c)?;
            if let Elem::Char(lo) = lo
                && p.get(i) == Some(&b'-')
                && !matches!(p.get(i + 1), None | Some(b']'))
            {
                i += 1;
                if let Elem::Char(hi) = self.element(p, &mut i, c)?
                    && let (Ch::Valid(lo), Ch::Valid(hi), Ch::Valid(c)) = (lo, hi, c)
                    && self.variants(c).iter().any(|v| (lo..=hi).contains(v))
                {
                    matched = true;
                }
                continue;
            }
            matched |= match lo {
                Elem::Char(a) => self.same(a, c),
                Elem::Matched(m) => m,
            };
        }
        Some((i + 1, matched != invert))
    }

    /// One element of a bracket expression at `p[*i]`, moving `*i` past it.
    fn element(&self, p: &[u8], i: &mut usize, c: Ch) -> Option<Elem> {
        let start = *i;
        if p[start] == b'['
            && let Some(&kind @ (b':' | b'=' | b'.')) = p.get(start + 1)
        {
            // The name runs to the matching ":]", "=]" or ".]"; its first
            // character may be "]", and backslashes escape.
            let mut buf = [0_u8; 32];
            let mut len = 0;
            let mut j = start + 2;
            loop {
                let &b = p.get(j)?;
                if len > 0 && b == kind && p.get(j + 1) == Some(&b']') {
                    break;
                }
                let b = if b == b'\\' && !self.has(FNM_NOESCAPE) && j + 1 < p.len() {
                    j += 1;
                    p[j]
                } else {
                    b
                };
                // Too long to be a name we know: matches nothing.
                if let Some(slot) = buf.get_mut(len) {
                    *slot = b;
                }
                len += 1;
                j += 1;
            }
            *i = j + 2;
            let name = if len <= buf.len() { &buf[..len] } else { &b"\xff"[..] };
            return Some(match kind {
                b':' => Elem::Matched(match c {
                    Ch::Valid(c) => self
                        .variants(c)
                        .iter()
                        .any(|&v| (self.env.class)(name, v) == Some(true)),
                    Ch::Invalid(_) => false,
                }),
                _ => {
                    // Only single characters collate here.
                    let (ch, len) = decode(name);
                    if len != name.len() {
                        Elem::Matched(false)
                    } else if kind == b'=' {
                        Elem::Matched(self.same(ch, c))
                    } else {
                        Elem::Char(ch)
                    }
                }
            });
        }
        if p[start] == b'\\' && !self.has(FNM_NOESCAPE) && start + 1 < p.len() {
            let (ch, len) = decode(&p[start + 1..]);
            *i = start + 1 + len;
            return Some(Elem::Char(ch));
        }
        let (ch, len) = decode(&p[start..]);
        *i = start + len;
        Some(Elem::Char(ch))
    }

    /// Matches the pattern element at `p[pi]` (not `*`) against the
    /// character at `s[si]`: how far each advances, or `None`.
    fn one(&self, p: &[u8], pi: usize, s: &[u8], si: usize) -> Option<(usize, usize)> {
        if si >= s.len() {
            return None;
        }
        let (c, clen) = decode(&s[si..]);
        // Only a literal slash or period matches these.
        let special = (self.has(FNM_PATHNAME) && c == Ch::Valid(u32::from(b'/')))
            || self.leading_period(s, si);
        match p[pi] {
            b'?' => (!special && matches!(c, Ch::Valid(_))).then_some((1, clen)),
            b'[' => match self.bracket(p, pi + 1, c) {
                Some((end, m)) => (m && !special && matches!(c, Ch::Valid(_)))
                    .then_some((end - pi, clen)),
                // No closing bracket: the "[" is an ordinary character.
                None => (c == Ch::Valid(u32::from(b'['))).then_some((1, clen)),
            },
            b'\\' if !self.has(FNM_NOESCAPE) => {
                // A trailing backslash escapes nothing: no match, as on glibc.
                let (pc, plen) = decode(p.get(pi + 1..).filter(|r| !r.is_empty())?);
                self.same(pc, c).then_some((1 + plen, clen))
            }
            _ => {
                let (pc, plen) = decode(&p[pi..]);
                self.same(pc, c).then_some((plen, clen))
            }
        }
    }

    fn matches(&self, p: &[u8], s: &[u8]) -> bool {
        let (mut pi, mut si) = (0, 0);
        // Where to resume after the last "*": pattern and string positions.
        let mut star: Option<(usize, usize)> = None;
        loop {
            if pi < p.len() && p[pi] == b'*' {
                while pi < p.len() && p[pi] == b'*' {
                    pi += 1;
                }
                if self.leading_period(s, si) {
                    return false;
                }
                star = Some((pi, si));
                continue;
            }
            if pi < p.len() {
                if let Some((pa, sa)) = self.one(p, pi, s, si) {
                    pi += pa;
                    si += sa;
                    continue;
                }
            } else if si == s.len() {
                return true;
            }
            // Let the last "*" take one more character and try again. An
            // earlier "*" taking more can't do better.
            let Some((sp, ssi)) = star else {
                return false;
            };
            if ssi >= s.len() {
                return false;
            }
            let (c, clen) = decode(&s[ssi..]);
            if self.has(FNM_PATHNAME) && c == Ch::Valid(u32::from(b'/')) {
                return false;
            }
            star = Some((sp, ssi + clen));
            pi = sp;
            si = ssi + clen;
        }
    }
}

enum Elem {
    /// A character, which may start or end a range.
    Char(Ch),
    /// A class or equivalence class, already matched against the character.
    Matched(bool),
}

/// Whether `string` matches `pattern` under the `FNM_*` `flags`.
pub fn fnmatch(pattern: &[u8], string: &[u8], flags: i32, env: &Env) -> bool {
    Matcher { flags, env }.matches(pattern, string)
}
