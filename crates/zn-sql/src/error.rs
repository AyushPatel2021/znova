//! Typed errors of this crate. Every variant carries a stable `ZN-S3xx` code listed in
//! `docs/error-codes.md`; messages never contain bound values, so they are safe to log.

use std::fmt;

use crate::query::Agg;

/// A query model value that cannot be rendered. Every one of these is a bug in the caller (the engine
/// built an impossible statement), never a user input problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// `ZN-S301`: `limit` above [`crate::render::MAX_LIMIT`].
    LimitTooHigh { limit: u32, max: u32 },
    /// `ZN-S302`: a list that must not be empty is empty (`what` names it).
    Empty(&'static str),
    /// `ZN-S303`: a row has a different number of values than the column list.
    RowWidth {
        row: usize,
        expected: usize,
        got: usize,
    },
    /// `ZN-S304`: a table alias or a column appears twice where names must be unique.
    DuplicateName(String),
    /// `ZN-S305`: `tenant_id` or `id` in an insert or update column list.
    SystemColumn(String),
    /// `ZN-S306`: more bound parameters than the wire protocol allows.
    TooManyParams(usize),
    /// `ZN-S307`: a measure other than `count` without a column.
    MeasureWithoutColumn(Agg),
    /// `ZN-S308`: values of different kinds in one `In` list or one insert/update column.
    MixedKinds(String),
    /// `ZN-S309`: a column refers to an alias that is not in scope.
    UnknownAlias(String),
    /// `ZN-S310`: the same record id twice in one batched update.
    DuplicateId(i64),
    /// `ZN-S311`: formulas over a size limit after inlining (`what` names it: nodes or fenced
    /// subqueries in one expression, nodes in one statement), refused when the limit is passed.
    ExprTooLarge { what: &'static str, max: usize },
    /// `ZN-S312`: a computed column is misused (`column` names it, `why` says how).
    ComputedMisuse { column: String, why: &'static str },
    /// `ZN-S313`: a formula decimal literal is not in canonical form. The literal is a bound value,
    /// so it is never quoted.
    MalformedDecimal,
}

impl RenderError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::LimitTooHigh { .. } => "ZN-S301",
            Self::Empty(_) => "ZN-S302",
            Self::RowWidth { .. } => "ZN-S303",
            Self::DuplicateName(_) => "ZN-S304",
            Self::SystemColumn(_) => "ZN-S305",
            Self::TooManyParams(_) => "ZN-S306",
            Self::MeasureWithoutColumn(_) => "ZN-S307",
            Self::MixedKinds(_) => "ZN-S308",
            Self::UnknownAlias(_) => "ZN-S309",
            Self::DuplicateId(_) => "ZN-S310",
            Self::ExprTooLarge { .. } => "ZN-S311",
            Self::ComputedMisuse { .. } => "ZN-S312",
            Self::MalformedDecimal => "ZN-S313",
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::LimitTooHigh { limit, max } => {
                write!(f, "limit {limit} exceeds the maximum {max}")
            }
            Self::Empty(what) => write!(f, "{what} is empty"),
            Self::RowWidth { row, expected, got } => {
                write!(f, "row {row} has {got} values for {expected} columns")
            }
            Self::DuplicateName(n) => write!(f, "{n:?} appears twice"),
            Self::SystemColumn(n) => {
                write!(f, "{n:?} is written by the framework, not in a column list")
            }
            Self::TooManyParams(n) => {
                write!(f, "{n} parameters exceed the protocol limit of 65535")
            }
            Self::MeasureWithoutColumn(a) => write!(f, "{a:?} needs a column"),
            Self::MixedKinds(at) => write!(f, "values of different kinds in {at}"),
            Self::UnknownAlias(a) => write!(f, "alias {a:?} is not in scope"),
            Self::DuplicateId(id) => write!(f, "record id {id} appears twice in one update"),
            Self::ExprTooLarge { what, max } => write!(f, "a formula has more than {max} {what}"),
            Self::ComputedMisuse { column, why } => write!(f, "computed column {column:?} {why}"),
            Self::MalformedDecimal => f.write_str(
                "a formula literal is not a canonical decimal (-?(0|[1-9][0-9]*)(.[0-9]+)?)",
            ),
        }
    }
}

impl std::error::Error for RenderError {}

/// A failure while talking to Postgres or turning its answer into values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    /// `ZN-S320`: the connection string is invalid or the server cannot be reached.
    Connect(String),
    /// `ZN-S321`: the server rejected a statement. `sqlstate` is the five-character Postgres code
    /// (`23505` unique violation, `42501` insufficient privilege, ...); `constraint` names the violated
    /// constraint when there is one. The message never carries bound values or row detail: the
    /// server's detail is never kept, and for data exceptions (SQLSTATE class `22`, whose server
    /// messages quote the offending input) the message is replaced by a generic text.
    Query {
        sqlstate: Option<String>,
        constraint: Option<String>,
        message: String,
    },
    /// `ZN-S322`: a result column has a type or value that has no [`crate::query::Value`] form.
    Decode(String),
    /// `ZN-S323`: a statement for one tenant was run inside a transaction opened for another.
    TenantMismatch { transaction: i64, statement: i64 },
    /// `ZN-S324`: the async runtime could not be started.
    Runtime(String),
    /// `ZN-S325`: a pooled connection still carries a session-level tenant setting.
    SessionTenant(String),
    /// A statement could not be rendered; carries the renderer's own code.
    Render(RenderError),
    /// The connection string's TLS settings are refused or cannot be set up; carries its own code.
    Tls(TlsError),
    /// `ZN-S332`: a read whose answer could hold more values than one answer may
    /// ([`crate::query::Read::cells`] above `max`, [`crate::query::MAX_ANSWER_CELLS`]); refused
    /// before anything is sent.
    AnswerCells { asked: u64, max: u64 },
}

impl DbError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Connect(_) => "ZN-S320",
            Self::Query { .. } => "ZN-S321",
            Self::Decode(_) => "ZN-S322",
            Self::TenantMismatch { .. } => "ZN-S323",
            Self::Runtime(_) => "ZN-S324",
            Self::SessionTenant(_) => "ZN-S325",
            Self::Render(e) => e.code(),
            Self::Tls(e) => e.code(),
            Self::AnswerCells { .. } => "ZN-S332",
        }
    }

    /// The Postgres SQLSTATE of a rejected statement.
    #[must_use]
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Query { sqlstate, .. } => sqlstate.as_deref(),
            _ => None,
        }
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Render(e) => return e.fmt(f),
            Self::Tls(e) => return e.fmt(f),
            _ => write!(f, "{}: ", self.code())?,
        }
        match self {
            Self::Connect(m) => write!(f, "cannot connect to Postgres: {m}"),
            Self::Query {
                sqlstate, message, ..
            } => match sqlstate {
                Some(s) => write!(f, "statement failed ({s}): {message}"),
                None => write!(f, "statement failed: {message}"),
            },
            Self::Decode(m) => write!(f, "cannot decode a result value: {m}"),
            Self::TenantMismatch {
                transaction,
                statement,
            } => write!(
                f,
                "statement for tenant {statement} in a transaction for tenant {transaction}"
            ),
            Self::Runtime(m) => write!(f, "cannot start the async runtime: {m}"),
            Self::SessionTenant(v) => {
                write!(
                    f,
                    "a pooled connection carries session tenant setting {v:?}"
                )
            }
            Self::AnswerCells { asked, max } => write!(
                f,
                "the answer could hold {asked} values; one answer holds at most {max}"
            ),
            Self::Render(_) | Self::Tls(_) => Ok(()),
        }
    }
}

impl std::error::Error for DbError {}

impl From<RenderError> for DbError {
    fn from(e: RenderError) -> Self {
        Self::Render(e)
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(e: tokio_postgres::Error) -> Self {
        match e.as_db_error() {
            Some(db) => {
                let sqlstate = db.code().code();
                Self::Query {
                    sqlstate: Some(sqlstate.to_owned()),
                    constraint: db.constraint().map(str::to_owned),
                    message: safe_message(sqlstate, db.message()),
                }
            }
            None if e.is_closed() => Self::Connect(e.to_string()),
            None => Self::Query {
                sqlstate: None,
                constraint: None,
                message: e.to_string(),
            },
        }
    }
}

/// The server's message, unless it may echo a bound value: data exceptions (class `22`, e.g.
/// `invalid input syntax for type numeric: "..."`) get a generic text instead.
fn safe_message(sqlstate: &str, message: &str) -> String {
    if sqlstate.starts_with("22") {
        "a value is invalid for its type or out of range (data exception)".to_owned()
    } else {
        message.to_owned()
    }
}

/// Why a connection string's TLS settings are refused (docs/decisions.md "Database TLS"). Messages
/// never quote the connection string, which may hold a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    /// `ZN-S370`: `sslmode=disable` for a host that is not a loopback address or a Unix socket.
    Plaintext,
    /// `ZN-S371`: an `sslmode` other than `verify-full` and `disable` (the value, clipped).
    Unsupported(String),
    /// `ZN-S372`: the `sslrootcert` file cannot be read or holds no valid CA certificate.
    RootCert(String),
    /// `ZN-S373`: the connection string's TLS settings cannot be read (given twice, a quote not
    /// closed, a broken URL escape).
    Malformed(&'static str),
    /// `ZN-S374`: the TLS client cannot be set up (no system root certificates, a provider fault).
    Setup(String),
    /// `ZN-S375`: TLS is on but a server is not named by a TCP host name: a Unix socket (Postgres
    /// has no TLS there) or only a `hostaddr` (no name to verify the certificate for).
    NoHostName,
}

impl TlsError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Plaintext => "ZN-S370",
            Self::Unsupported(_) => "ZN-S371",
            Self::RootCert(_) => "ZN-S372",
            Self::Malformed(_) => "ZN-S373",
            Self::Setup(_) => "ZN-S374",
            Self::NoHostName => "ZN-S375",
        }
    }
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::Plaintext => f.write_str(
                "sslmode=disable sends passwords and rows in clear text and is allowed only for a \
                 loopback host or a Unix socket; use sslmode=verify-full",
            ),
            Self::Unsupported(mode) => write!(
                f,
                "sslmode={mode:?} is not supported: use verify-full (or disable on a loopback host)"
            ),
            Self::RootCert(m) => write!(f, "the sslrootcert CA certificates cannot be used: {m}"),
            Self::Malformed(m) => write!(f, "the connection string's TLS settings: {m}"),
            Self::Setup(m) => write!(f, "the TLS client cannot be set up: {m}"),
            Self::NoHostName => f.write_str(
                "sslmode=verify-full needs every server named by a TCP host name (host=), not a Unix \
                 socket or only a hostaddr: the certificate is verified for that name",
            ),
        }
    }
}

impl std::error::Error for TlsError {}

impl From<TlsError> for DbError {
    fn from(e: TlsError) -> Self {
        Self::Tls(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_render_error_has_its_code_in_the_message() {
        let all = [
            RenderError::LimitTooHigh { limit: 2, max: 1 },
            RenderError::Empty("columns"),
            RenderError::RowWidth {
                row: 1,
                expected: 2,
                got: 3,
            },
            RenderError::DuplicateName("a".into()),
            RenderError::SystemColumn("id".into()),
            RenderError::TooManyParams(70_000),
            RenderError::MeasureWithoutColumn(Agg::Sum),
            RenderError::MixedKinds("in list".into()),
            RenderError::UnknownAlias("x".into()),
            RenderError::DuplicateId(7),
            RenderError::ExprTooLarge {
                what: "nodes in one expression",
                max: 256,
            },
            RenderError::ComputedMisuse {
                column: "total".into(),
                why: "reads itself",
            },
            RenderError::MalformedDecimal,
        ];
        let mut codes: Vec<_> = all.iter().map(RenderError::code).collect();
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
        }
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }

    #[test]
    fn data_exception_messages_never_echo_values() {
        let echoed = r#"invalid input syntax for type numeric: "4111-1111""#;
        assert!(!safe_message("22P02", echoed).contains("4111"));
        assert!(!safe_message("22003", echoed).contains("4111"));
        assert_eq!(safe_message("23505", "duplicate key"), "duplicate key");
    }

    #[test]
    fn every_db_error_has_its_code_in_the_message() {
        let all = [
            DbError::Connect("refused".into()),
            DbError::Query {
                sqlstate: Some("23505".into()),
                constraint: Some("k".into()),
                message: "duplicate".into(),
            },
            DbError::Query {
                sqlstate: None,
                constraint: None,
                message: "closed".into(),
            },
            DbError::Decode("oid 1".into()),
            DbError::TenantMismatch {
                transaction: 1,
                statement: 2,
            },
            DbError::Runtime("io".into()),
            DbError::SessionTenant("7".into()),
            DbError::Render(RenderError::Empty("rows")),
            DbError::AnswerCells {
                asked: 250_001,
                max: 250_000,
            },
        ];
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
        }
        assert_eq!(all[1].sqlstate(), Some("23505"));
        assert_eq!(all[2].sqlstate(), None);
        assert_eq!(all[0].sqlstate(), None);
        assert_eq!(all[7].code(), "ZN-S302");
        assert_eq!(
            DbError::from(RenderError::DuplicateId(1)),
            DbError::Render(RenderError::DuplicateId(1))
        );
    }
}
