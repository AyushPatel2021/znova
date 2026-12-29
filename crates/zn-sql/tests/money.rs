//! Money against Postgres 18 as `zn_app` with FORCE row-level security (docs/decisions.md 7.20):
//! the functions of `sql-0018-money` at their edges, the inlining of the three `SqlInline` ones and
//! the plan-time folding their raise helper avoids, the fit of written money in every insert and
//! update form and in a write run, the re-fit of a currency switch, the currency check of sums and
//! of `Adjust`, two tenants with the same currency ids and other decimals, also on a connection
//! that row-level security does not filter, and the pages that re-cut money stored before the fit
//! (which lock only the rows they re-cut and re-test them as committed, #939).

#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

#[path = "common/formula.rs"]
mod fixture;

use std::error::Error;
use std::fmt::Write as _;

use fixture::{col, currencies, id, money_functions, table};
use tokio_postgres::Client;
use zn_sql::money::MoneyState;
use zn_sql::query::{
    Adjust, AdjustMix, Cond, Expr, Fit, Insert, Mix, Money, Recompute, Recut, RecutPage, Rounding,
    Rows, Scale, Select, Stored, Sum, TenantId, Update, Value,
};
use zn_sql::{Db, DbConfig, DbError, End, Item, Opening, Tx, Wave};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Currencies 7 (3 decimals), 9 (0), 11 (2), 12 (no decimals), 13 (19), 14 (-1) and 15 (18) in
/// tenant 1; tenant 2 holds 7 with 2 decimals and 9 with 3. Orders with a currency and money sums,
/// lines with their own currency and money, and owners of a stored money sum for `Adjust` (ids 1
/// to 3 in both tenants, all in currency 7). No foreign keys: the isolation test points tenant 2's
/// lines at tenant 1's order.
const SCHEMA: &str = r#"
CREATE TABLE mcur (
  tenant_id bigint NOT NULL,
  id bigint NOT NULL,
  decimals bigint,
  PRIMARY KEY (tenant_id, id)
);
INSERT INTO mcur VALUES (1, 7, 3), (1, 9, 0), (1, 11, 2), (1, 12, NULL), (1, 13, 19), (1, 14, -1),
  (1, 15, 18), (2, 7, 2), (2, 9, 3);
CREATE TABLE money_order (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  version bigint NOT NULL DEFAULT 1,
  currency bigint,
  charge_total numeric,
  charge_sum numeric(14,2),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE money_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  version bigint NOT NULL DEFAULT 1,
  "order" bigint,
  currency bigint,
  charge numeric,
  qty numeric(10,3),
  price numeric(12,2),
  amount numeric,
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX money_line_order ON money_line (tenant_id, "order");
CREATE TABLE money_total (
  tenant_id bigint NOT NULL,
  id bigint NOT NULL,
  currency bigint,
  total numeric(14,3) NOT NULL DEFAULT 0,
  PRIMARY KEY (tenant_id, id)
);
INSERT INTO money_total (tenant_id, id, currency) SELECT t, g, 7 FROM generate_series(1, 2) t,
  generate_series(1, 3) g;
"#;

fn setup() -> String {
    let mut sql = SCHEMA.to_owned();
    for t in ["mcur", "money_order", "money_line", "money_total"] {
        let p = zn_sql::TENANT_POLICY_EXPR;
        let _ = write!(
            sql,
            "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY;\nALTER TABLE {t} FORCE ROW LEVEL SECURITY;\n\
             CREATE POLICY tenant ON {t} USING ({p}) WITH CHECK ({p});\n"
        );
    }
    sql
}

/// The test database with the money functions and the write-run functions migrated.
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new("sql", &setup()).await?;
    money_functions(&t).await?;
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    for entry in zn_sql::wave::framework_migrations(&zn_sql::ddl::AppRole::new(id(&app))?)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(t)
}

async fn client(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

fn d(s: &str) -> Option<Value> {
    Some(Value::Decimal(s.to_owned()))
}

fn int(i: i64) -> Option<Value> {
    Some(Value::Int(i))
}

fn boxed(e: Expr) -> Box<Expr> {
    Box::new(e)
}

fn fit(column: &str, at: u16) -> Fit {
    Fit {
        column: id(column),
        currency: id("currency"),
        table: currencies(),
        at,
    }
}

/// The money state, `at` and owner of a refusal, or the refusal itself as text.
fn refusal(e: &DbError) -> std::result::Result<(MoneyState, Option<u16>, Option<i64>), String> {
    match e {
        DbError::Money { state, at, row } => Ok((*state, *at, *row)),
        other => Err(format!("not a money refusal: {other}")),
    }
}

// ── the functions at their edges ──

/// `zn_money_fit(v, d, 4)` as text, or the money refusal it raises (`at` checked to be 4).
async fn fit_of(c: &Client, v: Option<&str>, decimals: Option<i64>) -> Result<String> {
    match c
        .query_one(
            "SELECT zn_money_fit($1::text::numeric, $2::int8, 4)::text",
            &[&v, &decimals],
        )
        .await
    {
        Ok(row) => Ok(row
            .get::<_, Option<String>>(0)
            .unwrap_or_else(|| "null".to_owned())),
        Err(e) => {
            let (state, at, _) = refusal(&DbError::from(e))?;
            assert_eq!(at, Some(4), "{v:?} at {decimals:?}");
            Ok(format!("{state:?}"))
        }
    }
}

/// `sql` (one `int8` parameter, a `text` answer) as text, or the money state it raises.
async fn one(c: &Client, sql: &str, d: Option<i64>) -> Result<String> {
    match c.query_one(sql, &[&d]).await {
        Ok(row) => Ok(row
            .get::<_, Option<String>>(0)
            .unwrap_or_else(|| "null".to_owned())),
        Err(e) => Ok(format!("{:?}", refusal(&DbError::from(e))?.0)),
    }
}

#[tokio::test]
async fn the_fit_holds_its_edges() -> Result {
    let t = migrated().await?;
    let c = client(t.app_url()).await?;
    for (v, decimals, want) in [
        (Some("1"), Some(0), "1"),
        (Some("1.0"), Some(0), "1"),
        (Some("1.5"), Some(0), "Fit"),
        (Some("-0.5"), Some(0), "Fit"),
        (Some("1.5"), Some(18), "1.500000000000000000"),
        (
            Some("0.000000000000000001"),
            Some(18),
            "0.000000000000000001",
        ),
        (Some("0.0000000000000000001"), Some(18), "Fit"),
        // Trailing zeros past `d` are cut, missing ones padded.
        (Some("1.500"), Some(2), "1.50"),
        (Some("1.5"), Some(3), "1.500"),
        (Some("-2.50"), Some(1), "-2.5"),
        (Some("1.5425"), Some(3), "Fit"),
        (Some("1.5"), Some(-1), "Decimals"),
        (Some("1.5"), Some(19), "Decimals"),
        (Some("1.5"), None, "NoCurrency"),
        // `scale` of each is null.
        (Some("NaN"), Some(2), "Fit"),
        (Some("Infinity"), Some(2), "Fit"),
        (Some("-Infinity"), Some(2), "Fit"),
        // A null value is null whatever its decimals (decisions 7.20's order).
        (None, None, "null"),
        (None, Some(19), "null"),
    ] {
        assert_eq!(
            fit_of(&c, v, decimals).await?,
            want,
            "{v:?} at {decimals:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_cut_helpers_hold_their_edges() -> Result {
    let t = migrated().await?;
    let c = client(t.app_url()).await?;
    let money_d = "SELECT zn_money_d($1::int8)::text";
    let pow10 = "SELECT zn_pow10($1::int8::int4)::text";
    let unit10 = "SELECT zn_unit10($1::int8::int4)::text";
    for (sql, d, want) in [
        (money_d, Some(0), "0"),
        (money_d, Some(18), "18"),
        (money_d, Some(-1), "Decimals"),
        (money_d, Some(19), "Decimals"),
        (money_d, None, "NoCurrency"),
        (pow10, Some(0), "1"),
        (pow10, Some(3), "1000"),
        (pow10, Some(18), "1000000000000000000"),
        (pow10, Some(-1), "Decimals"),
        (pow10, Some(19), "Decimals"),
        (unit10, Some(0), "1"),
        (unit10, Some(3), "0.001"),
        (unit10, Some(18), "0.000000000000000001"),
        (unit10, Some(-1), "Decimals"),
        (unit10, Some(19), "Decimals"),
    ] {
        assert_eq!(one(&c, sql, d).await?, want, "{sql} {d:?}");
    }
    // The mix check: 0 unless mixed is true, then ZNM02 naming the field and the owner.
    let mixed = "SELECT zn_money_mixed($1, 5, 2)";
    for m in [Some(false), None] {
        assert_eq!(
            c.query_one(mixed, &[&m]).await?.get::<_, i32>(0),
            0,
            "{m:?}"
        );
    }
    let e = DbError::from(c.query_one(mixed, &[&Some(true)]).await.unwrap_err());
    assert_eq!(refusal(&e)?, (MoneyState::Mixed, Some(2), Some(5)));
    assert_eq!(e.code(), "ZN-S362");
    // The raise helper raises only our own states.
    let e = DbError::from(
        c.query_one("SELECT zn_raise_numeric('ZNM03', $1)", &[&Some(1_i64)])
            .await
            .unwrap_err(),
    );
    assert_eq!(refusal(&e)?, (MoneyState::Decimals, None, None));
    for state in [Some("P0001"), Some("23505"), Some("ZNM05"), None] {
        let e = DbError::from(
            c.query_one("SELECT zn_raise_numeric($1, 1)", &[&state])
                .await
                .unwrap_err(),
        );
        assert!(refusal(&e).is_err(), "{state:?}: {e}");
        assert_eq!(e.sqlstate(), Some("P0001"), "{state:?}: {e}");
    }
    Ok(())
}

// ── inlining and the folding trap ──

/// `EXPLAIN (VERBOSE, COSTS OFF)` of `st` as tenant 1, one line per row, parameters bound as the
/// handle binds them; in a transaction rolled back after.
async fn verbose_plan(url: &str, st: &zn_sql::query::Statement) -> Result<String> {
    let mut c = client(url).await?;
    let tx = c.transaction().await?;
    tx.execute(
        "SELECT pg_catalog.set_config($1, '1', true)",
        &[&zn_sql::TENANT_SETTING],
    )
    .await?;
    let params = zn_sql::param::texts(&st.params);
    let sql = format!("EXPLAIN (VERBOSE, COSTS OFF) {}", st.sql);
    let rows = tx
        .query_typed(&sql, &zn_sql::param::typed(&params, &sql))
        .await?;
    tx.rollback().await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `price x qty` cut to the order line's currency by `mode` (a `Round`, or with `div` a `Div` by
/// 3), recomputed into `amount`.
fn cut(mode: Rounding, div: bool) -> Recompute {
    let product = Expr::Mul(
        boxed(Expr::col(col("t0", "price"))),
        boxed(Expr::col(col("t0", "qty"))),
    );
    let value = if div {
        Expr::Div {
            num: boxed(product),
            den: boxed(Expr::Lit("3".to_owned())),
            scale: Scale::Currency,
            mode,
        }
    } else {
        Expr::Round {
            arg: boxed(product),
            scale: Scale::Currency,
            mode,
        }
    };
    Recompute {
        tenant: TenantId(1),
        from: table("money_line", "t0"),
        set: vec![(
            id("amount"),
            Expr::Money(Box::new(Money {
                currency: col("t0", "currency"),
                table: currencies(),
                value,
            })),
        )],
        rows: Cond::True,
    }
}

const MODES: [Rounding; 6] = [
    Rounding::HalfUp,
    Rounding::HalfEven,
    Rounding::Down,
    Rounding::Up,
    Rounding::Floor,
    Rounding::Ceiling,
];

#[tokio::test]
async fn the_three_inline_functions_are_inlined_into_every_cut() -> Result {
    let t = migrated().await?;
    for mode in MODES {
        for div in [false, true] {
            let st = zn_sql::render::recompute(&cut(mode, div))?;
            let plan = verbose_plan(t.app_url(), &st).await?;
            // The bodies are in the plan (the raise helper sits in their `ELSE`), the calls are not.
            assert!(plan.contains("zn_raise_numeric"), "{mode:?} {div}:\n{plan}");
            for name in ["zn_money_d", "zn_pow10", "zn_unit10"] {
                assert!(
                    !plan.contains(name),
                    "{name} not inlined, {mode:?} {div}:\n{plan}"
                );
            }
        }
    }
    // Their settings: none for the three (a `SET` clause would stop inlining), the fixed search path
    // for the three `plpgsql` ones; all immutable and parallel safe.
    let c = client(t.owner_url()).await?;
    let rows = c
        .query(
            "SELECT proname::text, proconfig IS NULL, prosqlbody IS NOT NULL, provolatile::text, \
             proparallel::text FROM pg_proc WHERE proname = ANY($1) ORDER BY proname",
            &[&zn_sql::money::FUNCTIONS
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()],
        )
        .await?;
    let got: Vec<(String, bool, bool, String, String)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect();
    let row =
        |n: &str, inline: bool| (n.to_owned(), inline, inline, "i".to_owned(), "s".to_owned());
    assert_eq!(
        got,
        [
            row("zn_money_d", true),
            row("zn_money_fit", false),
            row("zn_money_mixed", false),
            row("zn_pow10", true),
            row("zn_raise_numeric", false),
            row("zn_unit10", true),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_raise_with_constant_arguments_fires_in_a_branch_that_never_runs() -> Result {
    let t = migrated().await?;
    let c = client(t.app_url()).await?;
    // The trap `zn_raise_numeric`'s `d` avoids: an immutable call whose arguments are constants is
    // evaluated when the statement is planned, inside a `CASE` branch that never runs too (`x`
    // from a function, so the planner cannot fold the condition and drop the branch first).
    let e = c
        .query_one(
            "SELECT CASE WHEN x > 0 THEN 1::numeric ELSE zn_raise_numeric('ZNM03', 5) END \
             FROM generate_series(1, 1) AS v (x)",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(refusal(&DbError::from(e))?.0, MoneyState::Decimals);
    // An argument that varies keeps the raise in its branch.
    let row = c
        .query_one(
            "SELECT (CASE WHEN x > 0 THEN 1::numeric ELSE zn_raise_numeric('ZNM03', x) END)::text \
             FROM generate_series(1::int8, 1) AS v (x)",
            &[],
        )
        .await?;
    assert_eq!(row.get::<_, String>(0), "1");
    // So a constant `d` of 3 plans and runs: the inlined bodies keep the raise in their `ELSE`.
    let row = c
        .query_one(
            "SELECT zn_money_d(3)::text, zn_pow10(3)::text, zn_unit10(3)::text, \
             round(1.2345, zn_money_d(3))::text",
            &[],
        )
        .await?;
    let got: Vec<String> = (0..4).map(|i| row.get(i)).collect();
    assert_eq!(got, ["3", "1000", "0.001", "1.235"]);
    Ok(())
}

// ── the fit of every write form ──

fn line_insert(columns: &[&str], rows: Vec<Vec<Option<Value>>>, returning: &[&str]) -> Insert {
    Insert {
        tenant: TenantId(1),
        table: id("money_line"),
        alias: id("t0"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: Vec::new(),
        rows,
        returning: returning.iter().map(|c| id(c)).collect(),
        money: vec![fit("charge", 3)],
    }
}

/// `columns` of the lines `ids`, in id order.
async fn lines(tx: &Tx, columns: &[&str], ids: &[i64]) -> Result<Vec<Vec<Option<Value>>>> {
    rows_of(tx, "money_line", columns, ids).await
}

async fn rows_of(
    tx: &Tx,
    name: &str,
    columns: &[&str],
    ids: &[i64],
) -> Result<Vec<Vec<Option<Value>>>> {
    Ok(tx
        .select(&Select {
            tenant: tx.tenant(),
            from: table(name, "s"),
            columns: columns.iter().map(|c| col("s", c)).collect(),
            filter: Cond::In {
                col: col("s", "id"),
                values: ids.iter().map(|i| Value::Int(*i)).collect(),
                negated: false,
            },
            order: vec![zn_sql::query::OrderBy {
                col: col("s", "id"),
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?)
}

fn ids_of(rows: &[Vec<Option<Value>>]) -> Vec<i64> {
    rows.iter()
        .map(|r| match r.first() {
            Some(Some(Value::Int(i))) => *i,
            other => panic!("not an id: {other:?}"),
        })
        .collect()
}

/// The refusal of `e` as `(state, at)`.
fn refused(e: &DbError) -> (MoneyState, Option<u16>) {
    let (state, at, _) = refusal(e).unwrap();
    (state, at)
}

#[tokio::test]
async fn every_insert_form_fits_the_money_it_writes() -> Result {
    let t = migrated().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let both = ["currency", "charge"];
    // One row with `returning`, and several rows with `returning` (the numbered form).
    let one = tx
        .insert(&line_insert(
            &both,
            vec![vec![int(7), d("1.5")]],
            &["id", "charge"],
        ))
        .await?;
    assert_eq!(one[0][1], d("1.500"));
    let many = tx
        .insert(&line_insert(
            &both,
            vec![
                vec![int(9), d("2.0")],
                vec![int(11), d("2.5")],
                vec![int(7), None],
            ],
            &["id", "charge"],
        ))
        .await?;
    assert_eq!(
        many.iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
        [d("2"), d("2.50"), None]
    );
    // One row and several rows without `returning`: stored fitted.
    tx.insert(&line_insert(&both, vec![vec![int(15), d("0.1")]], &[]))
        .await?;
    tx.insert(&line_insert(
        &both,
        vec![vec![int(7), d("3")], vec![int(9), d("4.000")]],
        &[],
    ))
    .await?;
    let all = tx
        .select(&Select {
            tenant: TenantId(1),
            from: table("money_line", "s"),
            columns: vec![col("s", "charge")],
            filter: Cond::True,
            order: vec![zn_sql::query::OrderBy {
                col: col("s", "id"),
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    assert_eq!(
        all.into_iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
        [
            d("1.500"),
            d("2"),
            d("2.50"),
            None,
            d("0.100000000000000000"),
            d("3.000"),
            d("4")
        ]
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn every_insert_form_refuses_money_that_does_not_fit() -> Result {
    let t = migrated().await?;
    let both = ["currency", "charge"];
    // Each form refuses a digit past the currency's decimals, naming the fit's `at`.
    for (rows, returning) in [
        (vec![vec![int(7), d("1.5425")]], vec!["id"]),
        (
            vec![vec![int(7), d("1")], vec![int(9), d("0.5")]],
            vec!["id"],
        ),
        (vec![vec![int(7), d("1.5425")]], vec![]),
        (vec![vec![int(7), d("1")], vec![int(9), d("0.5")]], vec![]),
    ] {
        let tx = t.db().begin(TenantId(1)).await?;
        let e = tx
            .insert(&line_insert(&both, rows.clone(), &returning))
            .await
            .unwrap_err();
        assert_eq!(refused(&e), (MoneyState::Fit, Some(3)), "{rows:?}");
        assert_eq!(e.code(), "ZN-S361");
        tx.rollback().await?;
    }
    // No currency: none written, one that names no row, one without decimals; decimals out of range.
    for (columns, row, state) in [
        (vec!["charge"], vec![d("1")], MoneyState::NoCurrency),
        (
            vec!["currency", "charge"],
            vec![int(99), d("1")],
            MoneyState::NoCurrency,
        ),
        (
            vec!["currency", "charge"],
            vec![int(12), d("1")],
            MoneyState::NoCurrency,
        ),
        (
            vec!["currency", "charge"],
            vec![int(13), d("1")],
            MoneyState::Decimals,
        ),
        (
            vec!["currency", "charge"],
            vec![int(14), d("1")],
            MoneyState::Decimals,
        ),
    ] {
        let tx = t.db().begin(TenantId(1)).await?;
        let e = tx
            .insert(&line_insert(&columns, vec![row.clone()], &[]))
            .await
            .unwrap_err();
        assert_eq!(refused(&e), (state, Some(3)), "{row:?}");
        tx.rollback().await?;
    }
    // A null value needs no currency.
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&line_insert(&["charge"], vec![vec![None]], &[]))
        .await?;
    tx.rollback().await?;
    Ok(())
}

/// `amount = price x qty` on the line, fitted to its currency at `at` 5.
fn computed_amount() -> Vec<(zn_sql::Ident, Expr)> {
    let stored = |column: &str, precision, scale| Expr::Col {
        col: col("t0", column),
        stored: Stored::Fixed { precision, scale },
    };
    vec![(
        id("amount"),
        Expr::Mul(boxed(stored("price", 12, 2)), boxed(stored("qty", 10, 3))),
    )]
}

#[tokio::test]
async fn a_computed_money_column_is_fitted_in_its_insert_and_update() -> Result {
    let t = migrated().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let insert = |currency: i64, qty: &str, returning: &[&str]| Insert {
        tenant: TenantId(1),
        table: id("money_line"),
        alias: id("t0"),
        columns: vec![id("currency"), id("price"), id("qty")],
        computed: computed_amount(),
        rows: vec![vec![int(currency), d("1.25"), d(qty)]],
        returning: returning.iter().map(|c| id(c)).collect(),
        money: vec![fit("amount", 5)],
    };
    let row = tx.insert(&insert(7, "1.5", &["id", "amount"])).await?;
    assert_eq!(row[0][1], d("1.875"));
    tx.insert(&insert(9, "4", &[])).await?;
    let e = tx.insert(&insert(9, "1.5", &[])).await.unwrap_err();
    assert_eq!(refused(&e), (MoneyState::Fit, Some(5)));
    tx.rollback().await?;
    // The update that changes an input fits the new value.
    let tx = t.db().begin(TenantId(1)).await?;
    let row = tx.insert(&insert(7, "1", &["id"])).await?;
    let line = ids_of(&row)[0];
    let update = |qty: &str| Update {
        tenant: TenantId(1),
        from: table("money_line", "t0"),
        columns: vec![id("qty")],
        computed: computed_amount(),
        rows: vec![(line, vec![d(qty)])],
        filter: Cond::True,
        old: Vec::new(),
        money: vec![fit("amount", 5)],
    };
    assert_eq!(tx.update(&update("2")).await?, 1);
    assert_eq!(lines(&tx, &["amount"], &[line]).await?, [vec![d("2.500")]]);
    let e = tx.update(&update("0.001")).await.unwrap_err();
    assert_eq!(refused(&e), (MoneyState::Fit, Some(5)));
    tx.rollback().await?;
    Ok(())
}

/// The update of the line `line` writing `columns`, with the fit of `charge` at 3.
fn line_update(line: i64, columns: &[&str], values: Vec<Option<Value>>, old: &[&str]) -> Update {
    Update {
        tenant: TenantId(1),
        from: table("money_line", "t0"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: Vec::new(),
        rows: vec![(line, values)],
        filter: Cond::True,
        old: old.iter().map(|c| id(c)).collect(),
        money: vec![fit("charge", 3)],
    }
}

/// A committed line in `currency` with `charge`, its id.
async fn committed_line(t: &TestDb, currency: i64, charge: &str) -> Result<i64> {
    let tx = t.db().begin(TenantId(1)).await?;
    let rows = tx
        .insert(&line_insert(
            &["currency", "charge"],
            vec![vec![int(currency), d(charge)]],
            &["id"],
        ))
        .await?;
    tx.commit().await?;
    Ok(ids_of(&rows)[0])
}

#[tokio::test]
async fn an_update_fits_what_it_writes_with_and_without_old_values() -> Result {
    let t = migrated().await?;
    let line = committed_line(&t, 7, "1").await?;
    let tx = t.db().begin(TenantId(1)).await?;
    assert_eq!(
        tx.update(&line_update(line, &["charge"], vec![d("1.5")], &[]))
            .await?,
        1
    );
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("1.500")]]);
    // With `old`: the value before, and the new one fitted.
    let old = tx
        .update_old(&line_update(line, &["charge"], vec![d("2")], &["charge"]))
        .await?;
    assert_eq!(old, [vec![int(line), d("1.500")]]);
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("2.000")]]);
    // Null passes.
    tx.update(&line_update(line, &["charge"], vec![None], &[]))
        .await?;
    tx.rollback().await?;
    for old in [&[][..], &["charge"][..]] {
        let tx = t.db().begin(TenantId(1)).await?;
        let q = line_update(line, &["charge"], vec![d("1.5425")], old);
        let e = if old.is_empty() {
            tx.update(&q).await.unwrap_err()
        } else {
            tx.update_old(&q).await.unwrap_err()
        };
        assert_eq!(refused(&e), (MoneyState::Fit, Some(3)), "{old:?}");
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_write_run_fits_its_inserts_and_updates() -> Result {
    let t = migrated().await?;
    let line = committed_line(&t, 7, "1").await?;
    let run = |charge: &str| {
        let mut w = Wave::new();
        w.push(Item::Insert(line_insert(
            &["currency", "charge"],
            vec![vec![int(11), d(charge)]],
            &["id", "charge"],
        )));
        w.push(Item::Update(line_update(
            line,
            &["charge"],
            vec![d(charge)],
            &[],
        )));
        w
    };
    t.db()
        .write(TenantId(1), Opening::default(), run("0.5"), End::Commit)
        .await
        .map_err(|e| e.to_string())?;
    let tx = t.db().begin(TenantId(1)).await?;
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("0.500")]]);
    tx.rollback().await?;
    let e = t
        .db()
        .write(TenantId(1), Opening::default(), run("0.505"), End::Commit)
        .await
        .unwrap_err();
    assert_eq!(e.at, Some(0), "{e}");
    assert_eq!(refused(&e.error), (MoneyState::Fit, Some(3)));
    Ok(())
}

// ── the re-fit of a currency switch ──

#[tokio::test]
async fn a_currency_switch_refits_the_money_it_leaves() -> Result {
    let t = migrated().await?;
    // 10.500 in currency 7 (3 decimals) does not fit currency 9 (0): the switch alone is refused.
    let line = committed_line(&t, 7, "10.5").await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let e = tx
        .update(&line_update(line, &["currency"], vec![int(9)], &[]))
        .await
        .unwrap_err();
    assert_eq!(refused(&e), (MoneyState::Fit, Some(3)));
    tx.rollback().await?;
    // Changed together, the new amount fits the new currency.
    let tx = t.db().begin(TenantId(1)).await?;
    tx.update(&line_update(
        line,
        &["currency", "charge"],
        vec![int(9), d("11")],
        &[],
    ))
    .await?;
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("11")]]);
    tx.rollback().await?;
    // 10.000 fits: re-fitted to `10`; back to currency 11, `10.00`.
    let line = committed_line(&t, 7, "10").await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.update(&line_update(line, &["currency"], vec![int(9)], &[]))
        .await?;
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("10")]]);
    tx.update_old(&line_update(
        line,
        &["currency"],
        vec![int(11)],
        &["currency"],
    ))
    .await?;
    assert_eq!(lines(&tx, &["charge"], &[line]).await?, [vec![d("10.00")]]);
    // A switch to no currency refuses the money it leaves; a null amount passes.
    let e = tx
        .update(&line_update(line, &["currency"], vec![None], &[]))
        .await
        .unwrap_err();
    assert_eq!(refused(&e), (MoneyState::NoCurrency, Some(3)));
    tx.rollback().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.update(&line_update(
        line,
        &["currency", "charge"],
        vec![None, None],
        &[],
    ))
    .await?;
    tx.rollback().await?;
    // A computed money column is recomputed and fitted to the new currency, never re-fitted from
    // its stored value.
    let tx = t.db().begin(TenantId(1)).await?;
    let row = tx
        .insert(&Insert {
            tenant: TenantId(1),
            table: id("money_line"),
            alias: id("t0"),
            columns: vec![id("currency"), id("price"), id("qty")],
            computed: computed_amount(),
            rows: vec![vec![int(7), d("10.00"), d("1.050")]],
            returning: vec![id("id"), id("amount")],
            money: vec![fit("amount", 5)],
        })
        .await?;
    assert_eq!(row[0][1], d("10.500"));
    let line = ids_of(&row)[0];
    tx.update(&Update {
        tenant: TenantId(1),
        from: table("money_line", "t0"),
        columns: vec![id("currency"), id("qty")],
        computed: computed_amount(),
        rows: vec![(line, vec![int(9), d("1")])],
        filter: Cond::True,
        old: Vec::new(),
        money: vec![fit("amount", 5)],
    })
    .await?;
    assert_eq!(lines(&tx, &["amount"], &[line]).await?, [vec![d("10")]]);
    tx.rollback().await?;
    Ok(())
}

// ── the currency check of sums ──

/// The order's `charge_total` (money in the order's currency) as the sum of its lines' charges cut
/// to it, and `charge_sum` (a decimal) as the same sum to 2 decimals: both check the lines'
/// currencies.
fn order_sums(tenant: TenantId, order: i64) -> Recompute {
    let sum = |owner: Option<zn_sql::query::Col>| {
        Expr::Sum(Box::new(Sum {
            rows: Rows::Children {
                from: table("money_line", "f1"),
                inverse: id("order"),
            },
            of: Expr::col(col("f1", "charge")),
            mix: Some(Mix {
                term: id("currency"),
                owner,
            }),
        }))
    };
    Recompute {
        tenant,
        from: table("money_order", "t0"),
        set: vec![
            (
                id("charge_total"),
                Expr::Money(Box::new(Money {
                    currency: col("t0", "currency"),
                    table: currencies(),
                    value: Expr::Round {
                        arg: boxed(sum(Some(col("t0", "currency")))),
                        scale: Scale::Currency,
                        mode: Rounding::HalfUp,
                    },
                })),
            ),
            (
                id("charge_sum"),
                Expr::Round {
                    arg: boxed(sum(None)),
                    scale: Scale::Digits(2),
                    mode: Rounding::HalfUp,
                },
            ),
        ],
        rows: Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(order)],
            negated: false,
        },
    }
}

/// An order of tenant `tenant` in `currency` with lines `(currency, charge)`, its id.
async fn order_with(tx: &Tx, currency: i64, lines: &[(Option<i64>, Option<&str>)]) -> Result<i64> {
    let row = tx
        .insert(&Insert {
            tenant: tx.tenant(),
            table: id("money_order"),
            alias: id("t0"),
            columns: vec![id("currency")],
            computed: Vec::new(),
            rows: vec![vec![int(currency)]],
            returning: vec![id("id")],
            money: Vec::new(),
        })
        .await?;
    let order = ids_of(&row)[0];
    if !lines.is_empty() {
        tx.insert(&Insert {
            tenant: tx.tenant(),
            table: id("money_line"),
            alias: id("t0"),
            columns: vec![id("order"), id("currency"), id("charge")],
            computed: Vec::new(),
            rows: lines
                .iter()
                .map(|(c, v)| vec![int(order), c.and_then(int), v.and_then(d)])
                .collect(),
            returning: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    }
    Ok(order)
}

#[tokio::test]
async fn a_sum_over_children_refuses_another_currency() -> Result {
    let t = migrated().await?;
    // Lines in the order's currency, and one without a currency (it never mixes).
    for (lines, total, sum) in [
        (
            vec![(Some(7), Some("1.5")), (Some(7), Some("2.125"))],
            "3.625",
            "3.63",
        ),
        (vec![], "0.000", "0.00"),
        (
            vec![(Some(7), Some("1")), (None, Some("0.5"))],
            "1.500",
            "1.50",
        ),
    ] {
        let tx = t.db().begin(TenantId(1)).await?;
        let order = order_with(&tx, 7, &lines).await?;
        assert_eq!(
            tx.recompute(&order_sums(TenantId(1), order)).await?,
            [order]
        );
        assert_eq!(
            rows_of(
                &tx,
                "money_order",
                &["charge_total", "charge_sum"],
                &[order]
            )
            .await?,
            [vec![d(total), d(sum)]],
            "{lines:?}"
        );
        tx.rollback().await?;
    }
    // A line in another currency, also one whose charge is null: the money total is refused naming
    // its field (0) and the order. Into the decimal (1) alone, two currencies are refused too.
    for lines in [
        vec![(Some(7), Some("1")), (Some(9), Some("2"))],
        vec![(Some(7), Some("1")), (Some(9), None)],
        vec![(Some(9), Some("2"))],
    ] {
        let tx = t.db().begin(TenantId(1)).await?;
        let order = order_with(&tx, 7, &lines).await?;
        let e = tx
            .recompute(&order_sums(TenantId(1), order))
            .await
            .unwrap_err();
        assert_eq!(
            refusal(&e)?,
            (MoneyState::Mixed, Some(0), Some(order)),
            "{lines:?}"
        );
        tx.rollback().await?;
    }
    let tx = t.db().begin(TenantId(1)).await?;
    let order = order_with(&tx, 7, &[(Some(7), Some("1")), (Some(9), Some("2"))]).await?;
    let mut q = order_sums(TenantId(1), order);
    q.set.remove(0);
    let e = tx.recompute(&q).await.unwrap_err();
    assert_eq!(refusal(&e)?, (MoneyState::Mixed, Some(0), Some(order)));
    tx.rollback().await?;
    // One other currency throughout is one currency for the decimal.
    let tx = t.db().begin(TenantId(1)).await?;
    let order = order_with(&tx, 7, &[(Some(9), Some("2")), (Some(9), Some("3"))]).await?;
    let mut q = order_sums(TenantId(1), order);
    q.set.remove(0);
    assert_eq!(tx.recompute(&q).await?, [order]);
    tx.rollback().await?;
    Ok(())
}

// ── the currency check of Adjust ──

fn adjust(tenant: TenantId, deltas: &[&str], of: &[Option<i64>]) -> Adjust {
    Adjust {
        tenant,
        table: id("money_total"),
        column: id("total"),
        stored: Stored::Fixed {
            precision: 14,
            scale: 3,
        },
        owners: (1..=i64::try_from(deltas.len()).unwrap()).collect(),
        deltas: deltas.iter().map(|d| (*d).to_owned()).collect(),
        currencies: Some(AdjustMix {
            owner: id("currency"),
            of: of.to_vec(),
        }),
    }
}

#[tokio::test]
async fn an_adjust_refuses_a_delta_in_another_currency_even_a_zero_one() -> Result {
    let t = migrated().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // Owners in id order; a zero delta in the owner's currency (or none) writes nothing.
    assert_eq!(
        tx.adjust(&adjust(
            TenantId(1),
            &["1.5", "0", "2"],
            &[Some(7), Some(7), None]
        ))
        .await?,
        [1, 3]
    );
    assert_eq!(
        rows_of(&tx, "money_total", &["total"], &[1, 2, 3]).await?,
        [vec![d("1.500")], vec![d("0.000")], vec![d("2.000")]]
    );
    tx.rollback().await?;
    for deltas in [["1", "0", "1"], ["1", "1", "1"]] {
        let tx = t.db().begin(TenantId(1)).await?;
        let e = tx
            .adjust(&adjust(TenantId(1), &deltas, &[Some(7), Some(9), Some(7)]))
            .await
            .unwrap_err();
        let (state, _, row) = refusal(&e)?;
        assert_eq!((state, row), (MoneyState::Mixed, Some(2)), "{deltas:?}");
        tx.rollback().await?;
    }
    Ok(())
}

// ── two tenants, the same currency ids, other decimals ──

#[tokio::test]
async fn each_tenant_fits_cuts_and_sums_with_its_own_currencies() -> Result {
    let t = migrated().await?;
    // Tenant 1's order in currency 7 with a line; tenant 2 points a line in its currency 9 at the
    // same order id.
    let one = t.db().begin(TenantId(1)).await?;
    let order = order_with(&one, 7, &[(Some(7), Some("1"))]).await?;
    one.commit().await?;
    let two = t.db().begin(TenantId(2)).await?;
    two.insert(&Insert {
        tenant: TenantId(2),
        table: id("money_line"),
        alias: id("t0"),
        columns: vec![id("order"), id("currency"), id("charge")],
        computed: Vec::new(),
        rows: vec![vec![int(order), int(9), d("5")]],
        returning: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    two.commit().await?;
    isolated(t.db(), order).await?;
    // The owner, which row-level security does not filter: the statements' own tenant filters hold.
    let owner = Db::connect(&DbConfig::new(t.owner_url())).await?;
    let role = owner.role().await?;
    assert!(role.superuser || role.bypass_rls, "{role:?}");
    isolated(&owner, order).await?;
    Ok(())
}

/// Currency 7 has 3 decimals in tenant 1 and 2 in tenant 2: the fit, the cut and the sum each read
/// their own tenant's. Every transaction rolls back.
async fn isolated(db: &Db, order: i64) -> Result {
    let cut = |tenant: i64| Insert {
        tenant: TenantId(tenant),
        table: id("money_line"),
        alias: id("t0"),
        columns: vec![id("currency"), id("charge"), id("price"), id("qty")],
        computed: vec![(
            id("amount"),
            Expr::Money(Box::new(Money {
                currency: col("t0", "currency"),
                table: currencies(),
                value: Expr::Round {
                    arg: boxed(Expr::Mul(
                        boxed(Expr::col(col("t0", "price"))),
                        boxed(Expr::col(col("t0", "qty"))),
                    )),
                    scale: Scale::Currency,
                    mode: Rounding::HalfUp,
                },
            })),
        )],
        rows: vec![vec![int(7), d("1.5"), d("1.00"), d("0.3335")]],
        returning: vec![id("charge"), id("amount")],
        money: vec![fit("charge", 3), fit("amount", 5)],
    };
    for (tenant, charge, amount) in [(1, "1.500", "0.334"), (2, "1.50", "0.33")] {
        let tx = db.begin(TenantId(tenant)).await?;
        assert_eq!(
            tx.insert(&cut(tenant)).await?,
            [vec![d(charge), d(amount)]],
            "tenant {tenant}"
        );
        tx.rollback().await?;
    }
    // 1.555 fits tenant 1's currency 7, not tenant 2's.
    let mut q = cut(2);
    q.rows[0][1] = d("1.555");
    let tx = db.begin(TenantId(2)).await?;
    assert_eq!(
        refused(&tx.insert(&q).await.unwrap_err()),
        (MoneyState::Fit, Some(3))
    );
    tx.rollback().await?;
    // Tenant 2's line in currency 9 under the same order id is not one of tenant 1's lines.
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(
        tx.recompute(&order_sums(TenantId(1), order)).await?,
        [order]
    );
    assert_eq!(
        rows_of(&tx, "money_order", &["charge_total"], &[order]).await?,
        [vec![d("1.000")]]
    );
    tx.rollback().await?;
    // Tenant 2's owners hold the same ids in its own currency 7.
    let tx = db.begin(TenantId(2)).await?;
    assert_eq!(
        tx.adjust(&adjust(TenantId(2), &["0.5"], &[Some(7)]))
            .await?,
        [1]
    );
    tx.rollback().await?;
    Ok(())
}

// ── stored values from before the fit check ──

fn page(tenant: i64, after: i64, rows: u32) -> RecutPage {
    RecutPage {
        tenant: TenantId(tenant),
        table: id("money_line"),
        fits: vec![fit("charge", 0), fit("amount", 1)],
        after,
        rows,
    }
}

#[tokio::test]
async fn pages_recut_trailing_zeros_and_count_what_does_not_fit() -> Result {
    let t = migrated().await?;
    // Written before the fit, by the owner: in currency 7 (3 decimals) `1.500000` re-cuts to `1.500`
    // and `2` stays; `1.5425` and `NaN` do not fit; currencies 12 (no decimals) and 99 (none) have no
    // decimals; `3.000` in currency 9 (0) re-cuts to `3`. Tenant 2's currency 7 keeps 2 decimals.
    let owner = client(t.owner_url()).await?;
    owner
        .batch_execute(
            "INSERT INTO money_line (tenant_id, currency, charge, amount) VALUES \
             (1, 7, 1.500000, NULL), (1, 7, 2, 1.5425), (1, 7, 'NaN', 2.0000), (1, 12, 1, NULL), \
             (1, 99, 1, 1), (1, 9, NULL, 3.000), (1, 9, 4, 5.10), (2, 7, 1.500, 1.5000)",
        )
        .await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let mut after = 0;
    let mut pages = 0;
    let mut totals = (0, 0, vec![0, 0]);
    loop {
        let (done, sent) = zn_sql::meter::measure(tx.recut(&page(1, after, 3))).await;
        let done = done?;
        assert_eq!(sent.statements, 1, "{sent}");
        let Some(last) = done.last else {
            assert_eq!((done.rows, done.recut), (0, 0));
            break;
        };
        assert!(done.rows <= 3 && last > after, "{done:?}");
        pages += 1;
        after = last;
        totals.0 += done.rows;
        totals.1 += done.recut;
        for (sum, n) in totals.2.iter_mut().zip(&done.unfit) {
            *sum += n;
        }
    }
    // 7 rows in 3 pages; 3 rows re-cut (charge 1.500000, amount 2.0000, amount 3.000). Kept: the
    // charges NaN, 1 without decimals and 1 without a currency; the amounts 1.5425, 1 without a
    // currency and 5.10 in currency 9.
    assert_eq!(pages, 3);
    assert_eq!(totals, (7, 3, vec![3, 3]));
    // As text, which `NaN` has (the decoder refuses it): the owner reads the transaction's rows
    // after its commit below.
    let again = tx.recut(&page(1, 0, 100)).await?;
    // A second run re-cuts nothing.
    assert_eq!((again.rows, again.recut, again.unfit), (7, 0, vec![3, 3]));
    tx.commit().await?;
    let rows: Vec<(i64, Option<String>, Option<String>)> = owner
        .query(
            "SELECT version, charge::text, amount::text FROM money_line WHERE tenant_id = 1 \
             ORDER BY id",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let row = |c: Option<&str>, a: Option<&str>| (1, c.map(str::to_owned), a.map(str::to_owned));
    assert_eq!(
        rows,
        [
            row(Some("1.500"), None),
            row(Some("2"), Some("1.5425")),
            row(Some("NaN"), Some("2.000")),
            row(Some("1"), None),
            row(Some("1"), Some("1")),
            row(None, Some("3")),
            row(Some("4"), Some("5.10")),
        ]
    );
    // Tenant 2's row was not read; its own page cuts to its own currency 7's 2 decimals.
    let two = t.db().begin(TenantId(2)).await?;
    let done = two.recut(&page(2, 0, 100)).await?;
    assert_eq!((done.rows, done.recut, done.unfit), (1, 1, vec![0, 0]));
    assert_eq!(
        rows_of(
            &two,
            "money_line",
            &["charge", "amount"],
            &[done.last.unwrap()]
        )
        .await?,
        [vec![d("1.50"), d("1.50")]]
    );
    two.rollback().await?;
    Ok(())
}

/// Two rows of tenant 1 in currency 7 (3 decimals), committed by the owner: `charge` 2 (fits, no
/// re-cut) and 1.500000 (a re-cut to 1.500); their ids.
async fn held_pair(t: &TestDb) -> Result<(i64, i64)> {
    let owner = client(t.owner_url()).await?;
    let ids: Vec<i64> = owner
        .query(
            "INSERT INTO money_line (tenant_id, currency, charge) VALUES (1, 7, 2), (1, 7, 1.500000) \
             RETURNING id",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let [fits, recut] = ids[..] else {
        return Err("two rows".into());
    };
    Ok((fits, recut))
}

/// An owner connection that opened a transaction updating row `id` to `charge` and left it open;
/// its backend pid.
async fn holder(t: &TestDb, id: i64, charge: &str) -> Result<(Client, i32)> {
    let c = client(t.owner_url()).await?;
    c.batch_execute(&format!(
        "BEGIN; UPDATE money_line SET charge = {charge} WHERE tenant_id = 1 AND id = {id}"
    ))
    .await?;
    let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).await?.get(0);
    Ok((c, pid))
}

/// The `charge` of row `id` as text, read by the owner.
async fn charge_of(t: &TestDb, id: i64) -> Result<Option<String>> {
    let owner = client(t.owner_url()).await?;
    let row = owner
        .query_one(
            "SELECT charge::text FROM money_line WHERE tenant_id = 1 AND id = $1",
            &[&id],
        )
        .await?;
    Ok(row.get(0))
}

/// A page of tenant 1 opened with a lock wait of 1 ms: any row lock it waits for fails it (`55P03`).
async fn impatient_page(t: &TestDb) -> std::result::Result<Recut, DbError> {
    let opening = Opening {
        lock: Some(std::time::Duration::from_millis(1)),
        ..Opening::default()
    };
    let tx = t.db().begin_with(TenantId(1), opening).await?;
    let done = tx.recut(&page(1, 0, 100)).await?;
    tx.commit().await?;
    Ok(done)
}

#[tokio::test]
async fn a_recut_page_passes_a_held_row_it_need_not_recut() -> Result {
    let t = migrated().await?;
    let (fits, recut) = held_pair(&t).await?;
    // Another transaction holds the row that fits: the page reads without a lock and its update
    // touches only the row it re-cuts, so it never waits (#939).
    let (hold, _) = holder(&t, fits, "3").await?;
    let done = impatient_page(&t).await?;
    assert_eq!((done.rows, done.recut), (2, 1), "{done:?}");
    hold.batch_execute("ROLLBACK").await?;
    assert_eq!(charge_of(&t, fits).await?.as_deref(), Some("2"));
    assert_eq!(charge_of(&t, recut).await?.as_deref(), Some("1.500"));
    Ok(())
}

#[tokio::test]
async fn a_recut_page_waits_for_a_held_row_it_recuts() -> Result {
    let t = migrated().await?;
    let (_, recut) = held_pair(&t).await?;
    // The row to re-cut is held: the update takes its lock, so the page waits, and past its lock
    // wait it fails like any busy page, tried again by the step.
    let (hold, _) = holder(&t, recut, "1.500000").await?;
    let e = impatient_page(&t)
        .await
        .err()
        .ok_or("the page waited for nothing")?;
    assert_eq!(e.sqlstate(), Some("55P03"), "{e}");
    hold.batch_execute("ROLLBACK").await?;
    assert_eq!(charge_of(&t, recut).await?.as_deref(), Some("1.500000"));
    Ok(())
}

#[tokio::test]
async fn a_recut_page_rechecks_a_row_changed_while_it_waits() -> Result {
    let t = migrated().await?;
    let (_, recut) = held_pair(&t).await?;
    // The holder sets the row to re-cut to 2, which needs none, and commits only once the page
    // waits for it: the page read 1.500000, and its update re-tests the row as committed, so it
    // never writes a cut of the value it read over the 2 (a lost update).
    let (hold, pid) = holder(&t, recut, "2").await?;
    let db = t.db().clone();
    let paging = tokio::spawn(async move {
        let tx = db.begin(TenantId(1)).await?;
        let done = tx.recut(&page(1, 0, 100)).await?;
        tx.commit().await?;
        std::result::Result::<Recut, DbError>::Ok(done)
    });
    let watch = client(t.owner_url()).await?;
    let started = std::time::Instant::now();
    loop {
        let waiting: i64 = watch
            .query_one(
                &format!(
                    "SELECT count(*) FROM pg_stat_activity WHERE {pid} = ANY (pg_blocking_pids(pid))"
                ),
                &[],
            )
            .await?
            .get(0);
        if waiting == 1 {
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the page never waited"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    hold.batch_execute("COMMIT").await?;
    let done = paging.await??;
    assert_eq!((done.rows, done.recut), (2, 0), "{done:?}");
    assert_eq!(charge_of(&t, recut).await?.as_deref(), Some("2"));
    Ok(())
}
