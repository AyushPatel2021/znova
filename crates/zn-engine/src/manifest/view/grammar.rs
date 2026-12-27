//! The name grammars of the element policy (docs/decisions.md 4.4 part 5): a tag, a directive's
//! argument, an event, a `data-` or `aria-` suffix and an explicit id, each a pattern in
//! `packages/sdk/src/view-policy.json`, the one list both sides read. The SDK runs a pattern as
//! `new RegExp(`^(?:${pattern})$`)`; Rust runs the same text here, so neither side holds a copy.
//!
//! A pattern is a small subset of a regular expression, matched against the whole name: literal
//! characters, classes of characters and ranges (`[a-z0-9_]`), groups (`( )`), and `*`, `+` and `?`
//! after a character, a class or a group. Nothing else is taken (no `.`, `|`, `^`, `$`, `\`,
//! braces, negated classes or empty groups, and a `-` in a class only first, last or between the
//! two ends of a range), so a pattern this reader takes means the same in a browser's regular
//! expressions. It is compiled to a Thompson automaton and matched by stepping
//! every state at once: time linear in the name times the pattern, never backtracking.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Bytes of the longest name a grammar matches: a longer one matches none, so the matcher bounds
/// its own work whatever its caller passes (rule 18). Above every name the policy names (a tag, an
/// argument, an event, a suffix, an id of at most 63 bytes) and equal to the longest attribute
/// value a view holds.
pub const MAX_MATCH_BYTES: usize = super::MAX_VIEW_ATTR_BYTES;

/// A compiled name grammar.
#[derive(Clone, PartialEq, Eq)]
pub struct Grammar {
    pattern: String,
    program: Vec<Inst>,
}

/// Why a pattern is not in the subset: its text and the byte where the reader stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrammarError {
    pub pattern: String,
    pub at: usize,
    pub reason: &'static str,
}

impl fmt::Display for GrammarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the grammar {:?} at byte {}: {}",
            self.pattern, self.at, self.reason
        )
    }
}

impl std::error::Error for GrammarError {}

/// One instruction of the automaton.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Inst {
    /// Consume one character within one of the ranges.
    Chars(Vec<(char, char)>),
    /// Continue at both.
    Split(usize, usize),
    Jump(usize),
    Match,
}

/// A piece of the pattern: what one atom matches, before its repetition.
#[derive(Debug)]
enum Atom {
    Chars(Vec<(char, char)>),
    Group(Vec<(Atom, Repeat)>),
}

#[derive(Debug, Clone, Copy)]
enum Repeat {
    One,
    Optional,
    Any,
    Many,
}

impl Grammar {
    /// Compile `pattern`.
    ///
    /// # Errors
    /// A pattern outside the subset (module docs), with the byte where the reader stopped.
    pub fn new(pattern: &str) -> Result<Self, GrammarError> {
        let mut parser = Parser {
            pattern,
            chars: pattern.char_indices().peekable(),
        };
        let sequence = parser.sequence(false)?;
        if sequence.is_empty() {
            return Err(parser.error(0, "a grammar is never empty"));
        }
        let mut program = Vec::new();
        emit_sequence(&sequence, &mut program);
        program.push(Inst::Match);
        Ok(Self {
            pattern: pattern.to_owned(),
            program,
        })
    }

    /// The pattern as written.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Whether `name` matches the whole pattern; a name longer than [`MAX_MATCH_BYTES`] never does.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        if name.len() > MAX_MATCH_BYTES {
            return false;
        }
        // Four buffers per call, reused for every character.
        let states = self.program.len();
        let mut current = Vec::with_capacity(states);
        let mut next = Vec::with_capacity(states);
        let mut stack = Vec::with_capacity(states);
        let mut seen = vec![false; states];
        self.close(0, &mut current, &mut seen, &mut stack);
        for c in name.chars() {
            next.clear();
            seen.fill(false);
            for &pc in &current {
                if let Some(Inst::Chars(ranges)) = self.program.get(pc)
                    && ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi)
                {
                    self.close(pc + 1, &mut next, &mut seen, &mut stack);
                }
            }
            if next.is_empty() {
                return false;
            }
            std::mem::swap(&mut current, &mut next);
        }
        current
            .iter()
            .any(|&pc| matches!(self.program.get(pc), Some(Inst::Match)))
    }

    /// Adds `start` and every state reached from it without a character to `states`, once each.
    fn close(
        &self,
        start: usize,
        states: &mut Vec<usize>,
        seen: &mut [bool],
        stack: &mut Vec<usize>,
    ) {
        stack.clear();
        stack.push(start);
        while let Some(pc) = stack.pop() {
            let Some(mark) = seen.get_mut(pc) else {
                continue;
            };
            if *mark {
                continue;
            }
            *mark = true;
            match self.program.get(pc) {
                Some(Inst::Split(a, b)) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                Some(Inst::Jump(to)) => stack.push(*to),
                Some(Inst::Chars(_) | Inst::Match) => states.push(pc),
                None => {}
            }
        }
    }
}

impl fmt::Debug for Grammar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Grammar").field(&self.pattern).finish()
    }
}

impl Serialize for Grammar {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.pattern)
    }
}

impl<'de> Deserialize<'de> for Grammar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pattern = String::deserialize(deserializer)?;
        Self::new(&pattern).map_err(serde::de::Error::custom)
    }
}

/// Reads a pattern into atoms.
struct Parser<'a> {
    pattern: &'a str,
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
}

impl Parser<'_> {
    fn error(&self, at: usize, reason: &'static str) -> GrammarError {
        GrammarError {
            pattern: self.pattern.to_owned(),
            at,
            reason,
        }
    }

    /// Atoms up to the end, or up to the `)` that closes a group when `in_group`.
    fn sequence(&mut self, in_group: bool) -> Result<Vec<(Atom, Repeat)>, GrammarError> {
        let mut items = Vec::new();
        while let Some(&(at, c)) = self.chars.peek() {
            let atom = match c {
                ')' if in_group => break,
                '(' => {
                    self.chars.next();
                    let inner = self.sequence(true)?;
                    match self.chars.next() {
                        Some((_, ')')) if !inner.is_empty() => Atom::Group(inner),
                        Some((_, ')')) => return Err(self.error(at, "an empty group")),
                        _ => return Err(self.error(at, "a group is never closed")),
                    }
                }
                '[' => {
                    self.chars.next();
                    Atom::Chars(self.class(at)?)
                }
                ')' | ']' | '*' | '+' | '?' => {
                    return Err(self.error(at, "a character out of place"));
                }
                '.' | '|' | '^' | '$' | '\\' | '{' | '}' => {
                    return Err(self.error(at, "outside the grammar subset"));
                }
                _ => {
                    self.chars.next();
                    Atom::Chars(vec![(c, c)])
                }
            };
            let repeat = match self.chars.peek() {
                Some(&(_, '*')) => Repeat::Any,
                Some(&(_, '+')) => Repeat::Many,
                Some(&(_, '?')) => Repeat::Optional,
                _ => Repeat::One,
            };
            if !matches!(repeat, Repeat::One) {
                self.chars.next();
                if let Some(&(next, '*' | '+' | '?')) = self.chars.peek() {
                    return Err(self.error(next, "a repetition repeated"));
                }
            }
            items.push((atom, repeat));
        }
        Ok(items)
    }

    /// The ranges of a class, after its `[`, up to its `]`.
    fn class(&mut self, open: usize) -> Result<Vec<(char, char)>, GrammarError> {
        let mut ranges = Vec::new();
        loop {
            let Some((at, c)) = self.chars.next() else {
                return Err(self.error(open, "a class is never closed"));
            };
            match c {
                ']' if ranges.is_empty() => return Err(self.error(at, "an empty class")),
                ']' => return Ok(ranges),
                '^' if ranges.is_empty() => return Err(self.error(at, "a negated class")),
                '[' | '\\' => return Err(self.error(at, "outside the grammar subset")),
                '-' if ranges.is_empty() => ranges.push(('-', '-')),
                '-' if self.chars.peek().is_some_and(|&(_, next)| next == ']') => {
                    ranges.push(('-', '-'));
                }
                '-' => {
                    return Err(self.error(at, "a hyphen in a class is only first or last"));
                }
                _ => {
                    if let Some(&(_, '-')) = self.chars.peek() {
                        self.chars.next();
                        match self.chars.peek() {
                            Some(&(_, ']')) => {
                                ranges.push((c, c));
                                ranges.push(('-', '-'));
                            }
                            Some(&(end_at, end)) => {
                                self.chars.next();
                                if end == '-' {
                                    return Err(self.error(
                                        end_at,
                                        "a hyphen in a class is only first or last",
                                    ));
                                }
                                if end < c || matches!(end, '[' | '\\') {
                                    return Err(self.error(end_at, "a range out of order"));
                                }
                                ranges.push((c, end));
                            }
                            None => return Err(self.error(open, "a class is never closed")),
                        }
                    } else {
                        ranges.push((c, c));
                    }
                }
            }
        }
    }
}

/// Appends the instructions of `items`, in order.
fn emit_sequence(items: &[(Atom, Repeat)], program: &mut Vec<Inst>) {
    for (atom, repeat) in items {
        match repeat {
            Repeat::One => emit_atom(atom, program),
            Repeat::Optional => {
                let split = program.len();
                program.push(Inst::Split(split + 1, 0));
                emit_atom(atom, program);
                let after = program.len();
                program[split] = Inst::Split(split + 1, after);
            }
            Repeat::Any => {
                let split = program.len();
                program.push(Inst::Split(split + 1, 0));
                emit_atom(atom, program);
                program.push(Inst::Jump(split));
                let after = program.len();
                program[split] = Inst::Split(split + 1, after);
            }
            Repeat::Many => {
                let start = program.len();
                emit_atom(atom, program);
                let after = program.len() + 1;
                program.push(Inst::Split(start, after));
            }
        }
    }
}

fn emit_atom(atom: &Atom, program: &mut Vec<Inst>) {
    match atom {
        Atom::Chars(ranges) => program.push(Inst::Chars(ranges.clone())),
        Atom::Group(items) => emit_sequence(items, program),
    }
}

#[cfg(test)]
mod tests;
