//! Where a delete job resumes (`zn_cascade.cursor`, docs/decisions.md 2.2 "The delete job's
//! statements"): a typed [`Cursor`], written only through [`Cursor::encode`] and read only through
//! [`Cursor::decode`], so a job of any size resumes from a value of at most [`MAX_CURSOR_OCTETS`]
//! octets as Postgres prints it (`octet_length(cursor::text)`, the bound `sql-0023-cascade-walk`
//! checks). The walk's statements patch the keys `src`, `child`, `joined`, `found` and `escapees`
//! in place (`jsonb_set`), so those keys are always present in the phases that carry them.
//!
//! The phases, in the order a job moves through them: the walk ([`Walk`]), the re-walk's escapee
//! pages, the fence, the wait for the phase move, the check pass's phases (step 6 fills them), the
//! recount of an adopted job past its point of no return (step 7), and the clean-up of a refused
//! job with what it was refused for.

use serde_json::{Map, Number, Value as Json};

/// The most octets of a cursor as Postgres prints it (`octet_length(cursor::text)`): every
/// [`Cursor`] fits by construction but a [`Refusal`] whose texts are too long, which
/// [`Cursor::encode`] refuses.
pub const MAX_CURSOR_OCTETS: usize = 512;

/// A walk's place: the generation's first round `s0` (the rows it reaches at level `L >= 1` get
/// round `s0 + L - 1`, the roots keep 0), the level whose rows are the sources, the walk edge
/// (an index into the root model's walk edges, which the job's `edges` digest fixes), the keyset
/// inside that edge, the rows the generation inserted so far (`joined`: new members, which a
/// re-walk fences again), and the rows stamped at the level being produced (`found`; at a level's
/// start, before any of its edges ran, the rows the level before stamped, so none means the
/// generation ended).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Walk {
    pub s0: i64,
    pub level: i64,
    pub edge: u32,
    pub after: Option<After>,
    pub joined: i64,
    pub found: i64,
}

/// The keyset inside one walk edge: the last source and child read. A `child` of [`i64::MAX`]
/// means past every child of `src` (a page that read its sources but found nothing past them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct After {
    pub src: i64,
    pub child: i64,
}

/// A refused or finished job's clean-up: its work rows, then its value rows, then kept until its
/// retention ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clean {
    Work,
    Value,
    Kept,
}

/// What a job was refused for, kept for the jobs route (step 6, `ZN-H422`): the model, the logic
/// constraint and the constraint's own message, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub model: String,
    pub constraint: String,
    pub message: String,
}

/// Where a delete job resumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    /// Walking a generation ([`Walk`]).
    Walk(Walk),
    /// A re-walk's escapee pages: the rows of the job with `0 < round < s0` go, `escapees` so far;
    /// `joined` is what the re-walk inserted (more than none fences again).
    Escape { s0: i64, joined: i64, escapees: i64 },
    /// Waiting for the fence (`zn_cascade.fence_xid`).
    Fence,
    /// Waiting for the move into `checking`.
    Await,
    /// The check pass (step 6): clearing the job's values before the phase move.
    Clear,
    /// The check pass (step 6): counting what refers to the members.
    Zero,
    /// The check pass (step 6): recompute round `k`.
    Round { k: i64 },
    /// The check pass (step 6): the logic constraints of the rows it recomputed.
    Constraint,
    /// The check pass (step 6): done, the job may pass its point of no return.
    Checked,
    /// Adopted past its point of no return: recount what refers to what remains first (step 7).
    Recount,
    /// Refused (or done): its clean-up, and what it was refused for when step 6 knows it.
    Refused {
        refusal: Option<Refusal>,
        clean: Clean,
    },
}

/// Why a cursor cannot be written or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorError {
    /// Above [`MAX_CURSOR_OCTETS`] as Postgres prints it (the octets it would take).
    TooLong(usize),
    /// Not a cursor this release writes (`why` says what is wrong).
    Malformed(&'static str),
}

impl std::fmt::Display for CursorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong(n) => write!(
                f,
                "a delete job's cursor of {n} octets is above {MAX_CURSOR_OCTETS}"
            ),
            Self::Malformed(why) => write!(f, "a delete job's cursor is malformed: {why}"),
        }
    }
}

impl std::error::Error for CursorError {}

impl Cursor {
    /// Where a new job starts: generation 1 (round 1) from the roots.
    #[must_use]
    pub fn start() -> Self {
        Self::walk_from(1)
    }

    /// A generation from the roots whose first round is `s0`.
    #[must_use]
    pub fn walk_from(s0: i64) -> Self {
        Self::Walk(Walk {
            s0,
            level: 0,
            edge: 0,
            after: None,
            joined: 0,
            found: 0,
        })
    }

    /// The phase's name, as stored (`p`).
    #[must_use]
    pub fn phase(&self) -> &'static str {
        match self {
            Self::Walk(_) => "walk",
            Self::Escape { .. } => "escape",
            Self::Fence => "fence",
            Self::Await => "await",
            Self::Clear => "clear",
            Self::Zero => "zero",
            Self::Round { .. } => "round",
            Self::Constraint => "constraint",
            Self::Checked => "checked",
            Self::Recount => "recount",
            Self::Refused { .. } => "refused",
        }
    }

    /// The `jsonb` value to store.
    ///
    /// # Errors
    /// [`CursorError::TooLong`] above [`MAX_CURSOR_OCTETS`] (only a [`Refusal`] with long texts).
    pub fn encode(&self) -> Result<Json, CursorError> {
        let mut m = Map::new();
        m.insert("p".to_owned(), Json::from(self.phase()));
        match self {
            Self::Walk(w) => {
                put(&mut m, "s0", w.s0);
                put(&mut m, "level", w.level);
                put(&mut m, "edge", i64::from(w.edge));
                put(&mut m, "joined", w.joined);
                put(&mut m, "found", w.found);
                let (src, child) = w
                    .after
                    .map_or((Json::Null, Json::Null), |a| (a.src.into(), a.child.into()));
                m.insert("src".to_owned(), src);
                m.insert("child".to_owned(), child);
            }
            Self::Escape {
                s0,
                joined,
                escapees,
            } => {
                put(&mut m, "s0", *s0);
                put(&mut m, "joined", *joined);
                put(&mut m, "escapees", *escapees);
            }
            Self::Round { k } => put(&mut m, "k", *k),
            Self::Refused { refusal, clean } => {
                let clean = match clean {
                    Clean::Work => "work",
                    Clean::Value => "value",
                    Clean::Kept => "kept",
                };
                m.insert("clean".to_owned(), Json::from(clean));
                if let Some(r) = refusal {
                    m.insert("model".to_owned(), Json::from(r.model.as_str()));
                    m.insert("constraint".to_owned(), Json::from(r.constraint.as_str()));
                    m.insert("message".to_owned(), Json::from(r.message.as_str()));
                }
            }
            Self::Fence
            | Self::Await
            | Self::Clear
            | Self::Zero
            | Self::Constraint
            | Self::Checked
            | Self::Recount => {}
        }
        let json = Json::Object(m);
        let octets = printed_octets(&json);
        if octets > MAX_CURSOR_OCTETS {
            return Err(CursorError::TooLong(octets));
        }
        Ok(json)
    }

    /// The cursor a stored value holds.
    ///
    /// # Errors
    /// [`CursorError::TooLong`] above [`MAX_CURSOR_OCTETS`]; [`CursorError::Malformed`] for any
    /// other shape than [`Cursor::encode`] writes (an unknown phase or key, a missing key, a value
    /// of another type).
    pub fn decode(json: &Json) -> Result<Self, CursorError> {
        let octets = printed_octets(json);
        if octets > MAX_CURSOR_OCTETS {
            return Err(CursorError::TooLong(octets));
        }
        let Json::Object(m) = json else {
            return Err(CursorError::Malformed("not an object"));
        };
        let phase = m
            .get("p")
            .and_then(Json::as_str)
            .ok_or(CursorError::Malformed("no phase"))?;
        let int = |k: &str| {
            m.get(k)
                .and_then(Json::as_i64)
                .ok_or(CursorError::Malformed("an integer key is missing"))
        };
        let (cursor, keys): (Self, &[&str]) = match phase {
            "walk" => {
                let after = match (m.get("src"), m.get("child")) {
                    (Some(Json::Null), Some(Json::Null)) => None,
                    (Some(_), Some(_)) => Some(After {
                        src: int("src")?,
                        child: int("child")?,
                    }),
                    _ => return Err(CursorError::Malformed("a walk keyset is missing")),
                };
                let edge = u32::try_from(int("edge")?)
                    .map_err(|_| CursorError::Malformed("a walk edge is out of range"))?;
                let walk = Walk {
                    s0: int("s0")?,
                    level: int("level")?,
                    edge,
                    after,
                    joined: int("joined")?,
                    found: int("found")?,
                };
                (
                    Self::Walk(walk),
                    &["s0", "level", "edge", "src", "child", "joined", "found"],
                )
            }
            "escape" => (
                Self::Escape {
                    s0: int("s0")?,
                    joined: int("joined")?,
                    escapees: int("escapees")?,
                },
                &["s0", "joined", "escapees"],
            ),
            "fence" => (Self::Fence, &[]),
            "await" => (Self::Await, &[]),
            "clear" => (Self::Clear, &[]),
            "zero" => (Self::Zero, &[]),
            "round" => (Self::Round { k: int("k")? }, &["k"]),
            "constraint" => (Self::Constraint, &[]),
            "checked" => (Self::Checked, &[]),
            "recount" => (Self::Recount, &[]),
            "refused" => refused(m)?,
            _ => return Err(CursorError::Malformed("an unknown phase")),
        };
        if m.len() != keys.len() + 1 || !keys.iter().all(|k| m.contains_key(*k)) {
            return Err(CursorError::Malformed("an unknown key"));
        }
        Ok(cursor)
    }
}

/// `m[k] = v`, an integer.
fn put(m: &mut Map<String, Json>, k: &str, v: i64) {
    m.insert(k.to_owned(), Json::Number(Number::from(v)));
}

/// A refused job's cursor and the keys it holds.
fn refused(m: &Map<String, Json>) -> Result<(Cursor, &'static [&'static str]), CursorError> {
    let clean = match m.get("clean").and_then(Json::as_str) {
        Some("work") => Clean::Work,
        Some("value") => Clean::Value,
        Some("kept") => Clean::Kept,
        _ => return Err(CursorError::Malformed("an unknown clean-up step")),
    };
    let text = |k: &str| {
        m.get(k)
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or(CursorError::Malformed("a refusal text is missing"))
    };
    if m.contains_key("model") {
        let refusal = Refusal {
            model: text("model")?,
            constraint: text("constraint")?,
            message: text("message")?,
        };
        let cursor = Cursor::Refused {
            refusal: Some(refusal),
            clean,
        };
        Ok((cursor, &["clean", "model", "constraint", "message"]))
    } else {
        let cursor = Cursor::Refused {
            refusal: None,
            clean,
        };
        Ok((cursor, &["clean"]))
    }
}

/// The octets of `json` as Postgres prints a `jsonb` (`jsonb_out`): JSON with `": "` after every
/// key and `", "` between members, strings escaped as serde escapes them (`"`, `\`, the short
/// escapes and `\u00XX` for the other control characters; every other character as its UTF-8
/// octets), integers as their digits. The key order differs, the length does not.
#[must_use]
pub fn printed_octets(json: &Json) -> usize {
    match json {
        Json::Null => 4,
        Json::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Json::Number(n) => n.to_string().len(),
        Json::String(s) => string_octets(s),
        Json::Array(items) => {
            2 + items.iter().map(printed_octets).sum::<usize>() + 2 * items.len().saturating_sub(1)
        }
        Json::Object(m) => {
            2 + m
                .iter()
                .map(|(k, v)| string_octets(k) + 2 + printed_octets(v))
                .sum::<usize>()
                + 2 * m.len().saturating_sub(1)
        }
    }
}

/// The octets of a JSON string, quotes included, as `jsonb_out` escapes it.
fn string_octets(s: &str) -> usize {
    2 + s
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            c if u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

#[cfg(test)]
mod tests;
