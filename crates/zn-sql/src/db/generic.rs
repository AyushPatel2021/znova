//! The write statements a writer connection prepares once and runs on one generic plan
//! (docs/decisions.md 2.3 "Leases", *Prepared lease*, #661; rules 17 and 20).
//!
//! A closed set ([`Generic`]), each a text constant of this crate, so a statement is told by its
//! text and nothing a caller builds can enter it. Each connection keeps one slot per member
//! ([`Slots`]): the bound is the set itself, nothing is evicted, and the slots live and die with
//! their connection. Only a transaction's opening wave whose every item is one of them takes this
//! path (`Db::open`, `Db::write`); there a stale statement can be resent, since nothing of the wave
//! can have committed. The wave adds [`FORCE_GENERIC`] to its `BEGIN`'s settings, so the plan is the
//! generic one from the first run on and the connection's later transactions plan as before.
//!
//! A miss runs the statement unnamed and prepares it in the same pipeline (no round trip more); a
//! hit binds the named statement. A hit refused with `26000` or `0A000` ([`stale_state`]) empties
//! its slot, and the wave is sent again once as a miss.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Statement as Prepared};

use super::lock;
use super::prepared::both;
use super::wave::{Raw, Request};
use crate::meter;
use crate::param::{texts, typed, untyped};
use crate::query::Statement;

/// The plan mode a generic opening wave sets for its transaction only, joined to the `BEGIN`'s
/// settings (no statement more). Transaction-local: a session-wide setting would force every unnamed
/// statement with parameters on the connection onto a generic plan too.
pub(super) const FORCE_GENERIC: &str =
    ", set_config('plan_cache_mode', 'force_generic_plan', true)";

/// The statements writer connections prepare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Generic {
    /// [`crate::queue::LEASE`].
    Lease,
}

/// How many statements [`Generic`] holds: the slots of one connection.
const COUNT: usize = 1;

impl Generic {
    const ALL: [Self; COUNT] = [Self::Lease];

    fn text(self) -> &'static str {
        match self {
            Self::Lease => crate::queue::LEASE,
        }
    }

    fn place(self) -> usize {
        match self {
            Self::Lease => 0,
        }
    }

    /// The member whose text `sql` is.
    pub(super) fn of(sql: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.text() == sql)
    }
}

/// What one connection prepared: a slot per [`Generic`] statement.
#[derive(Default)]
pub(crate) struct Slots(Mutex<[Option<Prepared>; COUNT]>);

impl Slots {
    fn get(&self, g: Generic) -> Option<Prepared> {
        lock(&self.0).get(g.place()).cloned().flatten()
    }

    fn set(&self, g: Generic, p: Option<Prepared>) {
        if let Some(slot) = lock(&self.0).get_mut(g.place()) {
            *slot = p;
        }
    }

    /// Empties the slot of `g` (its statement was refused as stale).
    pub(super) fn forget(&self, g: Generic) {
        self.set(g, None);
    }

    /// How many statements this connection keeps prepared.
    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.0).iter().flatten().count()
    }
}

/// The request of the generic statement `g` (`st`, its rendered text and parameters) on `client`:
/// the named statement when `slots` holds it (`true`, a hit), else the unnamed one with its prepare
/// in the same pipeline, the prepared statement kept in `slots` and counted in `counter`.
pub(super) fn request<'c>(
    client: &'c Client,
    slots: &'c Slots,
    g: Generic,
    st: &'c Statement,
    rows: bool,
    counter: &'c AtomicU64,
) -> (Request<'c>, bool) {
    if let Some(prepared) = slots.get(g) {
        let request: Request<'c> = Box::pin(async move {
            let texts = texts(&st.params);
            // The prepared statement carries its declared types: no scan of the SQL.
            let params = untyped(&texts);
            let _sent = meter::send(1);
            if rows {
                client.query(&prepared, &params).await.map(Raw::Rows)
            } else {
                client.execute(&prepared, &params).await.map(Raw::Count)
            }
        });
        return (request, true);
    }
    let request: Request<'c> = Box::pin(async move {
        let texts = texts(&st.params);
        let refs = typed(&texts, &st.sql);
        let types: Vec<Type> = refs.iter().map(|(_, ty)| ty.clone()).collect();
        let _sent = meter::send(1);
        let _prepare = meter::prepare();
        let run = async {
            if rows {
                client.query_typed(&st.sql, &refs).await.map(Raw::Rows)
            } else {
                client.execute_typed(&st.sql, &refs).await.map(Raw::Count)
            }
        };
        let (reply, prepared) = Box::pin(both(run, client.prepare_typed(&st.sql, &types))).await;
        // A prepare that failed (the statement before it aborted the transaction) only means the
        // next opening wave misses again.
        if let Ok(prepared) = prepared {
            slots.set(g, Some(prepared));
            counter.fetch_add(1, Ordering::Relaxed);
        }
        reply
    });
    (request, false)
}

/// Whether a statement failed with `sqlstate` because its prepared form is stale: a result type
/// changed under it (`0A000`), or it is gone from the connection (`26000`).
pub(super) fn stale_state(sqlstate: &str) -> bool {
    sqlstate == SqlState::FEATURE_NOT_SUPPORTED.code()
        || sqlstate == SqlState::INVALID_SQL_STATEMENT_NAME.code()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_texts_of_the_set_are_generic() {
        assert_eq!(Generic::of(crate::queue::LEASE), Some(Generic::Lease));
        assert_eq!(Generic::of(""), None);
        assert_eq!(Generic::of(&format!("{} ", crate::queue::LEASE)), None);
        // Every member has its own slot inside the connection's slots.
        let places: Vec<usize> = Generic::ALL.iter().map(|g| g.place()).collect();
        assert_eq!(places, (0..COUNT).collect::<Vec<_>>());
        assert_eq!(Slots::default().len(), 0);
    }

    #[test]
    fn the_plan_mode_is_a_setting_of_the_transaction_only() {
        assert!(FORCE_GENERIC.ends_with(", true)"));
        assert!(FORCE_GENERIC.starts_with(", set_config('plan_cache_mode', 'force_generic_plan'"));
    }

    #[test]
    fn a_stale_statement_is_one_refused_for_its_prepared_form() {
        for (state, stale) in [
            ("26000", true),
            ("0A000", true),
            ("40001", false),
            ("23505", false),
            ("", false),
        ] {
            assert_eq!(stale_state(state), stale, "{state}");
        }
    }

    /// A connection to the test server's maintenance database (as `prepared.rs`'s tests).
    async fn connect() -> super::super::Owned {
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
        let url = format!(
            "host={} port={} user={} dbname=postgres",
            var("ZN_TEST_PG_HOST", "127.0.0.1"),
            var("ZN_TEST_PG_PORT", "54318"),
            var("ZN_TEST_PG_OWNER", "znova"),
        );
        let config = super::super::parse_config(&url).unwrap_or_else(|e| panic!("{e}"));
        super::super::open_owned(&config)
            .await
            .unwrap_or_else(|e| panic!("Postgres for tests: {e}"))
    }

    /// Runs `st` as the generic statement in a transaction opened with `opening` and committed:
    /// whether it was a hit, and its answer.
    async fn once(
        client: &Client,
        slots: &Slots,
        prepares: &AtomicU64,
        st: &Statement,
        opening: &str,
    ) -> (bool, Result<usize, String>) {
        let ok = |r: Result<(), tokio_postgres::Error>| r.unwrap_or_else(|e| panic!("{e}"));
        ok(client.batch_execute(opening).await);
        let (sent, hit) = request(client, slots, Generic::Lease, st, true, prepares);
        let answer = match sent.await {
            Ok(Raw::Rows(rows)) => Ok(rows.len()),
            Ok(Raw::Count(_)) => Err("a count".to_owned()),
            Err(e) => Err(e.code().map_or_else(String::new, |c| c.code().to_owned())),
        };
        ok(client.batch_execute("ROLLBACK").await);
        (hit, answer)
    }

    /// (entries, generic plans, custom plans) of the statement `sql` on `client`'s session.
    async fn plans(client: &Client, sql: &str) -> (i64, i64, i64) {
        let row = client
            .query_one(
                "SELECT count(*), coalesce(sum(generic_plans), 0)::int8, \
                 coalesce(sum(custom_plans), 0)::int8 FROM pg_prepared_statements \
                 WHERE statement = $1",
                &[&sql],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        (row.get(0), row.get(1), row.get(2))
    }

    #[tokio::test]
    async fn a_generic_statement_is_prepared_once_and_never_planned_again() {
        let client = connect().await;
        let (slots, prepares) = (Slots::default(), AtomicU64::new(0));
        let st = Statement {
            sql: "SELECT g FROM generate_series(1, $1::int8) AS g".to_owned(),
            params: vec![Some(crate::query::Value::Int(3))],
        };
        let generic = format!("BEGIN; SELECT 1{FORCE_GENERIC}");
        let mut hits = Vec::new();
        for _ in 0..6 {
            let (hit, answer) = once(&client, &slots, &prepares, &st, &generic).await;
            assert_eq!(answer, Ok(3));
            hits.push(hit);
        }
        // Prepared by the first run (which ran unnamed), bound by the five after it, each on the
        // one generic plan: none of them planned again. A rolled-back transaction kept it.
        assert_eq!(hits, [false, true, true, true, true, true]);
        assert_eq!((prepares.load(Ordering::Relaxed), slots.len()), (1, 1));
        assert_eq!(plans(&client, &st.sql).await, (1, 5, 0));
        // Without the plan mode Postgres plans the first runs custom: the mode is what skips them.
        let (hit, answer) = once(&client, &slots, &prepares, &st, "BEGIN").await;
        assert_eq!((hit, answer), (true, Ok(3)));
        assert_eq!(plans(&client, &st.sql).await, (1, 5, 1));
        // A statement gone from the session (`DEALLOCATE`, a pooler without prepared statements)
        // fails its hit with a code the wave takes as stale.
        client
            .batch_execute("DEALLOCATE ALL")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let (hit, answer) = once(&client, &slots, &prepares, &st, &generic).await;
        assert!(hit);
        let code = answer.err().unwrap_or_default();
        assert!(stale_state(&code), "{code}");
        // Once its slot is emptied, the next run prepares it again.
        slots.forget(Generic::Lease);
        let (hit, answer) = once(&client, &slots, &prepares, &st, &generic).await;
        assert_eq!((hit, answer), (false, Ok(3)));
        assert_eq!(prepares.load(Ordering::Relaxed), 2);
        assert_eq!(plans(&client, &st.sql).await.0, 1);
    }

    // ── declared parameter types (#824) ──

    #[tokio::test]
    async fn a_generic_statement_is_prepared_with_the_types_of_its_casts() {
        let client = connect().await;
        let (slots, prepares) = (Slots::default(), AtomicU64::new(0));
        let st = Statement {
            sql: "SELECT g FROM generate_series($2::date, $2::date + $1::int4, '1 day') AS g"
                .to_owned(),
            params: vec![
                Some(crate::query::Value::Int(2)),
                Some(crate::query::Value::Date("2026-01-30".into())),
            ],
        };
        let generic = format!("BEGIN; SELECT 1{FORCE_GENERIC}");
        for want in [false, true] {
            let (hit, answer) = once(&client, &slots, &prepares, &st, &generic).await;
            assert_eq!((hit, answer), (want, Ok(3)));
        }
        let types: String = client
            .query_one(
                "SELECT parameter_types::text FROM pg_prepared_statements WHERE statement = $1",
                &[&st.sql],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert_eq!(types, "{integer,date}");
    }
}
