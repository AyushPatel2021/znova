//! Verifying a tenant's chain (docs/decisions.md 7.7 "Verification", "Anchors"): `zn audit verify`.
//!
//! On the application role under row-level security, in one `REPEATABLE READ` snapshot, so writers
//! appending meanwhile cause no false break: the head and every record are read as of one moment.
//! The walk goes by `(at, seq)` keyset pages of [`VerifyPage`] rows, one statement each, and stops at
//! the first break. Each row: `seq` is one more than the row before it; its `prev_hash` is the row
//! before's `hash` (32 zero bytes before seq 1); its hash recomputes from its own fields; its body is
//! printable ASCII JSON whose `kind`, `actor`, `via` and `subject` equal the columns; its time is not
//! after the statement's. The last row must be the head, so a removed or added row at the end breaks
//! too. The chain must start at seq 1 (32 zero bytes before it), or at the record after the one a drop
//! record names: retention writes one (`audit.drop`, with the last dropped `seq` and hash) in the
//! chain before a month goes, and the first kept row's `seq` and `prev_hash` must match one of them.
//! Any other first kept row past seq 1, or no row while the head counts some, is a break (`ZN-A578`),
//! so removing the start of a chain is found. A
//! whole tail rewritten by someone who can write the tables (the database owner) only an anchor
//! shipped off the host shows ([`Anchor`]); an anchor older than the first kept row is retired only
//! when its time is before the retention cutoff, else it is a break. A break reports its `seq`, time
//! and code, never the body. Nothing hashes in Rust.
//!
//! Round trips: `BEGIN` (with the tenant), one statement per page (the head read inside it), and the
//! `ROLLBACK`; a chain of up to one page costs three.

use std::fmt;
use std::time::Duration;

use super::AuditError;
use crate::db::{Db, Fixed, Item, Opening, Wave};
use crate::query::{Statement, TenantId, Value};

/// How many records one verification statement reads: `ZN_AUDIT_VERIFY_PAGE`, 10,000 by default,
/// 100 to 100,000 (rule 18). The walk is never capped: it pages to the end of the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VerifyPage(u32);

impl VerifyPage {
    pub const VAR: &'static str = "ZN_AUDIT_VERIFY_PAGE";
    pub const MIN: u32 = 100;
    pub const MAX: u32 = 100_000;
    pub const DEFAULT: Self = Self(10_000);

    /// # Errors
    /// `ZN-A566` outside [`VerifyPage::MIN`] to [`VerifyPage::MAX`].
    pub fn new(rows: u32) -> Result<Self, AuditError> {
        if (Self::MIN..=Self::MAX).contains(&rows) {
            Ok(Self(rows))
        } else {
            Err(AuditError::VerifyPage {
                given: rows.to_string(),
            })
        }
    }

    /// # Errors
    /// `ZN-A566`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, AuditError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| Self::new(n).ok())
            .ok_or(AuditError::VerifyPage { given })
    }

    /// From the environment through `get` (unset: [`VerifyPage::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-A566`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, AuditError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for VerifyPage {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The statement timeout of each verification page: `ZN_AUDIT_VERIFY_STATEMENT_MS`, 60,000 by
/// default, 1,000 to 3,600,000 (rule 18: every await that leaves the process has a timeout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VerifyStatement(Duration);

impl VerifyStatement {
    pub const VAR: &'static str = "ZN_AUDIT_VERIFY_STATEMENT_MS";
    pub const MIN_MS: u64 = 1_000;
    pub const MAX_MS: u64 = 3_600_000;
    pub const DEFAULT: Self = Self(Duration::from_millis(60_000));

    /// # Errors
    /// `ZN-A567`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, AuditError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .filter(|ms| (Self::MIN_MS..=Self::MAX_MS).contains(ms))
            .map(|ms| Self(Duration::from_millis(ms)))
            .ok_or(AuditError::VerifyStatement { given })
    }

    /// From the environment through `get` (unset: [`VerifyStatement::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-A567`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, AuditError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for VerifyStatement {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A whole number written with decimal digits only, surrounding white space ignored.
pub(crate) fn whole(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

/// `bytes` as a `bytea` text parameter (`\x` and lowercase hex: ASCII, so no client encoding
/// changes it).
pub(crate) fn hex(bytes: &[u8]) -> Value {
    Value::Text(format!("\\x{}", lower_hex(bytes)))
}

pub(crate) fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 * bytes.len());
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// 32 bytes from 64 hex digits; `None` for anything else.
pub(crate) fn unhex32(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let nibble = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let mut out = [0_u8; 32];
    let (pairs, _) = digits.as_chunks::<2>();
    for (slot, [hi, lo]) in out.iter_mut().zip(pairs) {
        *slot = (nibble(*hi)? << 4) | nibble(*lo)?;
    }
    Some(out)
}

/// The end of a tenant's chain: how many records it has had and the last one's hash (32 zero bytes
/// while it has none).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub seq: i64,
    pub hash: [u8; 32],
}

impl fmt::Debug for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Head")
            .field("seq", &self.seq)
            .field("hash", &lower_hex(&self.hash))
            .finish()
    }
}

/// How a chain broke (each its code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Break {
    /// `ZN-A568`: the record's hash does not recompute from its fields: a field or the body was
    /// changed.
    Hash,
    /// `ZN-A569`: its `prev_hash` is not the record before's hash: a record was removed, inserted
    /// or reordered, or a hash was changed.
    Link,
    /// `ZN-A570`: its `seq` is not one more than the record before's.
    Gap,
    /// `ZN-A571`: its body is no printable ASCII JSON, or a column disagrees with the body.
    Column,
    /// `ZN-A572`: the last record is not the head: a record at the end was removed or added, or the
    /// head was changed.
    Head,
    /// `ZN-A573`: the record's time is after the database's clock (the clock went back after a
    /// forward jump).
    Future,
    /// `ZN-A574`: the chain does not pass through the anchor: a tail shipped off the host was
    /// rewritten or cut.
    Anchor,
    /// `ZN-A578`: the chain does not start at seq 1 nor right after a drop record's last dropped
    /// record: its first records were removed.
    Start,
}

impl Break {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Hash => "ZN-A568",
            Self::Link => "ZN-A569",
            Self::Gap => "ZN-A570",
            Self::Column => "ZN-A571",
            Self::Head => "ZN-A572",
            Self::Future => "ZN-A573",
            Self::Anchor => "ZN-A574",
            Self::Start => "ZN-A578",
        }
    }

    fn of(text: &str) -> Option<Self> {
        Some(match text {
            "hash" => Self::Hash,
            "link" => Self::Link,
            "gap" => Self::Gap,
            "body" | "column" => Self::Column,
            "future" => Self::Future,
            _ => return None,
        })
    }

    fn why(self) -> &'static str {
        match self {
            Self::Hash => "the record's hash does not recompute from its fields",
            Self::Link => "its prev_hash is not the hash of the record before it",
            Self::Gap => "its seq is not one more than the record before it",
            Self::Column => "its body is no record or a column disagrees with it",
            Self::Head => "the last record is not the tenant's audit head",
            Self::Future => "its time is after the database's clock",
            Self::Anchor => "the chain does not pass through the anchor",
            Self::Start => {
                "the chain does not start at seq 1 nor after a drop record: its first records are \
                 missing"
            }
        }
    }
}

/// The first break of a chain: where, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub seq: i64,
    /// The record's time (RFC 3339), when there is a record at `seq`.
    pub at: Option<String>,
    pub why: Break,
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: broken at seq {}", self.why.code(), self.seq)?;
        if let Some(at) = &self.at {
            write!(f, " ({at})")?;
        }
        write!(f, ": {}", self.why.why())
    }
}

/// A tenant's head as `zn maintain` writes it to stdout for the operator to ship off the database
/// host (one JSON line; docs/decisions.md 7.7 "Anchors"). Metadata only: a tenant id and how many
/// records it has, never row data.
#[derive(Clone, PartialEq, Eq)]
pub struct Anchor {
    pub tenant: TenantId,
    pub seq: i64,
    pub hash: [u8; 32],
    /// The head's time (`last_at`) in UTC, `YYYY-MM-DDTHH:MM:SS.ffffffZ`: an anchor whose records
    /// are gone is retired only when this is before the retention cutoff.
    pub at: String,
}

impl fmt::Debug for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line())
    }
}

/// The mark of an anchor line, so a line of anything else is never read as one.
const ANCHOR_MARK: &str = "zn-audit/1";

/// The longest line [`Anchor::parse`] reads (an anchor is about 170 bytes).
pub const ANCHOR_LINE_MAX: usize = 1_024;

impl Anchor {
    /// `{"anchor":"zn-audit/1","at":"<UTC time>","hash":"<64 hex>","seq":<n>,"tenant":<id>}`.
    #[must_use]
    pub fn line(&self) -> String {
        serde_json::json!({
            "anchor": ANCHOR_MARK,
            "at": self.at,
            "tenant": self.tenant.0,
            "seq": self.seq,
            "hash": lower_hex(&self.hash),
        })
        .to_string()
    }

    /// An anchor from its line.
    ///
    /// # Errors
    /// `ZN-A575` for anything but one [`Anchor::line`] wrote.
    pub fn parse(line: &str) -> Result<Self, AuditError> {
        let refuse = |why: &str| AuditError::AnchorLine(why.to_owned());
        if line.len() > ANCHOR_LINE_MAX {
            return Err(refuse("it is longer than an anchor"));
        }
        let doc: serde_json::Value =
            serde_json::from_str(line.trim()).map_err(|_| refuse("it is not JSON"))?;
        if doc.get("anchor").and_then(serde_json::Value::as_str) != Some(ANCHOR_MARK) {
            return Err(refuse("it lacks \"anchor\":\"zn-audit/1\""));
        }
        let tenant = doc
            .get("tenant")
            .and_then(serde_json::Value::as_i64)
            .filter(|t| *t >= 1)
            .ok_or_else(|| refuse("its tenant is no id"))?;
        let seq = doc
            .get("seq")
            .and_then(serde_json::Value::as_i64)
            .filter(|s| *s >= 0)
            .ok_or_else(|| refuse("its seq is no count"))?;
        let hash = doc
            .get("hash")
            .and_then(serde_json::Value::as_str)
            .and_then(unhex32)
            .ok_or_else(|| refuse("its hash is not 64 hex digits"))?;
        let at = doc
            .get("at")
            .and_then(serde_json::Value::as_str)
            .filter(|at| utc_micros(at))
            .ok_or_else(|| refuse("its at is no UTC time YYYY-MM-DDTHH:MM:SS.ffffffZ"))?;
        Ok(Self {
            tenant: TenantId(tenant),
            seq,
            hash,
            at: at.to_owned(),
        })
    }
}

/// Whether `text` is a UTC time written `YYYY-MM-DDTHH:MM:SS.ffffffZ`, the one form anchors use, so
/// two of them, and a cutoff, compare as text.
fn utc_micros(text: &str) -> bool {
    const SHAPE: &[u8; 27] = b"dddd-dd-ddTdd:dd:dd.ddddddZ";
    let bytes = text.as_bytes();
    bytes.len() == SHAPE.len()
        && bytes.iter().zip(SHAPE).all(|(b, s)| match s {
            b'd' => b.is_ascii_digit(),
            other => b == other,
        })
}

/// The first instant of `month` in the anchors' form: anchors older than it may be past retention.
#[must_use]
pub(super) fn cutoff(month: crate::partition::Month) -> String {
    format!(
        "{:04}-{:02}-01T00:00:00.000000Z",
        month.year(),
        month.month()
    )
}

/// What checking an anchor found, when the chain passes (a chain that does not is a [`Broken`]
/// with [`Break::Anchor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorCheck {
    /// The record at the anchor's `seq` has its hash.
    Passed,
    /// The anchor is older than the first kept record and its time is before the retention cutoff:
    /// retention dropped its month, so it is retired.
    Retired,
}

/// The outcome of one tenant's verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub tenant: TenantId,
    /// How many records were checked (from the first kept one).
    pub records: u64,
    /// The first kept record's `seq` (none while the chain holds no record).
    pub first: Option<i64>,
    pub head: Head,
    /// The first break; `None` when the whole chain holds.
    pub broken: Option<Broken>,
    /// What the anchor check found, when an anchor was given and the chain did not break first.
    pub anchor: Option<AnchorCheck>,
}

/// One page of the walk: `$1` the tenant, `$2`/`$3` the keyset after which it starts (null for the
/// first page), `$4` the page size, `$5`/`$6` the hash and `seq` of the record before it (null for
/// the first page: the first kept record is trusted), `$7` an anchor's `seq` (or null). One row:
/// 0 records read, 1 2 3 the last one's `seq`, time and hash (hex), 4 5 6 the first break's `seq`,
/// time and kind, 7 8 the head's `seq` and hash (hex; null without a head), 9 the page's first
/// `seq`, 10 the hash (hex) of the record at `$7` when the page holds it, 11 on the first page
/// (`$2` null) whether a drop record of the chain names the record before the first one read: its
/// `seq` minus one and its `prev_hash`, with the first one read not before the drop record's
/// `before` (null on a later page or without records). The drop record is looked for from the
/// first record's time on, so the `(tenant_id, kind, at, seq)` index bounds the search.
///
/// A body is parsed only past the checks before it, each `CASE` branch guarding the next, so a
/// damaged body is a break rather than an error: a NUL byte keeps it from being read as text at
/// all, and `LATIN1` maps every other byte to one character, so no conversion can fail.
const PAGE: &str = "WITH h AS MATERIALIZED (SELECT x.seq, x.hash FROM zn_audit_head AS x \
     WHERE x.tenant_id = $1::int8), \
     p AS MATERIALIZED (SELECT a.at, a.seq, a.kind, a.actor, a.via, a.subject, a.body, a.prev_hash, \
     a.hash FROM zn_audit AS a WHERE a.tenant_id = $1::int8 \
     AND ($2::timestamptz IS NULL OR (a.at, a.seq) > ($2::timestamptz, $3::int8)) \
     ORDER BY a.at, a.seq LIMIT $4::int4), \
     w AS (SELECT p.*, coalesce(lag(p.seq) OVER o, $6::int8) AS lseq, \
     coalesce(lag(p.hash) OVER o, $5::bytea) AS lhash, \
     CASE WHEN position(decode('00', 'hex') IN p.body) = 0 THEN convert_from(p.body, 'LATIN1') END \
     AS txt FROM p WINDOW o AS (ORDER BY p.at, p.seq)), \
     v AS (SELECT w.at, w.seq, w.hash, CASE \
     WHEN w.lseq IS NOT NULL AND w.seq <> w.lseq + 1 THEN 'gap' \
     WHEN w.lseq IS NOT NULL AND w.prev_hash <> w.lhash THEN 'link' \
     WHEN w.lseq IS NULL AND w.seq = 1 AND w.prev_hash <> decode(repeat('00', 32), 'hex') THEN 'link' \
     WHEN zn_audit_hash($1::int8, w.seq, w.at, w.body, w.prev_hash) <> w.hash THEN 'hash' \
     WHEN w.txt IS NULL OR w.txt ~ '[^ -~]' OR NOT pg_input_is_valid(w.txt, 'jsonb') THEN 'body' \
     WHEN jsonb_typeof(w.txt::jsonb) IS DISTINCT FROM 'object' THEN 'body' \
     WHEN jsonb_typeof(w.txt::jsonb -> 'kind') IS DISTINCT FROM 'string' \
     OR (w.txt::jsonb ->> 'kind') IS DISTINCT FROM w.kind \
     OR jsonb_typeof(w.txt::jsonb -> 'via') IS DISTINCT FROM 'string' \
     OR (w.txt::jsonb ->> 'via') IS DISTINCT FROM w.via \
     OR (w.txt::jsonb ->> 'subject') IS DISTINCT FROM w.subject \
     OR jsonb_typeof(w.txt::jsonb -> 'actor') NOT IN ('null', 'number') \
     OR (w.txt::jsonb ->> 'actor') IS DISTINCT FROM w.actor::text THEN 'column' \
     WHEN w.at > clock_timestamp() THEN 'future' END AS broken FROM w) \
     SELECT (SELECT count(*) FROM v), l.seq, l.at, encode(l.hash, 'hex'), b.seq, b.at, b.broken, \
     (SELECT h.seq FROM h), (SELECT encode(h.hash, 'hex') FROM h), \
     (SELECT v.seq FROM v ORDER BY v.at, v.seq LIMIT 1), \
     (SELECT encode(v.hash, 'hex') FROM v WHERE v.seq = $7::int8 LIMIT 1), \
     (SELECT EXISTS (SELECT 1 FROM zn_audit AS d CROSS JOIN LATERAL (SELECT CASE \
     WHEN position(decode('00', 'hex') IN d.body) = 0 \
     AND pg_input_is_valid(convert_from(d.body, 'LATIN1'), 'jsonb') \
     THEN convert_from(d.body, 'LATIN1')::jsonb END AS doc) AS j \
     WHERE d.tenant_id = $1::int8 AND d.kind = 'audit.drop' AND d.at >= f.at AND d.seq >= f.seq \
     AND j.doc @> jsonb_build_object('detail', \
     jsonb_build_object('through_seq', f.seq - 1, 'through_hash', encode(f.prev_hash, 'hex'))) \
     AND (CASE WHEN pg_input_is_valid(j.doc #>> '{detail,before}', 'timestamptz') \
     THEN (j.doc #>> '{detail,before}')::timestamptz <= f.at END)) \
     FROM (SELECT p.at, p.seq, p.prev_hash FROM p ORDER BY p.at, p.seq LIMIT 1) AS f \
     WHERE $2::timestamptz IS NULL) \
     FROM (SELECT 1) AS one \
     LEFT JOIN LATERAL (SELECT v.seq, v.at, v.hash FROM v ORDER BY v.at DESC, v.seq DESC LIMIT 1) \
     AS l ON true \
     LEFT JOIN LATERAL (SELECT v.seq, v.at, v.broken FROM v WHERE v.broken IS NOT NULL \
     ORDER BY v.at, v.seq LIMIT 1) AS b ON true";

/// Where the next page starts and what came before it.
#[derive(Clone, Default)]
pub(super) struct Cursor {
    pub(super) after: Option<(String, i64)>,
    pub(super) prev_hash: Option<[u8; 32]>,
}

pub(super) fn page_statement(
    tenant: TenantId,
    cursor: &Cursor,
    rows: u32,
    anchor: Option<i64>,
) -> Fixed {
    let (at, seq) = cursor
        .after
        .as_ref()
        .map_or((None, None), |(at, seq)| (Some(at.clone()), Some(*seq)));
    Fixed {
        tenant,
        statement: Statement {
            sql: PAGE.to_owned(),
            params: vec![
                Some(Value::Int(tenant.0)),
                at.map(Value::Timestamp),
                seq.map(Value::Int),
                Some(Value::Int(i64::from(rows))),
                cursor.prev_hash.as_ref().map(|h| hex(h)),
                seq.map(Value::Int),
                anchor.map(Value::Int),
            ],
        },
        rows: true,
        what: "audit verify page",
        audit: None,
    }
}

/// One page's answer.
#[derive(Default)]
pub(super) struct Page {
    pub(super) rows: u64,
    pub(super) last: Option<(i64, String, [u8; 32])>,
    pub(super) broken: Option<Broken>,
    pub(super) head: Option<Head>,
    pub(super) first: Option<i64>,
    pub(super) anchor_hash: Option<[u8; 32]>,
    /// The first page's: a drop record names the record before the first one read.
    pub(super) bound: bool,
}

pub(super) fn decode_page(row: &[Option<Value>]) -> Result<Page, AuditError> {
    let shape = |what: &str| {
        AuditError::Read(crate::DbError::Decode(format!(
            "an audit verification page answered no {what}"
        )))
    };
    let int = |i: usize| match row.get(i) {
        Some(Some(Value::Int(n))) => Ok(Some(*n)),
        Some(None) => Ok(None),
        _ => Err(shape("integer")),
    };
    let text = |i: usize| match row.get(i) {
        Some(Some(Value::Text(t) | Value::Timestamp(t))) => Ok(Some(t.clone())),
        Some(None) => Ok(None),
        _ => Err(shape("text")),
    };
    let hash = |i: usize| -> Result<Option<[u8; 32]>, AuditError> {
        text(i)?
            .map(|t| unhex32(&t).ok_or_else(|| shape("hash")))
            .transpose()
    };
    let rows = int(0)?.and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
    let last = match (int(1)?, text(2)?, hash(3)?) {
        (Some(seq), Some(at), Some(h)) => Some((seq, at, h)),
        (None, None, None) => None,
        _ => return Err(shape("last record")),
    };
    let broken = match (int(4)?, text(5)?, text(6)?) {
        (Some(seq), at, Some(kind)) => Some(Broken {
            seq,
            at,
            why: Break::of(&kind).ok_or_else(|| shape("break kind"))?,
        }),
        (None, _, None) => None,
        _ => return Err(shape("break")),
    };
    let head = match (int(7)?, hash(8)?) {
        (Some(seq), Some(hash)) => Some(Head { seq, hash }),
        (None, None) => None,
        _ => return Err(shape("head")),
    };
    let bound = match row.get(11) {
        Some(Some(Value::Bool(b))) => *b,
        Some(None) => false,
        _ => return Err(shape("drop binding")),
    };
    Ok(Page {
        rows,
        last,
        broken,
        head,
        first: int(9)?,
        anchor_hash: hash(10)?,
        bound,
    })
}

/// Verifies `tenant`'s chain on `db` (the application role) in one snapshot, paging by `page`, each
/// page bounded by `statement`, and checks it passes through `anchor` when one is given (an anchor of
/// another tenant is refused, `ZN-A575`); `keep` (`ZN_AUDIT_KEEP_MONTHS`) sets the cutoff before which
/// an anchor whose records are gone is retired rather than broken.
///
/// # Errors
/// `ZN-A561` when the tenant has no head, `ZN-A576` when the chain cannot be read (a page past its
/// timeout included), `ZN-A575`.
pub async fn verify(
    db: &Db,
    tenant: TenantId,
    page: VerifyPage,
    statement: VerifyStatement,
    keep: crate::partition::KeepMonths,
    anchor: Option<&Anchor>,
) -> Result<Verified, AuditError> {
    if anchor.is_some_and(|a| a.tenant != tenant) {
        return Err(AuditError::AnchorLine(format!(
            "it is the anchor of another tenant than {}",
            tenant.0
        )));
    }
    let opening = Opening {
        statement: Some(statement.get()),
        lock: None,
        ..Opening::default()
    };
    let tx = db
        .snapshot(tenant, opening)
        .await
        .map_err(AuditError::Read)?;
    let cutoff = cutoff(crate::partition::Month::now().minus(keep.get()));
    let walked = walk(&tx, tenant, page, anchor, &cutoff).await;
    let ended = tx.rollback().await;
    let verified = walked?;
    ended.map_err(AuditError::Read)?;
    Ok(verified)
}

async fn walk(
    tx: &crate::Tx,
    tenant: TenantId,
    page: VerifyPage,
    anchor: Option<&Anchor>,
    cutoff: &str,
) -> Result<Verified, AuditError> {
    let mut cursor = Cursor::default();
    let mut records = 0_u64;
    let mut first = None;
    let mut anchor_hash = None;
    let mut bound = false;
    let mut last: Option<(i64, String, [u8; 32])> = None;
    let head = loop {
        let mut wave = Wave::new();
        wave.push(Item::Fixed(page_statement(
            tenant,
            &cursor,
            page.get(),
            anchor.map(|a| a.seq),
        )));
        let answers = tx.send(wave).await.map_err(|e| AuditError::Read(e.error))?;
        let row = match answers.get(0) {
            Some(crate::Answer::Rows(rows)) => rows.first().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        let found = decode_page(&row)?;
        let head = found.head.ok_or(AuditError::MissingHead)?;
        records += found.rows;
        first = first.or(found.first);
        anchor_hash = anchor_hash.or(found.anchor_hash);
        bound |= found.bound;
        if let Some(broken) = found.broken {
            return Ok(Verified {
                tenant,
                records,
                first,
                head,
                broken: Some(broken),
                anchor: None,
            });
        }
        if found.last.is_some() {
            last.clone_from(&found.last);
        }
        // A full page may be followed by more, records past the head included (which break it).
        if found.rows < u64::from(page.get()) {
            break head;
        }
        if let Some((seq, at, hash)) = found.last {
            cursor = Cursor {
                after: Some((at, seq)),
                prev_hash: Some(hash),
            };
        }
    };
    let broken = match &last {
        Some((seq, at, hash)) if *seq != head.seq || *hash != head.hash => Some(Broken {
            seq: *seq,
            at: Some(at.clone()),
            why: Break::Head,
        }),
        // No record: a chain with none yet ends in 32 zero bytes (one that counts records but holds
        // none breaks at its start, below).
        None if head.seq == 0 && head.hash != [0; 32] => Some(Broken {
            seq: 0,
            at: None,
            why: Break::Head,
        }),
        _ => None,
    };
    if broken.is_some() {
        return Ok(Verified {
            tenant,
            records,
            first,
            head,
            broken,
            anchor: None,
        });
    }
    let (mut broken, checked) = match anchor {
        None => (None, None),
        Some(a) => match check_anchor(a, &head, first, anchor_hash, cutoff) {
            Ok(found) => (None, Some(found)),
            Err(broken) => (Some(broken), None),
        },
    };
    // The start of the chain: a first kept record past seq 1 must bind to a drop record (its `seq`
    // and `prev_hash`), or it is a break, as is no record while the head counts some.
    if broken.is_none()
        && (first.is_some_and(|f| f > 1 && !bound) || (first.is_none() && head.seq > 0))
    {
        broken = Some(Broken {
            seq: 1,
            at: None,
            why: Break::Start,
        });
    }
    Ok(Verified {
        tenant,
        records,
        first,
        head,
        broken,
        anchor: checked,
    })
}

/// Whether the chain passes through `anchor`, given the walk's head, first kept `seq`, the hash it
/// found at the anchor's `seq` and the retention `cutoff` ([`cutoff`]): an anchor older than the
/// first kept record is retired only when its time is before the cutoff, since only then may
/// retention have dropped its records; otherwise they were removed, which breaks it. A retired
/// anchor passes only when the first kept record binds to a drop record too (the start check).
pub(super) fn check_anchor(
    anchor: &Anchor,
    head: &Head,
    first: Option<i64>,
    found: Option<[u8; 32]>,
    cutoff: &str,
) -> Result<AnchorCheck, Broken> {
    let broken = || Broken {
        seq: anchor.seq,
        at: None,
        why: Break::Anchor,
    };
    if anchor.seq > head.seq {
        return Err(broken());
    }
    if anchor.seq == 0 {
        return if anchor.hash == [0; 32] {
            Ok(AnchorCheck::Passed)
        } else {
            Err(broken())
        };
    }
    match found {
        Some(hash) if hash == anchor.hash => Ok(AnchorCheck::Passed),
        None if first.is_none_or(|f| anchor.seq < f) && anchor.at.as_str() < cutoff => {
            Ok(AnchorCheck::Retired)
        }
        Some(_) | None => Err(broken()),
    }
}
