//! Reading the audit log (docs/decisions.md 7.7 "Reading"): one tenant's records, newest first,
//! narrowed by `kind`, `actor`, `subject` and a time range, in keyset pages on `(at, seq)`.
//!
//! - [`Db::audit_page`] is one statement: the page (one row more than asked, to tell whether
//!   another follows), cut where the records' bytes pass the answer budget (never before the first
//!   one), and, when asked, the count of every matching record stopped one past its cap.
//! - [`Db::audit_count`] is one statement: the same count, capped or exact.
//!
//! Both run on the range lane, as every search, list and count does: a leased scanner under the
//! tenant's share of the scanners, cancelled when the request is dropped (its deadline), never on
//! the shared point readers, where an exact count or a filter with no match could hold up every
//! tenant's point reads past the request's own timeout. A page's rows hold the pool's answer
//! memory until the answer is written ([`Page::memory`]), like every record page's, and the page
//! ends early when it runs short.
//!
//! Each filter has its index ([`super::INDEXES`]: `(tenant_id, kind, at, seq)`, `(tenant_id,
//! actor, at, seq)`, `(tenant_id, subject, at, seq)`; without a filter the key `(tenant_id, at,
//! seq)`), each ending in `(at, seq)`, so a page reads backwards from its cursor with no sort. The
//! statement is built from fixed fragments, one per filter given, each with its own parameter, so
//! the planner sees only the conditions that apply and picks the index of the one given; no
//! caller text ever reaches the SQL. The tenant is set in the statement itself, as every scoped read
//! does, and FORCE row-level security keeps the read inside it.
//!
//! A cursor ([`After`]) is the last record's time in microseconds since the Unix epoch and its
//! `seq`, written `<micros>.<seq>`: two whole numbers bound as parameters, the time within the
//! years 1 to 9999 ([`MIN_MICROS`], [`MAX_MICROS`]), so a made-up one only moves the start. The
//! cursor's time also bounds `at` alone (`a.at <= ...`) besides the `(at, seq)` row comparison, so
//! the planner prunes the monthly partitions after it, which a row comparison does not. A record's detail is read from its body only past the checks verification
//! makes first (no NUL byte, printable ASCII, JSON), so a damaged body reads as a `null` detail,
//! never as a failed page; `zn audit verify` is what reports it.

use serde_json::Value as Json;

use super::Kind;
use crate::db::{Counted, Db, Memory, Row};
use crate::error::DbError;
use crate::query::{Statement, TenantId, Value};
use crate::render::MAX_LIMIT;

/// What a read narrows the log to; every part is optional and they combine with `AND`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Records of this kind.
    pub kind: Option<Kind>,
    /// Records this user acted in.
    pub actor: Option<i64>,
    /// Records about this subject (`<model>/<id>`, a secret's name, a module): compared whole.
    pub subject: Option<String>,
    /// Records at or after this RFC 3339 instant.
    pub from: Option<String>,
    /// Records before this RFC 3339 instant.
    pub to: Option<String>,
}

/// Where a page continues: after the record with this time (microseconds since the Unix epoch)
/// and `seq`, in the log's newest-first order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct After {
    pub micros: i64,
    pub seq: i64,
}

/// The earliest time a cursor takes: `0001-01-01T00:00:00Z`, in microseconds since the Unix epoch.
pub const MIN_MICROS: i64 = -62_135_596_800_000_000;
/// The latest time a cursor takes: `9999-12-31T23:59:59.999999Z`, in microseconds since the Unix
/// epoch. Postgres holds later times, but no record is written there and a time past it is not one
/// a page answered.
pub const MAX_MICROS: i64 = 253_402_300_799_999_999;

impl After {
    /// The cursor written as `<micros>.<seq>` ([`After::text`]), its time within [`MIN_MICROS`]
    /// to [`MAX_MICROS`] and its `seq` positive; `None` for anything else.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (micros, seq) = text.split_once('.')?;
        let whole = |p: &str| {
            let digits = p.strip_prefix('-').unwrap_or(p);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<i64>().ok()
        };
        let seq = whole(seq).filter(|s| *s > 0)?;
        Some(Self {
            micros: whole(micros).filter(|m| (MIN_MICROS..=MAX_MICROS).contains(m))?,
            seq,
        })
    }

    /// `<micros>.<seq>`: digits, a dot and an optional minus sign, safe in any URL or JSON string.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}.{}", self.micros, self.seq)
    }
}

/// One record as a read shows it: never the hashes.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub seq: i64,
    /// RFC 3339 in UTC.
    pub at: String,
    pub kind: String,
    pub actor: Option<i64>,
    pub via: String,
    pub subject: Option<String>,
    /// The body's `detail`; `None` when the stored body is not one the writer would take.
    pub detail: Option<Json>,
    /// Where a page after this record starts.
    pub after: After,
}

/// One page of records, newest first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page {
    pub records: Vec<Record>,
    /// More records follow the last one: ask again after it.
    pub more: bool,
    /// The count of every matching record, when asked, stopped one past the cap.
    pub count: Option<Counted>,
    /// The page's size as JSON, counted as it was read ([`ENVELOPE`], [`PER_RECORD`] and every
    /// value): what the answer is written in, never more.
    pub bytes: u64,
    /// The answer memory the page holds; it goes back when the last clone is dropped, so the
    /// server keeps it until the answer is written.
    pub memory: Memory,
}

/// A page's own JSON around its records, counted before the first: `{"capped":false,
/// "count":10000,"more":true,"next":"<micros>.<seq>","records":[]}` at the longest cursor is 103
/// bytes.
pub(crate) const ENVELOPE: u64 = 128;
/// One record's JSON besides its values: the keys `actor`, `at`, `detail`, `kind`, `seq`,
/// `subject` and `via` with their quotes and colons, the braces, the commas between the values
/// and the one before the record: 60 bytes.
pub(crate) const PER_RECORD: u64 = 64;

/// The parameters of one statement, numbered as they are pushed.
#[derive(Default)]
struct Params(Vec<Option<Value>>);

impl Params {
    fn push(&mut self, value: Value) -> String {
        self.0.push(Some(value));
        format!("${}", self.0.len())
    }
}

/// `zn_audit AS a` narrowed to the tenant (`$1`) and `filter`, each part one fixed fragment.
fn conditions(filter: &Filter, p: &mut Params) -> Vec<String> {
    let mut parts = vec![
        "zt.t IS NOT NULL".to_owned(),
        "a.tenant_id = $1::int8".to_owned(),
    ];
    if let Some(kind) = filter.kind {
        let n = p.push(Value::Text(kind.as_str().to_owned()));
        parts.push(format!("a.kind = {n}::text"));
    }
    if let Some(actor) = filter.actor {
        let n = p.push(Value::Int(actor));
        parts.push(format!("a.actor = {n}::int8"));
    }
    if let Some(subject) = &filter.subject {
        let n = p.push(Value::Text(subject.clone()));
        parts.push(format!("a.subject = {n}::text"));
    }
    if let Some(from) = &filter.from {
        let n = p.push(Value::Timestamp(from.clone()));
        parts.push(format!("a.at >= {n}::timestamptz"));
    }
    if let Some(to) = &filter.to {
        let n = p.push(Value::Timestamp(to.clone()));
        parts.push(format!("a.at < {n}::timestamptz"));
    }
    parts
}

/// The tenant set for the statement (`zt.t`), which every read below names so it runs first.
const TENANT: &str = "(SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS t) AS zt";

/// The count of the records `filter` matches: stopped after `cap + 1` rows, or exact.
fn count_expr(filter: &Filter, cap: Option<u32>, p: &mut Params) -> String {
    let conditions = conditions(filter, p).join(" AND ");
    match cap {
        Some(cap) => {
            let n = p.push(Value::Int(i64::from(cap) + 1));
            format!(
                "(SELECT count(*) FROM (SELECT 1 FROM zn_audit AS a WHERE {conditions} \
                 LIMIT {n}::int8) AS x)"
            )
        }
        None => format!("(SELECT count(*) FROM zn_audit AS a WHERE {conditions})"),
    }
}

/// The page statement: columns `0` the count (null when not asked), then per record `1` its time
/// in microseconds, `2` `seq`, `3` `at`, `4` `kind`, `5` `actor`, `6` `via`, `7` `subject`, `8` the
/// detail and `9` the rows the page read (at most `rows`). An empty page is one row of nulls
/// besides the count. A row whose bytes, added to the ones before it, pass `bytes` is left out,
/// unless it is the first. Public for the plan tests ([`Db::audit_page`] sends it).
#[must_use]
pub fn page_statement(
    tenant: TenantId,
    filter: &Filter,
    after: Option<After>,
    rows: u32,
    bytes: u64,
    count: Option<u32>,
) -> Statement {
    let mut p = Params::default();
    p.push(Value::Int(tenant.0));
    let counted = match count {
        Some(cap) => count_expr(filter, Some(cap), &mut p),
        None => "NULL::int8".to_owned(),
    };
    let mut parts = conditions(filter, &mut p);
    if let Some(after) = after {
        let micros = p.push(Value::Int(after.micros));
        let seq = p.push(Value::Int(after.seq));
        // The bound on `at` alone prunes the partitions after the cursor; the row comparison
        // then starts the page right after it.
        parts.push(format!(
            "a.at <= 'epoch'::timestamptz + {micros}::int8 * interval '1 microsecond' AND \
             (a.at, a.seq) < ('epoch'::timestamptz + {micros}::int8 * interval '1 microsecond', \
             {seq}::int8)"
        ));
    }
    let conditions = parts.join(" AND ");
    let limit = p.push(Value::Int(i64::from(rows)));
    let budget = p.push(Value::Int(i64::try_from(bytes).unwrap_or(i64::MAX)));
    // `OFFSET 0` fences the count: without it the planner pulls the subquery up into the output
    // and runs the count once per row of the page (#594: 379 ms on a million records, 6.4 ms
    // fenced).
    let sql = format!(
        "SELECT c.n, q.micros, q.seq, q.at, q.kind, q.actor, q.via, q.subject, q.detail, q.read \
         FROM {TENANT} CROSS JOIN LATERAL (SELECT {counted} OFFSET 0) AS c(n) \
         LEFT JOIN LATERAL (SELECT w.micros, w.seq, w.at, w.kind, w.actor, w.via, w.subject, \
         CASE WHEN position(decode('00', 'hex') IN w.body) = 0 \
         AND convert_from(w.body, 'LATIN1') !~ '[^ -~]' \
         AND pg_input_is_valid(convert_from(w.body, 'LATIN1'), 'jsonb') \
         THEN convert_from(w.body, 'LATIN1')::jsonb -> 'detail' END AS detail, w.read \
         FROM (SELECT p.*, (EXTRACT(EPOCH FROM p.at) * 1000000)::int8 AS micros, \
         sum(octet_length(p.body) + octet_length(p.via) + coalesce(octet_length(p.subject), 0) + 96) \
         OVER o AS run, row_number() OVER o AS rn, count(*) OVER () AS read \
         FROM (SELECT a.at, a.seq, a.kind, a.actor, a.via, a.subject, a.body FROM zn_audit AS a \
         WHERE {conditions} ORDER BY a.at DESC, a.seq DESC LIMIT {limit}::int8) AS p \
         WINDOW o AS (ORDER BY p.at DESC, p.seq DESC ROWS UNBOUNDED PRECEDING)) AS w \
         WHERE w.rn = 1 OR w.run <= {budget}::int8) AS q ON true \
         ORDER BY q.at DESC, q.seq DESC"
    );
    Statement { sql, params: p.0 }
}

/// The count statement: one row, one column.
pub(crate) fn count_statement(tenant: TenantId, filter: &Filter, cap: Option<u32>) -> Statement {
    let mut p = Params::default();
    p.push(Value::Int(tenant.0));
    let counted = count_expr(filter, cap, &mut p);
    Statement {
        sql: format!("SELECT {counted} FROM {TENANT}"),
        params: p.0,
    }
}

fn shape() -> DbError {
    DbError::Decode("an audit read answered another shape".to_owned())
}

fn counted(n: Option<&Option<Value>>, cap: u32) -> Result<Counted, DbError> {
    match n {
        Some(Some(Value::Int(n))) => Ok(Counted {
            n: (*n).min(i64::from(cap)),
            capped: *n > i64::from(cap),
        }),
        _ => Err(shape()),
    }
}

/// A page's rows as records, and whether more follow: `limit` records at most, more when the
/// statement read more rows than it kept (one row past the page, or the answer budget).
pub(crate) fn decode_page(rows: &[Row], limit: u32, count: Option<u32>) -> Result<Page, DbError> {
    let count = match (count, rows.first()) {
        (Some(cap), Some(row)) => Some(counted(row.first(), cap)?),
        (Some(_), None) => return Err(shape()),
        (None, _) => None,
    };
    let mut records = Vec::with_capacity(rows.len());
    let mut read = 0_i64;
    for row in rows {
        let cells: &[Option<Value>] = row;
        match cells {
            [_, None, None, None, None, None, None, None, None, None] => {}
            [
                _,
                Some(Value::Int(micros)),
                Some(Value::Int(seq)),
                Some(Value::Timestamp(at)),
                Some(Value::Text(kind)),
                actor,
                Some(Value::Text(via)),
                subject,
                detail,
                Some(Value::Int(n)),
            ] => {
                read = *n;
                let actor = match actor {
                    None => None,
                    Some(Value::Int(a)) => Some(*a),
                    Some(_) => return Err(shape()),
                };
                let subject = match subject {
                    None => None,
                    Some(Value::Text(s)) => Some(s.clone()),
                    Some(_) => return Err(shape()),
                };
                let detail = match detail {
                    None => None,
                    Some(Value::Json(j)) => Some(j.clone()),
                    Some(_) => return Err(shape()),
                };
                records.push(Record {
                    seq: *seq,
                    at: at.clone(),
                    kind: kind.clone(),
                    actor,
                    via: via.clone(),
                    subject,
                    detail,
                    after: After {
                        micros: *micros,
                        seq: *seq,
                    },
                });
            }
            _ => return Err(shape()),
        }
    }
    let page = usize::try_from(limit).unwrap_or(usize::MAX);
    let kept = records.len().min(page);
    let more = usize::try_from(read).unwrap_or(usize::MAX) > kept;
    records.truncate(kept);
    Ok(Page {
        records,
        more,
        count,
        ..Page::default()
    })
}

/// Refuses a bound outside `1..=`[`MAX_LIMIT`] before anything is sent.
fn bound(what: &'static str, asked: u32) -> Result<(), DbError> {
    if (1..=MAX_LIMIT).contains(&asked) {
        Ok(())
    } else {
        Err(DbError::Listing {
            what,
            asked,
            min: 1,
            max: MAX_LIMIT,
        })
    }
}

impl Db {
    /// One page of `tenant`'s audit records `filter` matches, newest first, after `after` (none:
    /// from the newest): at most `limit` records (1 to [`MAX_LIMIT`]), fewer when their bytes pass
    /// this pool's answer budget ([`Db::answer_bytes`]; the first one always comes), with `more`
    /// when another page follows, and the count stopped one past `count` (1 to [`MAX_LIMIT`]) when
    /// asked. One statement on the range lane, under the tenant's share; its rows hold answer
    /// memory until the page is dropped, and the page ends early when that runs short.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) for a `limit` or `count` outside its range; `ZN-S320`, `ZN-S321`;
    /// `ZN-S322` for another shape; `ZN-S327` when no scanner comes within the wait; `ZN-S335`
    /// (nothing sent) when no answer memory comes.
    pub async fn audit_page(
        &self,
        tenant: TenantId,
        filter: &Filter,
        after: Option<After>,
        limit: u32,
        count: Option<u32>,
    ) -> Result<Page, DbError> {
        bound("audit page limit", limit)?;
        if let Some(cap) = count {
            bound("audit count cap", cap)?;
        }
        let st = page_statement(tenant, filter, after, limit + 1, self.answer_bytes(), count);
        let listing = self.range_listed(&st, tenant, ENVELOPE, PER_RECORD).await?;
        let page = decode_page(&listing.rows, limit, count)?;
        Ok(Page {
            more: page.more || listing.cut,
            bytes: listing.bytes,
            memory: listing.memory,
            ..page
        })
    }

    /// The count of `tenant`'s audit records `filter` matches: stopped one past `cap` (1 to
    /// [`MAX_LIMIT`]), or exact without one, however many. One statement on the range lane, under
    /// the tenant's share, cancelled when dropped.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) for a `cap` outside its range; `ZN-S320`, `ZN-S321`; `ZN-S322` for
    /// another shape; `ZN-S327` when no scanner comes within the wait.
    pub async fn audit_count(
        &self,
        tenant: TenantId,
        filter: &Filter,
        cap: Option<u32>,
    ) -> Result<Counted, DbError> {
        if let Some(cap) = cap {
            bound("audit count cap", cap)?;
        }
        // An exact count reads every matching record: a slot of the aggregate share first (#606).
        let _slot = self.admit(tenant, cap.is_none()).await?;
        let rows = self
            .range_rows(&count_statement(tenant, filter, cap), tenant)
            .await?;
        let first = rows.first().and_then(|r| r.first());
        match cap {
            Some(cap) => counted(first, cap),
            None => match first {
                Some(Some(Value::Int(n))) => Ok(Counted {
                    n: *n,
                    capped: false,
                }),
                _ => Err(shape()),
            },
        }
    }
}

#[cfg(test)]
mod tests;
