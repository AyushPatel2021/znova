//! Pages within the answer budget (`docs/decisions.md` section 3 "No data caps", CLAUDE.md rule 18):
//! a read never refuses rows for being many. A page larger than the operator allows is a full page,
//! and a page whose answer could hold more values than one answer may (`ZN_ANSWER_CELLS`,
//! [`zn_sql::Db::answer_cells`]) is cut before it is sent, from the same [`Read::cells`] the database
//! layer checks: first the rows, then, when one row with its related lists is still too much, the
//! related rows per list (each list cut there is named in `more` with a cursor). Only a single record
//! too wide for one answer even with no related rows is refused (`422 ZN-H450`): fewer fields fix it,
//! and the operator may raise the bound. No statement is sent to decide any of this.

use axum::http::StatusCode;
use serde_json::{Map, Value as Json, json};
use zn_sql::query::{GroupedRead, Read};
use zn_sql::render::MAX_LIMIT;

use crate::error::ApiError;

/// `422`: one record with these fields holds more values than one answer may.
pub(crate) const ANSWER_CELLS: &str = "ZN-H450";

/// `ZN_PAGE_MAX` by default: the renderer's bound on one statement's rows.
pub const PAGE_MAX: u32 = MAX_LIMIT;
/// `ZN_RELATED_PAGE_MAX` by default.
pub const RELATED_PAGE_MAX: u32 = 1000;
/// `ZN_ORDER_TERMS` by default: most terms of one request's `order`.
pub const ORDER_TERMS: usize = 32;
/// `ZN_GROUP_TERMS` by default: most `group_by` fields, and most `measures`, of one group request.
pub const GROUP_TERMS: usize = 8;
/// The largest `ZN_ORDER_TERMS` and `ZN_GROUP_TERMS`.
pub const MAX_TERMS_SETTING: usize = 256;
/// `ZN_KEYSET_SPLIT_BRANCHES` by default: most branches one search page sends, its arms times
/// each arm's keyset split (`zn_sql::keyset::split`; docs/decisions.md section 3 "Keyset pages
/// split by runs", section 5 "Indexes for declared paths", *One branch per rule*).
pub const KEYSET_SPLIT_BRANCHES: usize = 9;
/// The largest `ZN_KEYSET_SPLIT_BRANCHES`: an index holds at most 30 terms before `id`, two
/// branches each and one for `id`.
pub const MAX_KEYSET_SPLIT_BRANCHES: usize = 61;
/// `ZN_GROUP_SCAN_ROWS` by default: a group of a grouping no index leads with is read by the page's
/// one partitioned scan while its count is at most this; above it, walked along the records' order
/// when an index holds it whole (#881), else by a lateral of its own, but only past an eighth of the
/// page's records (#891, the scan takes the rest) (`zn_sql::query::KeyPath::Scan`;
/// docs/decisions.md section 5, *A view's grouping*).
pub const GROUP_SCAN_ROWS: u32 = 2000;
/// The largest `ZN_GROUP_SCAN_ROWS`.
pub const MAX_GROUP_SCAN_ROWS: u32 = 1_000_000;

/// The operator's read settings (`zn_server::config::Config`): protection limits on one answer,
/// never caps on data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reads {
    /// `ZN_PAGE_MAX`: most root rows (or groups) one page holds; a larger `limit` gets a full page
    /// and `next`. 1 to [`MAX_LIMIT`].
    pub page_max: u32,
    /// `ZN_RELATED_PAGE_MAX`: most related rows per list one answer holds; a larger
    /// `related_limit` gets that many and `more`. 0 to [`MAX_LIMIT`].
    pub related_max: u32,
    /// `ZN_COMPANIES_INLINE`: up to this many companies are bound as one array; above it
    /// `$ctx companies` reads the caller's links (`zn_engine::compile::Ctx::with_inline_companies`).
    pub companies_inline: usize,
    /// `ZN_CURSOR_MAX_BYTES`: most bytes of one `after` cursor, checked before it is decoded
    /// (`400 ZN-H457` above it). 1,024 to 1,048,576.
    pub cursor_max_bytes: usize,
    /// `ZN_ORDER_TERMS`: most terms one request's `order` may hold (`400 ZN-H412` above it, never
    /// cut). 1 to [`MAX_TERMS_SETTING`].
    pub order_terms: usize,
    /// `ZN_GROUP_TERMS`: most `group_by` fields, and most `measures`, one group request may hold
    /// (`400 ZN-H412` above it). 1 to [`MAX_TERMS_SETTING`].
    pub group_terms: usize,
    /// `ZN_FILTER_NODES`, `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`: how large one caller filter may
    /// be (`400 ZN-F214` / `ZN-F215` above them; `zn_engine::compile::FilterLimits`).
    pub filter: zn_engine::compile::FilterLimits,
    /// `ZN_KEYSET_SPLIT_BRANCHES`: most branches a search page is read as, each one range of an
    /// index: the arms of an `or` (`zn_engine::registry::Model::arms`; more arms than this read the
    /// `or` whole), each split after a cursor within this divided by the arms
    /// (`zn_sql::keyset::split`); past it the leading runs are split while they fit and the rest is
    /// one nested branch, and 1 sends the nested form alone. A bound on planning time, never on
    /// rows. 1 to [`MAX_KEYSET_SPLIT_BRANCHES`].
    pub keyset_split_branches: usize,
    /// `ZN_GROUP_SCAN_ROWS`: the largest group count of an unindexed grouping read by the page's one
    /// partitioned scan; a larger group is walked along the records' order when an index holds it
    /// whole (#881), else read by its own lateral, which stops at the cap, but only when it also
    /// holds more than an eighth of the page's records (#891: the scan takes the rest, sorting at
    /// most the page's rows). A choice of plan, never a bound on rows: every group gets its records
    /// either way. 0 (every group walked first, or with no index for the order by its lateral only
    /// past that eighth) to [`MAX_GROUP_SCAN_ROWS`].
    pub group_scan_rows: u32,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            page_max: PAGE_MAX,
            related_max: RELATED_PAGE_MAX,
            companies_inline: zn_engine::compile::INLINE_COMPANIES,
            cursor_max_bytes: super::cursor::CURSOR_MAX_BYTES,
            order_terms: ORDER_TERMS,
            group_terms: GROUP_TERMS,
            filter: zn_engine::compile::FilterLimits::DEFAULT,
            keyset_split_branches: KEYSET_SPLIT_BRANCHES,
            group_scan_rows: GROUP_SCAN_ROWS,
        }
    }
}

/// The largest `n` in `lo..=hi` for which `fits(n)` holds, where `fits` holds for every number below
/// one that fits (a cell count grows with `n`); `None` when `lo` does not fit.
pub(crate) fn largest(lo: u32, hi: u32, mut fits: impl FnMut(u32) -> bool) -> Option<u32> {
    if hi < lo || !fits(lo) {
        return None;
    }
    let (mut lo, mut hi) = (lo, hi);
    // `fits(lo)` holds throughout and the answer is in `lo..=hi`.
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(lo)
}

/// `read` with every nested list cut to at most `cap` rows (lists asked smaller keep theirs).
fn capped(read: &Read, asked: &[u32], cap: u32) -> Read {
    let mut probe = read.clone();
    for (n, &a) in probe.nested.iter_mut().zip(asked) {
        n.cap = a.min(cap);
    }
    probe
}

/// Cuts `read` to fit `max` values: its root page (`root.limit`, set by every caller) first, then,
/// when one row is still too much, every related list to the same smaller cap, never below
/// `least_related` (0 for reads of records, 1 for a page of one related list). Unchanged when it
/// fits.
///
/// # Errors
/// `422 ZN-H450` when one row with every list at `least_related` still holds more than `max`.
pub(crate) fn fit(read: &mut Read, max: u64, least_related: u32) -> Result<(), ApiError> {
    if read.cells() <= max {
        return Ok(());
    }
    let rows = read.root.limit.unwrap_or(1);
    let asked: Vec<u32> = read.nested.iter().map(|n| n.cap).collect();
    let mut probe = read.clone();
    let mut fits_rows = |cap: Option<u32>, n: u32| {
        if let Some(cap) = cap {
            probe = capped(read, &asked, cap);
        }
        probe.root.limit = Some(n);
        probe.cells() <= max
    };
    let first = rows.min(1);
    if fits_rows(None, first) {
        let n = largest(first, rows, |n| fits_rows(None, n)).unwrap_or(first);
        read.root.limit = Some(n);
        return Ok(());
    }
    let top = asked.iter().copied().max().unwrap_or(0);
    let Some(cap) = largest(least_related.min(top), top, |cap| {
        fits_rows(Some(cap), first)
    }) else {
        let mut one = capped(read, &asked, least_related);
        one.root.limit = Some(first);
        return Err(too_wide(one.cells(), max));
    };
    *read = capped(read, &asked, cap);
    let n = largest(first, rows, |n| {
        let mut p = read.clone();
        p.root.limit = Some(n);
        p.cells() <= max
    })
    .unwrap_or(first);
    read.root.limit = Some(n);
    Ok(())
}

/// `n` with a comma between each group of three digits: `4,100,000`.
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `422 ZN-H450`: one record with these fields could hold `asked` values where one answer holds
/// `max`. `limits` carries both.
pub(crate) fn too_wide(asked: u64, max: u64) -> ApiError {
    let mut limits = Map::new();
    limits.insert("cells".to_owned(), json!(max));
    limits.insert("asked".to_owned(), json!(asked));
    let mut e = ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        ANSWER_CELLS,
        format!(
            "one record with these fields could hold {} values; one answer holds at most {}",
            grouped(asked),
            grouped(max)
        ),
    )
    .fix("ask for fewer fields; the operator may raise ZN_ANSWER_CELLS");
    e.extra = Some(Box::new(("limits", Json::Object(limits))));
    e
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

/// Cuts the grouped read `read` to fit `max` values ([`GroupedRead::cells`]), with no statement:
/// unchanged when it fits; else every group's records to the largest equal number of at least one
/// that fits the whole page (each group so cut reads one more and says so, its `next` set); else
/// one record a group and the most groups that fit (the page then carries `next`); one group with
/// one record still over is refused.
///
/// # Errors
/// `422 ZN-H450` when one group with one record still holds more than `max`.
pub fn fit_grouped(read: &mut GroupedRead, max: u64) -> Result<(), ApiError> {
    if read.cells() <= max {
        return Ok(());
    }
    let asked = read.records.cap.max(1);
    let mut probe = read.clone();
    let mut fits = |cap: u32, groups: Option<u32>| {
        probe.records.cap = cap;
        probe.groups.limit = groups;
        probe.cells() <= max
    };
    let limit = read.groups.limit;
    if let Some(cap) = largest(1, asked, |cap| fits(cap, limit)) {
        read.records.cap = cap;
        return Ok(());
    }
    let groups = limit.unwrap_or(1);
    let Some(n) = largest(groups.min(1), groups, |n| fits(1, Some(n))).filter(|&n| n > 0) else {
        let mut one = read.clone();
        one.records.cap = 1;
        one.groups.limit = Some(1);
        return Err(too_wide(one.cells(), max));
    };
    read.records.cap = 1;
    read.groups.limit = Some(n);
    Ok(())
}

#[cfg(test)]
mod tests;
