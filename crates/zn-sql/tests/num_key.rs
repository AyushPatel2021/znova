//! The key that sorts a number against Postgres 18 (docs/decisions.md 5 "Indexes for declared paths", *Number
//! keys*, #982): `zn_num_key` orders as `numeric` does over its whole range, and the trigger keeps a key column
//! right on every write of the application role, whoever wrote it and whatever the schema is called. What the
//! start accepts on a tenant table is in `tests/control.rs`.
//!
//! Not applicable here, by design: the one access path and tenant admission (a stored column no query names
//! yet), rate limits and constant time (no request, no token).

#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

#[path = "common/formula.rs"]
mod fixture;

use std::error::Error;

use fixture::{currencies, id, money_functions, table};
use tokio_postgres::{Client, NoTls};
use zn_sql::bulk::{Bulk, BulkModel, Kind};
use zn_sql::control::{Control, Migrator};
use zn_sql::ddl::{AppRole, DdlOp, NumberKey, TENANT_POLICY};
use zn_sql::query::{Cond, Fit, Insert, RecutPage, TenantId, Update, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Lines with a decimal and a money column, each with its key column, and the currency table: 3 decimals in
/// currency 7. `{policy}` is the tenant policy.
const SCHEMA: &str = r"
CREATE TABLE mcur (
  tenant_id bigint NOT NULL, id bigint NOT NULL, decimals bigint, PRIMARY KEY (tenant_id, id));
INSERT INTO mcur VALUES (1, 7, 3);
CREATE TABLE nk_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  version bigint NOT NULL DEFAULT 1,
  currency bigint,
  price numeric,
  charge numeric,
  note text,
  price__nk bytea,
  charge__nk bytea,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE mcur ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON mcur USING ({policy}) WITH CHECK ({policy});
ALTER TABLE nk_line ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON nk_line USING ({policy}) WITH CHECK ({policy});
";

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// The key op of `column` of `table`, named as the planner names it.
fn key_op(table: &str, column: &str) -> Result<DdlOp> {
    let key = format!("{column}__nk");
    Ok(DdlOp::NumberKey(NumberKey::new(
        id(&format!("{table}__{key}")),
        id(table),
        id(column),
        id(&key),
    )?))
}

/// The lines with their functions migrated and both keys kept. Each key op runs twice: it always runs, and a
/// second run changes nothing the tests see.
async fn keyed() -> Result<TestDb> {
    let t = TestDb::new(
        "sql",
        &SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?;
    money_functions(&t).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    for entry in zn_sql::num_key::framework_migrations(&app_role()?)? {
        m.apply(&entry).await?;
    }
    for column in ["price", "charge"] {
        let op = key_op("nk_line", column)?;
        assert!(m.apply_op(&op).await?, "{column}");
        assert!(m.apply_op(&op).await?, "{column} again");
    }
    m.unlock().await?;
    Ok(t)
}

async fn client(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

// ── the order of the keys ──

/// `nk_all(v)`: both signs of ten mantissas at every seventh power of ten from 1e-200 to 1e200, 3,000 mixed
/// numbers of 0 to 8 decimals, and the edges of `numeric`: the longest numbers, their neighbours and the
/// smallest ones, where the first digit's weight is the largest and the smallest there is.
const NUMBERS: &str = "
CREATE TEMPORARY TABLE nk_all (v numeric);
INSERT INTO nk_all SELECT s * m * 10::numeric ^ e
  FROM unnest(ARRAY[1, -1]) s,
    unnest(ARRAY[1, 1.5, 1.0001, 9999, 9999.9999, 10000, 10001, 5, 0.5, 99999999.00000001]) m,
    generate_series(-200, 200, 7) e;
INSERT INTO nk_all SELECT (g * 7919 % 100003 - 50000)::numeric / 10::numeric ^ (g % 9)
  FROM generate_series(1, 3000) g;
INSERT INTO nk_all SELECT s * v FROM unnest(ARRAY[1, -1]) s, unnest(ARRAY[
  (repeat('9', 131072) || '.' || repeat('9', 16383))::numeric, repeat('9', 131072)::numeric,
  (repeat('9', 131071) || '8')::numeric, 1e131071, ('1' || repeat('0', 131070) || '1')::numeric,
  9999e131068, 1e131068, 1e131067, 9999e131064, 1e-16380, 1e-16383]) v;
INSERT INTO nk_all VALUES ('NaN'), ('Infinity'), ('-Infinity'), (0), (0.000), (1.5), (1.500), (NULL);
";

/// The neighbours in `numeric`'s own order whose keys compare another way than they do, and the number of
/// neighbours compared.
const OUT_OF_ORDER: &str = "
SELECT count(*) FILTER (WHERE (v > before) <> (k > k_before) OR (v = before) <> (k = k_before)),
  count(before)
FROM (SELECT v, zn_num_key(v) AS k, lag(v) OVER w AS before, lag(zn_num_key(v)) OVER w AS k_before
  FROM nk_all WHERE v IS NOT NULL WINDOW w AS (ORDER BY v)) AS n";

#[tokio::test]
async fn the_key_orders_as_the_number() -> Result {
    let t = keyed().await?;
    let c = client(t.owner_url()).await?;
    c.batch_execute(NUMBERS).await?;
    let row = c.query_one(OUT_OF_ORDER, &[]).await?;
    let (wrong, compared): (i64, i64) = (row.get(0), row.get(1));
    assert_eq!(wrong, 0, "of {compared}");
    // 1,160 by power of ten, 3,000 mixed, 22 edges and 7 more; the first has no neighbour before it.
    assert_eq!(compared, 1160 + 3000 + 22 + 7 - 1);
    Ok(())
}

/// The keys of `numbers`, as hex text.
async fn keys(c: &Client, numbers: &[&str]) -> Result<Vec<Option<String>>> {
    let numbers: Vec<String> = numbers.iter().map(|n| (*n).to_owned()).collect();
    let rows = c
        .query(
            "SELECT encode(zn_num_key(n::numeric), 'hex') \
             FROM unnest($1::text[]) WITH ORDINALITY AS u (n, o) ORDER BY o",
            &[&numbers],
        )
        .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Stored keys are compared with new ones for as long as a column lives, so the bytes themselves are fixed.
#[tokio::test]
async fn equal_numbers_share_a_key() -> Result {
    let t = keyed().await?;
    let c = client(t.owner_url()).await?;
    for (same, key) in [
        (&["1.5", "1.50", "1.500000", "15e-1"][..], "81800000011388"),
        (&["0", "0.000", "-0.0"][..], "80"),
        (&["-2.5", "-2.500"][..], "7f7fff0001270d1388"),
        (&["10000", "1e4", "10000.00"][..], "8180010001"),
        (&["-1", "-1.0"][..], "7f7fff0001270f"),
    ] {
        for (n, k) in same.iter().zip(keys(&c, same).await?) {
            assert_eq!(k.as_deref(), Some(key), "{n}");
        }
    }
    let null: Option<Vec<u8>> = c.query_one("SELECT zn_num_key(NULL)", &[]).await?.get(0);
    assert_eq!(null, None);
    Ok(())
}

/// The first nine characters of `numbers`, in the order of the expression `by` over `n`.
async fn sorted(c: &Client, numbers: &Vec<String>, by: &str) -> Result<Vec<String>> {
    let sql = format!("SELECT left(n, 9) FROM unnest($1::text[]) AS u (n) ORDER BY {by}");
    let rows = c.query(&sql, &[numbers]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

#[tokio::test]
async fn nan_and_the_infinities_sort_as_numeric_does() -> Result {
    let t = keyed().await?;
    let c = client(t.owner_url()).await?;
    let longest = format!("{}.{}", "9".repeat(131_072), "9".repeat(16_383));
    let all = [
        "NaN",
        &longest,
        "Infinity",
        "0",
        &format!("-{longest}"),
        "-Infinity",
    ]
    .map(str::to_owned)
    .to_vec();
    let want = [
        "-Infinity",
        "-99999999",
        "0",
        "999999999",
        "Infinity",
        "NaN",
    ];
    assert_eq!(sorted(&c, &all, "n::numeric").await?, want);
    assert_eq!(sorted(&c, &all, "zn_num_key(n::numeric)").await?, want);
    assert_eq!(
        keys(&c, &["-Infinity", "Infinity", "NaN"]).await?,
        ["00", "fe", "ff"].map(|k| Some(k.to_owned()))
    );
    Ok(())
}

// ── the trigger ──

fn d(s: &str) -> Option<Value> {
    Some(Value::Decimal(s.to_owned()))
}

fn insert(rows: Vec<Vec<Option<Value>>>) -> Insert {
    Insert {
        tenant: TenantId(1),
        table: id("nk_line"),
        alias: id("t0"),
        columns: vec![id("currency"), id("price"), id("charge")],
        computed: Vec::new(),
        rows,
        returning: Vec::new(),
        money: Vec::new(),
    }
}

/// An update of `columns` of each row of `rows`.
fn update(columns: &[&str], rows: Vec<(i64, Vec<Option<Value>>)>) -> Update {
    Update {
        tenant: TenantId(1),
        from: table("nk_line", "t0"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: Vec::new(),
        rows,
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    }
}

/// Every line by id as `price charge`, `null` for none, each key checked against the function first.
async fn lines(c: &Client) -> Result<Vec<String>> {
    let rows = c
        .query(
            "SELECT coalesce(price::text, 'null') || ' ' || coalesce(charge::text, 'null'), \
             price__nk IS NOT DISTINCT FROM zn_num_key(price), \
             charge__nk IS NOT DISTINCT FROM zn_num_key(charge) FROM nk_line ORDER BY id",
            &[],
        )
        .await?;
    let mut out = Vec::new();
    for r in rows {
        let (text, price, charge): (String, bool, bool) = (r.get(0), r.get(1), r.get(2));
        assert!(
            price && charge,
            "{text}: price key {price}, charge key {charge}"
        );
        out.push(text);
    }
    Ok(out)
}

#[tokio::test]
async fn the_trigger_keeps_the_key_on_every_write() -> Result {
    let t = keyed().await?;
    let owner = client(t.owner_url()).await?;
    let currency = || Some(Value::Int(7));
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&insert(vec![
        vec![currency(), d("1.5"), d("-2.500000")],
        vec![currency(), None, d("0")],
    ]))
    .await?;
    tx.bulk_insert(&Bulk {
        tenant: TenantId(1),
        models: vec![BulkModel {
            insert: insert(vec![
                vec![currency(), d("10000"), None],
                vec![currency(), d("-0.01"), d("3.000000")],
            ]),
            kinds: vec![Kind::Int, Kind::Decimal, Kind::Decimal],
            fill: vec![],
            guard: vec![],
            parent: None,
            runs: None,
        }],
    })
    .await?;
    tx.commit().await?;
    assert_eq!(
        lines(&owner).await?,
        ["1.5 -2.500000", "null 0", "10000 null", "-0.01 3.000000"]
    );
    // Both keys at once, one alone, a number taken away and one given to a row without.
    let tx = t.db().begin(TenantId(1)).await?;
    let both = update(
        &["price", "charge"],
        vec![(1, vec![d("7"), d("8")]), (2, vec![d("9"), None])],
    );
    assert_eq!(tx.update(&both).await?, 2);
    let price = update(&["price"], vec![(3, vec![None]), (4, vec![d("-5")])]);
    assert_eq!(tx.update(&price).await?, 2);
    tx.commit().await?;
    assert_eq!(
        lines(&owner).await?,
        ["7 8", "9 null", "null null", "-5 3.000000"]
    );
    // The money re-cut writes the charge again with the currency's three decimals.
    let tx = t.db().begin(TenantId(1)).await?;
    let done = tx
        .recut(&RecutPage {
            tenant: TenantId(1),
            table: id("nk_line"),
            fits: vec![Fit {
                column: id("charge"),
                currency: id("currency"),
                table: currencies(),
                at: 0,
            }],
            after: 0,
            rows: 10,
        })
        .await?;
    tx.commit().await?;
    assert!(done.recut > 0, "{done:?}");
    assert_eq!(lines(&owner).await?[3], "-5 3.000");
    // A key given by hand gives way to the number's.
    owner
        .batch_execute(
            "INSERT INTO nk_line (tenant_id, price, price__nk) VALUES (1, 6, '\\x00'); \
             UPDATE nk_line SET price = 4, price__nk = '\\x00' WHERE price = 7; \
             MERGE INTO nk_line AS l USING (VALUES (9, 2)) AS v (old, new) ON l.price = v.old \
             WHEN MATCHED THEN UPDATE SET price = v.new",
        )
        .await?;
    let after = lines(&owner).await?;
    assert_eq!(after[..2], ["4 8", "2 null"]);
    assert_eq!(after[4], "6 null");
    Ok(())
}

#[tokio::test]
async fn an_update_of_another_column_leaves_the_key() -> Result {
    let t = keyed().await?;
    let owner = client(t.owner_url()).await?;
    // A mark no number has, put there by an update that names no number, so a later call of the trigger shows.
    owner
        .batch_execute(
            "INSERT INTO nk_line (tenant_id, price, charge) VALUES (1, 1, 2); \
             UPDATE nk_line SET price__nk = '\\xaa', charge__nk = '\\xaa'",
        )
        .await?;
    let marks = || async {
        let row = owner
            .query_one(
                "SELECT note, encode(price__nk, 'hex'), encode(charge__nk, 'hex') FROM nk_line",
                &[],
            )
            .await?;
        let found: (Option<String>, String, String) = (row.get(0), row.get(1), row.get(2));
        Ok::<_, Box<dyn Error>>(found)
    };
    let write = |q: Update| {
        let t = &t;
        async move {
            let tx = t.db().begin(TenantId(1)).await?;
            assert_eq!(tx.update(&q).await?, 1);
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(())
        }
    };
    let note = Some(Value::Text("seen".to_owned()));
    write(update(&["note"], vec![(1, vec![note])])).await?;
    let (aa, seen) = ("aa".to_owned(), Some("seen".to_owned()));
    assert_eq!(marks().await?, (seen.clone(), aa.clone(), aa.clone()));
    // One number written: its own key alone is made again.
    write(update(&["price"], vec![(1, vec![d("1")])])).await?;
    assert_eq!(marks().await?, (seen, "8180000001".to_owned(), aa));
    Ok(())
}

/// A schema with a quote and a capital in its name and a column named like a keyword. The start reads the same
/// text where `quote_all_identifiers` is on, and refuses the table once the trigger is off.
#[tokio::test]
async fn a_hostile_name_is_quoted() -> Result {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let c = client(t.owner_url()).await?;
    let (app, policy) = (app_role()?, zn_sql::TENANT_POLICY_EXPR);
    c.batch_execute(&format!(
        "CREATE SCHEMA \"We\"\"ird\"; GRANT USAGE ON SCHEMA \"We\"\"ird\" TO {app}; \
         SET search_path = \"We\"\"ird\"; \
         CREATE TABLE nk_odd (tenant_id bigint NOT NULL, \"order\" numeric, order__nk bytea); \
         ALTER TABLE nk_odd ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
         CREATE POLICY \"{TENANT_POLICY}\" ON nk_odd USING ({policy}) WITH CHECK ({policy}); \
         GRANT SELECT, INSERT ON nk_odd TO {app}"
    ))
    .await?;
    let mut ops: Vec<DdlOp> = zn_sql::num_key::framework_migrations(&app)?
        .into_iter()
        .flat_map(|m| m.ops)
        .collect();
    ops.push(key_op("nk_odd", "order")?);
    for sql in ops.iter().flat_map(DdlOp::statements) {
        c.batch_execute(&sql).await?;
    }
    c.batch_execute("INSERT INTO nk_odd (tenant_id, \"order\") VALUES (1, -2.5)")
        .await?;
    let row = c
        .query_one(
            "SELECT encode(k.order__nk, 'hex'), p.prosrc FROM nk_odd AS k, pg_proc AS p \
             WHERE p.proname = 'nk_odd__order__nk'",
            &[],
        )
        .await?;
    assert_eq!(row.get::<_, String>(0), "7f7fff0001270d1388");
    // The contract with the release before, character by character.
    assert_eq!(
        row.get::<_, String>(1),
        "BEGIN NEW.\"order__nk\" := \"We\"\"ird\".zn_num_key(NEW.\"order\"); RETURN NEW; END"
    );
    let db = t.name();
    c.batch_execute(&format!(
        "ALTER DATABASE \"{db}\" SET search_path = \"We\"\"ird\"; \
         ALTER DATABASE \"{db}\" SET quote_all_identifiers = on"
    ))
    .await?;
    let start = Control::connect(t.owner_url()).await?;
    assert_eq!(start.role_outside_app_set(app.ident(), false).await?, None);
    c.batch_execute("ALTER TABLE nk_odd DISABLE TRIGGER nk_odd__order__nk")
        .await?;
    let found = start.role_outside_app_set(app.ident(), false).await?;
    assert!(
        found.as_deref().is_some_and(|o| o.contains("nk_odd")),
        "{found:?}"
    );
    Ok(())
}
