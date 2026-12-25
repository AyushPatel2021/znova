//! The upload's two statements (docs/decisions.md 7.8 "The upload path", steps 3 to 5), each one round
//! trip in a [`crate::Db::write`] wave of its own (rule 17: a known blob costs 1 round trip, a new one
//! 2). Both filter on the tenant besides row-level security (rule 8), and both are data-modifying
//! CTEs, which the query model does not express, so they live here next to the tables they write.
//!
//! - [`reserve`] (wave 1): the blob row by its content hash, inserted as `storing` or touched when the
//!   tenant holds those bytes already, and in the same statement the upload's `zn_file` row when the
//!   blob is already stored. A hit ends there; a `storing` row (new, or another upload of the same
//!   bytes in flight) is a miss the caller stores; a `rejected` blob writes no file row.
//! - [`stored`] (wave 2, after the store holds the object): the blob `storing` to `pending` and the
//!   `zn_file` row, both conditional, so a blob another upload finished meanwhile still gets this
//!   upload's file row and a blob collected meanwhile gets none (the caller tries once more).

use crate::db::{Answer, Fixed};
use crate::error::DbError;
use crate::query::{Statement, TenantId, Value};
use crate::secret::bytea;

/// The states a blob holds a file row in: stored, judged or not, and never rejected.
const HOLDS_FILES: &str = "('pending', 'clean', 'unscannable')";

const RESERVE: &str = concat!(
    "WITH b AS (INSERT INTO \"zn_blob\" AS x (\"tenant_id\", \"sha256\", \"size\", \"type\", \"state\") ",
    "VALUES ($1::int8, $2::bytea, $3::int8, $4::text, 'storing') ",
    "ON CONFLICT (\"tenant_id\", \"sha256\") DO UPDATE SET \"touched_at\" = now() ",
    "WHERE x.\"tenant_id\" = $1::int8 ",
    "RETURNING x.\"id\", x.\"state\", x.\"reason\"), ",
    "f AS (INSERT INTO \"zn_file\" (\"tenant_id\", \"blob_id\", \"name\", \"type\", \"model\", \"field\", ",
    "\"created_by\") SELECT $1::int8, b.\"id\", $5::text, $6::text, $7::text, $8::text, $9::int8 FROM b ",
    "WHERE b.\"state\" IN ('pending', 'clean', 'unscannable') RETURNING \"id\") ",
    "SELECT b.\"id\", b.\"state\", b.\"reason\", f.\"id\" FROM b LEFT JOIN f ON true"
);

const STORED: &str = concat!(
    "WITH u AS (UPDATE \"zn_blob\" AS b SET \"state\" = 'pending', \"touched_at\" = now() ",
    "WHERE b.\"tenant_id\" = $1::int8 AND b.\"id\" = $2::int8 AND b.\"state\" = 'storing' ",
    "RETURNING b.\"id\", b.\"state\"), ",
    "c AS (SELECT b.\"id\", b.\"state\", b.\"reason\" FROM \"zn_blob\" AS b ",
    "WHERE b.\"tenant_id\" = $1::int8 AND b.\"id\" = $2::int8), ",
    "s AS (SELECT c.\"id\", coalesce(u.\"state\", c.\"state\") AS \"state\", c.\"reason\" ",
    "FROM c LEFT JOIN u ON u.\"id\" = c.\"id\"), ",
    "f AS (INSERT INTO \"zn_file\" (\"tenant_id\", \"blob_id\", \"name\", \"type\", \"model\", \"field\", ",
    "\"created_by\") SELECT $1::int8, s.\"id\", $3::text, $4::text, $5::text, $6::text, $7::int8 FROM s ",
    "WHERE s.\"state\" IN ('pending', 'clean', 'unscannable') RETURNING \"id\") ",
    "SELECT s.\"id\", s.\"state\", s.\"reason\", f.\"id\" FROM s LEFT JOIN f ON true"
);

/// The upload's own row: who uploaded what, for which field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRow<'a> {
    pub tenant: TenantId,
    /// The name the uploader gave, checked.
    pub name: &'a str,
    /// The served type (the sniffed type or the subtype its extension picks).
    pub served: &'a str,
    /// The model id (`<module>:<model>`).
    pub model: &'a str,
    /// The field's stable key (`<declaring module>:<stable id>`).
    pub field: &'a str,
    pub created_by: i64,
}

/// A blob's content and the type sniffed from it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Content<'a> {
    pub sha256: &'a [u8; 32],
    pub size: u64,
    pub sniffed: &'a str,
}

impl std::fmt::Debug for Content<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Content")
            .field("size", &self.size)
            .field("sniffed", &self.sniffed)
            .finish_non_exhaustive()
    }
}

/// What either statement found: the blob, its state and reason, and the file row it wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub blob: i64,
    pub state: String,
    pub reason: Option<String>,
    /// The upload's `zn_file` id, when the statement wrote it.
    pub file: Option<i64>,
}

fn file_params(row: &FileRow<'_>) -> [Option<Value>; 5] {
    [
        Some(Value::Text(row.name.to_owned())),
        Some(Value::Text(row.served.to_owned())),
        Some(Value::Text(row.model.to_owned())),
        Some(Value::Text(row.field.to_owned())),
        Some(Value::Int(row.created_by)),
    ]
}

/// Wave 1: the blob of `content` reserved or touched, and the file row when it is stored already.
/// Read its answer with [`found`].
///
/// # Errors
/// `ZN-S322` (nothing sent) for a size past `i64`.
pub fn reserve(content: &Content<'_>, row: &FileRow<'_>) -> Result<Fixed, DbError> {
    let size = i64::try_from(content.size)
        .map_err(|_| DbError::Decode("a blob size past int8".to_owned()))?;
    let mut params = vec![
        Some(Value::Int(row.tenant.0)),
        Some(bytea(content.sha256)),
        Some(Value::Int(size)),
        Some(Value::Text(content.sniffed.to_owned())),
    ];
    params.extend(file_params(row));
    Ok(Fixed {
        tenant: row.tenant,
        statement: Statement {
            sql: RESERVE.to_owned(),
            params,
        },
        rows: true,
        what: "file reserve",
        audit: None,
    })
}

/// Wave 2: blob `blob` moved from `storing` to `pending` and the file row written, when the row is
/// still there. Read its answer with [`found`] (`None`: the blob is gone).
#[must_use]
pub fn stored(blob: i64, row: &FileRow<'_>) -> Fixed {
    let mut params = vec![Some(Value::Int(row.tenant.0)), Some(Value::Int(blob))];
    params.extend(file_params(row));
    Fixed {
        tenant: row.tenant,
        statement: Statement {
            sql: STORED.to_owned(),
            params,
        },
        rows: true,
        what: "file stored",
        audit: None,
    }
}

/// The row a [`reserve`] or [`stored`] answered; `None` when it found no blob (only [`stored`]).
///
/// # Errors
/// `ZN-S322` for another shape.
pub fn found(answer: Option<&Answer>) -> Result<Option<Found>, DbError> {
    let shape = || DbError::Decode("a file statement answered another shape".to_owned());
    let Some(Answer::Rows(rows)) = answer else {
        return Err(shape());
    };
    match rows.as_slice() {
        [] => Ok(None),
        [row] => match row.as_slice() {
            [
                Some(Value::Int(blob)),
                Some(Value::Text(state)),
                reason,
                file,
            ] => {
                let reason = match reason {
                    None => None,
                    Some(Value::Text(r)) => Some(r.clone()),
                    Some(_) => return Err(shape()),
                };
                let file = match file {
                    None => None,
                    Some(Value::Int(f)) => Some(*f),
                    Some(_) => return Err(shape()),
                };
                Ok(Some(Found {
                    blob: *blob,
                    state: state.clone(),
                    reason,
                    file,
                }))
            }
            _ => Err(shape()),
        },
        _ => Err(shape()),
    }
}

/// Whether a blob in `state` holds file rows (stored, judged or not, never rejected).
#[must_use]
pub fn holds_files(state: &str) -> bool {
    HOLDS_FILES.contains(&format!("'{state}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: FileRow<'static> = FileRow {
        tenant: TenantId(4),
        name: "a.csv",
        served: "text/csv",
        model: "contacts:contact",
        field: "contacts:9",
        created_by: 2,
    };

    #[test]
    fn both_statements_filter_on_the_tenant_and_bind_every_value() {
        let content = Content {
            sha256: &[0xAB; 32],
            size: 12,
            sniffed: "text/plain",
        };
        let r = reserve(&content, &ROW).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.tenant, TenantId(4));
        assert!(r.rows);
        assert_eq!(r.statement.params.len(), 9);
        assert_eq!(r.statement.params[0], Some(Value::Int(4)));
        assert_eq!(
            r.statement.params[1],
            Some(Value::Text(format!("\\x{}", "ab".repeat(32))))
        );
        assert!(r.statement.sql.contains("x.\"tenant_id\" = $1::int8"));
        assert!(r.statement.sql.contains(HOLDS_FILES));
        let s = stored(7, &ROW);
        assert_eq!(s.statement.params.len(), 7);
        assert_eq!(s.statement.params[1], Some(Value::Int(7)));
        assert_eq!(
            s.statement
                .sql
                .matches("b.\"tenant_id\" = $1::int8")
                .count(),
            2
        );
        assert!(s.statement.sql.contains(HOLDS_FILES));
        // The Debug of the content never prints its hash.
        assert!(!format!("{content:?}").contains("171"));
        assert!(
            reserve(
                &Content {
                    size: u64::MAX,
                    ..content
                },
                &ROW
            )
            .is_err()
        );
    }

    #[test]
    fn answers_decode_to_what_was_found() {
        let row = |file: Option<Value>, reason: Option<Value>| {
            Answer::Rows(vec![vec![
                Some(Value::Int(3)),
                Some(Value::Text("pending".into())),
                reason,
                file,
            ]])
        };
        assert_eq!(
            found(Some(&row(Some(Value::Int(9)), None))).ok().flatten(),
            Some(Found {
                blob: 3,
                state: "pending".into(),
                reason: None,
                file: Some(9)
            })
        );
        let rejected = found(Some(&row(None, Some(Value::Text("type".into())))));
        assert_eq!(
            rejected.ok().flatten().and_then(|f| f.reason),
            Some("type".into())
        );
        assert_eq!(found(Some(&Answer::Rows(vec![]))).ok(), Some(None));
        for bad in [
            Answer::Count(1),
            Answer::Rows(vec![vec![None]]),
            row(Some(Value::Text("x".into())), None),
            row(None, Some(Value::Int(1))),
            Answer::Rows(vec![vec![], vec![]]),
        ] {
            assert!(found(Some(&bad)).is_err(), "{bad:?}");
        }
        assert!(found(None).is_err());
        assert!(holds_files("pending") && holds_files("clean") && holds_files("unscannable"));
        assert!(!holds_files("storing") && !holds_files("rejected") && !holds_files("pend"));
    }
}
