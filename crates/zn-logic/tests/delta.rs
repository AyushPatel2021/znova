//! Delta recompute against Postgres 18 as `zn_app` with row-level security forced (docs/decisions.md
//! 4 "Delta recompute"): 1,000 random child creates, updates (amount, rate and owner) and deletes over
//! 20 owners in two tenants holding the same owner ids; after each step every owner's sum moved by
//! `zn_logic::formula::delta` and `zn_sql::query::Adjust` equals a full `Recompute` to the last digit.
//! The same for a sum of the children's money cut to the currency (`delta_money`, decisions 7.20
//! part 5, O8), whose currencies differ per tenant: each step equals the full recompute, or both
//! refuse a child in another currency.

#![allow(clippy::unwrap_used)]

use std::error::Error;
use std::fmt::Write as _;

use zn_engine::manifest::Formula;
use zn_logic::decimal::Dec;
use zn_logic::formula::{Relation, RowSource, delta};
use zn_sql::Ident;
use zn_sql::Tx;
use zn_sql::query::{
    Adjust, Col, Cond, Delete, Dir, Expr, Insert, OrderBy, Recompute, Rounding, Rows, Select,
    Stored, Sum, TableRef, TenantId, Update, Value,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const OWNERS: i64 = 20;
const STEPS: usize = 1000;

/// Owners 1..=20 in tenants 1 and 2 (the same ids), written before row-level security is on, and
/// their lines.
fn setup() -> String {
    let p = zn_sql::TENANT_POLICY_EXPR;
    format!(
        "CREATE TABLE delta_owner (
           tenant_id bigint NOT NULL,
           id bigint NOT NULL,
           total numeric(14,2) NOT NULL DEFAULT 0,
           full_total numeric(14,2),
           PRIMARY KEY (tenant_id, id)
         );
         INSERT INTO delta_owner (tenant_id, id) SELECT t, g FROM generate_series(1, 2) t, generate_series(1, {OWNERS}) g;
         CREATE TABLE delta_line (
           tenant_id bigint NOT NULL,
           id bigint GENERATED ALWAYS AS IDENTITY,
           owner bigint,
           amount numeric(12,2),
           rate numeric(6,4),
           PRIMARY KEY (tenant_id, id)
         );
         CREATE INDEX delta_line_owner ON delta_line (tenant_id, owner);
         ALTER TABLE delta_owner ENABLE ROW LEVEL SECURITY;
         ALTER TABLE delta_owner FORCE ROW LEVEL SECURITY;
         CREATE POLICY tenant ON delta_owner USING ({p}) WITH CHECK ({p});
         ALTER TABLE delta_line ENABLE ROW LEVEL SECURITY;
         ALTER TABLE delta_line FORCE ROW LEVEL SECURITY;
         CREATE POLICY tenant ON delta_line USING ({p}) WITH CHECK ({p});"
    )
}

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

/// `total = sum(lines, round(amount x rate, 2, half_even))`.
fn formula() -> Formula {
    serde_json::from_value(serde_json::json!({"op": "sum", "path": "lines", "of": {
        "op": "mul", "args": [{"field": "amount"}, {"field": "rate"}], "scale": 2, "mode": "half_even"}}))
    .unwrap()
}

/// The same formula as `Compiler::formula` renders it, into `full_total` for every owner.
fn full(tenant: TenantId) -> Recompute {
    let term = Expr::Round {
        arg: Box::new(Expr::Mul(
            Box::new(Expr::Col {
                col: col("f1", "amount"),
                stored: Stored::Fixed {
                    precision: 12,
                    scale: 2,
                },
            }),
            Box::new(Expr::Col {
                col: col("f1", "rate"),
                stored: Stored::Fixed {
                    precision: 6,
                    scale: 4,
                },
            }),
        )),
        scale: zn_sql::query::Scale::Digits(2),
        mode: Rounding::HalfEven,
    };
    Recompute {
        tenant,
        from: TableRef {
            table: id("delta_owner"),
            alias: id("t0"),
        },
        set: vec![(
            id("full_total"),
            Expr::Sum(Box::new(Sum {
                rows: Rows::Children {
                    from: TableRef {
                        table: id("delta_line"),
                        alias: id("f1"),
                    },
                    inverse: id("owner"),
                },
                of: term,
                mix: None,
            })),
        )],
        rows: Cond::True,
    }
}

/// One line as the formula reads it.
#[derive(Debug, Clone)]
struct Line {
    id: i64,
    owner: Option<i64>,
    amount: Option<String>,
    rate: Option<String>,
}

impl RowSource for Line {
    fn value(&self, path: &str) -> Option<Dec> {
        let text = match path {
            "owner" => self.owner.map(|o| o.to_string()),
            "amount" => self.amount.clone(),
            "rate" => self.rate.clone(),
            _ => None,
        };
        text.map(|t| t.parse().unwrap())
    }

    fn rows(&self, _: &str) -> &[Self] {
        &[]
    }
}

/// splitmix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// An owner, sometimes none.
    fn owner(&mut self) -> Option<i64> {
        (self.below(10) != 0).then(|| i64::try_from(1 + self.below(20)).unwrap())
    }

    /// `numeric(12,2)` or `numeric(6,4)` text, either sign, sometimes empty; ties at 2 decimals
    /// come up often (amount x rate has 6 decimals).
    fn decimal(&mut self, scale: u32) -> Option<String> {
        if self.below(12) == 0 {
            return None;
        }
        let units = i64::try_from(self.below(2_000_000)).unwrap() - 1_000_000;
        let d = Dec::new(
            zn_logic::decimal::Big::from_u64(units.unsigned_abs()),
            u16::try_from(scale).unwrap(),
        )
        .unwrap();
        let text = d.to_string();
        Some(if units < 0 { format!("-{text}") } else { text })
    }
}

fn values(line: &Line) -> Vec<Option<Value>> {
    vec![
        line.owner.map(Value::Int),
        line.amount.clone().map(Value::Decimal),
        line.rate.clone().map(Value::Decimal),
    ]
}

#[tokio::test]
async fn a_delta_per_child_write_keeps_every_sum_equal_to_a_full_recompute() -> Result {
    let t = TestDb::new("delta", &setup()).await?;
    let f = formula();
    let mut rng = Rng(0x0DE1_7A00);
    let mut lines: [Vec<Line>; 2] = [Vec::new(), Vec::new()];
    let mut adjusted = 0usize;
    for step in 0..STEPS {
        let which = usize::try_from(rng.below(2)).unwrap();
        let tenant = TenantId(i64::try_from(which).unwrap() + 1);
        let tx = t.db().begin(tenant).await?;
        let mine = &mut lines[which];
        let (old, new) = write_one(&tx, tenant, &mut rng, mine).await?;
        let deltas = delta(
            &f,
            Relation::Children { inverse: "owner" },
            old.as_ref(),
            new.as_ref(),
        )?
        .unwrap_or_else(|| panic!("a plain sum follows"));
        if !deltas.is_empty() {
            adjusted += 1;
            tx.adjust(&Adjust {
                tenant,
                table: id("delta_owner"),
                column: id("total"),
                stored: Stored::Fixed {
                    precision: 14,
                    scale: 2,
                },
                owners: deltas.iter().map(|(o, _)| *o).collect(),
                deltas: deltas.iter().map(|(_, d)| d.to_string()).collect(),
                currencies: None,
            })
            .await?;
        }
        assert_adjusted(&tx, tenant, step).await?;
        tx.commit().await?;
    }
    assert!(adjusted > STEPS / 2, "most steps moved a sum: {adjusted}");
    assert!(lines.iter().all(|l| !l.is_empty()));
    Ok(())
}

/// One random child write in `tenant`: a create, an update of one field, or a delete; the line
/// before and after it.
async fn write_one(
    tx: &Tx,
    tenant: TenantId,
    rng: &mut Rng,
    mine: &mut Vec<Line>,
) -> Result<(Option<Line>, Option<Line>)> {
    Ok(match (rng.below(4), mine.is_empty()) {
        (0 | 1, _) | (_, true) => {
            let mut line = Line {
                id: 0,
                owner: rng.owner(),
                amount: rng.decimal(2),
                rate: rng.decimal(4),
            };
            let rows = tx
                .insert(&Insert {
                    tenant,
                    table: id("delta_line"),
                    alias: id("t0"),
                    columns: vec![id("owner"), id("amount"), id("rate")],
                    computed: Vec::new(),
                    rows: vec![values(&line)],
                    returning: vec![id("id")],
                    money: Vec::new(),
                })
                .await?;
            let Some(Some(Value::Int(new_id))) = rows[0].first() else {
                panic!("an id");
            };
            line.id = *new_id;
            mine.push(line.clone());
            (None, Some(line))
        }
        (2, false) => {
            let k = usize::try_from(rng.below(u64::try_from(mine.len()).unwrap())).unwrap();
            let old = mine[k].clone();
            let mut line = old.clone();
            match rng.below(3) {
                0 => line.amount = rng.decimal(2),
                1 => line.rate = rng.decimal(4),
                _ => line.owner = rng.owner(),
            }
            let changed = tx
                .update(&Update {
                    tenant,
                    from: TableRef {
                        table: id("delta_line"),
                        alias: id("t0"),
                    },
                    columns: vec![id("owner"), id("amount"), id("rate")],
                    computed: Vec::new(),
                    rows: vec![(line.id, values(&line))],
                    filter: Cond::True,
                    old: Vec::new(),
                    money: Vec::new(),
                })
                .await?;
            assert_eq!(changed, 1);
            mine[k] = line.clone();
            (Some(old), Some(line))
        }
        _ => {
            let k = usize::try_from(rng.below(u64::try_from(mine.len()).unwrap())).unwrap();
            let old = mine.remove(k);
            tx.delete(&Delete {
                tenant,
                from: TableRef {
                    table: id("delta_line"),
                    alias: id("t0"),
                },
                ids: vec![old.id],
                filter: Cond::True,
            })
            .await?;
            (Some(old), None)
        }
    })
}

/// Recomputes every owner of `tenant` in full and checks it equals the adjusted sum.
async fn assert_adjusted(tx: &Tx, tenant: TenantId, step: usize) -> Result {
    tx.recompute(&full(tenant)).await?;
    let rows = tx
        .select(&Select {
            tenant,
            from: TableRef {
                table: id("delta_owner"),
                alias: id("s"),
            },
            columns: vec![col("s", "id"), col("s", "total"), col("s", "full_total")],
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("s", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    assert_eq!(
        rows.len(),
        usize::try_from(OWNERS).unwrap(),
        "only this tenant's owners"
    );
    for row in &rows {
        assert_eq!(row[1], row[2], "step {step}, tenant {tenant:?}: {row:?}");
    }
    Ok(())
}

// ── Children's money (docs/decisions.md 7.20 part 5, O8) ──

/// Currencies 1 and 2 in both tenants with other decimals (tenant 1: 2 and 3; tenant 2: 3 and 0),
/// owners in currency `1 + id % 2`, and lines whose `charge` is money in their own `currency`.
fn money_setup() -> String {
    let p = zn_sql::TENANT_POLICY_EXPR;
    let mut sql = format!(
        "CREATE TABLE delta_cur (
           tenant_id bigint NOT NULL,
           id bigint NOT NULL,
           decimals int8,
           PRIMARY KEY (tenant_id, id)
         );
         INSERT INTO delta_cur VALUES (1, 1, 2), (1, 2, 3), (2, 1, 3), (2, 2, 0);
         CREATE TABLE delta_mowner (
           tenant_id bigint NOT NULL,
           id bigint NOT NULL,
           currency bigint NOT NULL,
           total numeric NOT NULL DEFAULT 0,
           full_total numeric,
           PRIMARY KEY (tenant_id, id)
         );
         INSERT INTO delta_mowner (tenant_id, id, currency)
           SELECT t, g, 1 + g % 2 FROM generate_series(1, 2) t, generate_series(1, {OWNERS}) g;
         CREATE TABLE delta_mline (
           tenant_id bigint NOT NULL,
           id bigint GENERATED ALWAYS AS IDENTITY,
           owner bigint,
           currency bigint,
           charge numeric,
           PRIMARY KEY (tenant_id, id)
         );
         CREATE INDEX delta_mline_owner ON delta_mline (tenant_id, owner);"
    );
    for t in ["delta_cur", "delta_mowner", "delta_mline"] {
        write!(
            sql,
            "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY;
             ALTER TABLE {t} FORCE ROW LEVEL SECURITY;
             CREATE POLICY tenant ON {t} USING ({p}) WITH CHECK ({p});"
        )
        .unwrap();
    }
    sql
}

fn currencies() -> zn_sql::query::CurrencyTable {
    zn_sql::query::CurrencyTable {
        table: id("delta_cur"),
        decimals: id("decimals"),
    }
}

/// `total = round(sum(lines.charge), "currency")`.
fn money_formula() -> Formula {
    serde_json::from_value(serde_json::json!({"op": "round", "args": [
        {"op": "sum", "path": "lines", "of": {"field": "charge"}}], "scale": "currency"}))
    .unwrap()
}

/// The same formula as `Compiler::formula` renders it (the money hop, the mix against the owner's
/// currency), into `full_total` for every owner.
fn money_full(tenant: TenantId) -> Recompute {
    let owner = col("t0", "currency");
    Recompute {
        tenant,
        from: TableRef {
            table: id("delta_mowner"),
            alias: id("t0"),
        },
        set: vec![(
            id("full_total"),
            Expr::Money(Box::new(zn_sql::query::Money {
                currency: owner.clone(),
                table: currencies(),
                value: Expr::Round {
                    arg: Box::new(Expr::Sum(Box::new(Sum {
                        rows: Rows::Children {
                            from: TableRef {
                                table: id("delta_mline"),
                                alias: id("f1"),
                            },
                            inverse: id("owner"),
                        },
                        of: Expr::Col {
                            col: col("f1", "charge"),
                            stored: Stored::Exact,
                        },
                        mix: Some(zn_sql::query::Mix {
                            term: id("currency"),
                            owner: Some(owner),
                        }),
                    }))),
                    scale: zn_sql::query::Scale::Currency,
                    mode: Rounding::HalfUp,
                },
            })),
        )],
        rows: Cond::True,
    }
}

#[derive(Debug, Clone)]
struct MoneyLine {
    id: i64,
    owner: Option<i64>,
    currency: Option<i64>,
    charge: Option<String>,
}

impl RowSource for MoneyLine {
    fn value(&self, path: &str) -> Option<Dec> {
        let text = match path {
            "owner" => self.owner.map(|o| o.to_string()),
            "currency" => self.currency.map(|c| c.to_string()),
            "charge" => self.charge.clone(),
            _ => None,
        };
        text.map(|t| t.parse().unwrap())
    }

    fn rows(&self, _: &str) -> &[Self] {
        &[]
    }
}

fn charge_values(line: &MoneyLine) -> Vec<Option<Value>> {
    vec![
        line.owner.map(Value::Int),
        line.currency.map(Value::Int),
        line.charge.clone().map(Value::Decimal),
    ]
}

/// The decimals of `currency` in `tenant` (the `money_setup` rows).
fn decimals_of(tenant: i64, currency: i64) -> u32 {
    match (tenant, currency) {
        (1, 1) => 2,
        (1, 2) | (2, 1) => 3,
        _ => 0,
    }
}

/// A line for `owner` (its currency mostly the owner's, sometimes the other or none) with a
/// charge that fits its currency, sometimes empty.
fn random_charge(rng: &mut Rng, tenant: i64, owner: Option<i64>) -> (Option<i64>, Option<String>) {
    let own = owner.map_or(1, |o| 1 + o % 2);
    let currency = match rng.below(8) {
        0 => None,
        1 => Some(3 - own),
        _ => Some(own),
    };
    let charge = currency.and_then(|c| rng.decimal(decimals_of(tenant, c)));
    (currency, charge)
}

fn fit_charge() -> Vec<zn_sql::query::Fit> {
    vec![zn_sql::query::Fit {
        column: id("charge"),
        currency: id("currency"),
        table: currencies(),
        at: 0,
    }]
}

#[tokio::test]
async fn a_money_delta_per_child_write_equals_a_full_recompute_or_both_refuse() -> Result {
    let t = TestDb::new("delta", &money_setup()).await?;
    money_functions(&t).await?;
    let f = money_formula();
    let mut rng = Rng(0x00C0_FFEE);
    let mut lines: [Vec<MoneyLine>; 2] = [Vec::new(), Vec::new()];
    let (mut adjusted, mut refused) = (0usize, 0usize);
    for step in 0..STEPS {
        let which = usize::try_from(rng.below(2)).unwrap();
        let tenant = TenantId(i64::try_from(which).unwrap() + 1);
        let (old, planned) = plan_charge(&mut rng, tenant.0, &lines[which]);
        let tx = t.db().begin(tenant).await?;
        let new = apply_charge(&tx, tenant, old.as_ref(), planned.as_ref()).await?;
        let moved = zn_logic::formula::delta_money(
            &f,
            Relation::Children { inverse: "owner" },
            "currency",
            old.as_ref(),
            new.as_ref(),
        );
        let applied = match moved {
            Err(fault) => {
                assert_eq!(fault.code(), "ZN-H871", "step {step}");
                false
            }
            Ok(found) => {
                let d = found.unwrap_or_else(|| panic!("a cut sum of money follows"));
                d.owners.is_empty()
                    || tx
                        .adjust(&Adjust {
                            tenant,
                            table: id("delta_mowner"),
                            column: id("total"),
                            stored: Stored::Exact,
                            owners: d.owners.clone(),
                            deltas: d.deltas.iter().map(ToString::to_string).collect(),
                            currencies: Some(zn_sql::query::AdjustMix {
                                owner: id("currency"),
                                of: d.currencies.clone(),
                            }),
                        })
                        .await
                        .map_err(|e| assert_eq!(e.code(), "ZN-S362", "step {step}: {e}"))
                        .is_ok()
            }
        };
        if applied {
            adjusted += 1;
            assert_money_adjusted(&tx, tenant, step).await?;
            tx.commit().await?;
            let mine = &mut lines[which];
            mine.retain(|l| old.as_ref().is_none_or(|o| o.id != l.id));
            mine.extend(new);
        } else {
            refused += 1;
            tx.rollback().await?;
            // The same write recomputed in full refuses too: it mixes currencies.
            let tx = t.db().begin(tenant).await?;
            apply_charge(&tx, tenant, old.as_ref(), planned.as_ref()).await?;
            let full = tx.recompute(&money_full(tenant)).await;
            assert_eq!(
                full.map_err(|e| e.code()),
                Err("ZN-S362"),
                "step {step}: the full recompute must refuse what the delta refused"
            );
            tx.rollback().await?;
        }
    }
    assert!(adjusted > STEPS / 2, "most steps moved a sum: {adjusted}");
    assert!(refused > 10, "some steps mixed currencies: {refused}");
    Ok(())
}

/// One random child write of `tenant` over its `lines`: the line before (none for a create) and
/// after (none for a delete).
fn plan_charge(
    rng: &mut Rng,
    tenant: i64,
    lines: &[MoneyLine],
) -> (Option<MoneyLine>, Option<MoneyLine>) {
    match (rng.below(4), lines.is_empty()) {
        (0 | 1, _) | (_, true) => {
            let owner = rng.owner();
            let (currency, charge) = random_charge(rng, tenant, owner);
            let line = MoneyLine {
                id: 0,
                owner,
                currency,
                charge,
            };
            (None, Some(line))
        }
        (2, false) => {
            let k = usize::try_from(rng.below(u64::try_from(lines.len()).unwrap())).unwrap();
            let old = lines[k].clone();
            let mut line = old.clone();
            match rng.below(3) {
                0 => {
                    line.charge = line
                        .currency
                        .and_then(|c| rng.decimal(decimals_of(tenant, c)));
                }
                1 => (line.currency, line.charge) = random_charge(rng, tenant, line.owner),
                _ => line.owner = rng.owner(),
            }
            (Some(old), Some(line))
        }
        _ => {
            let k = usize::try_from(rng.below(u64::try_from(lines.len()).unwrap())).unwrap();
            (Some(lines[k].clone()), None)
        }
    }
}

/// Writes the change from `old` to `new` in `tx`, the charge fitted to its currency; the line as
/// written (its id given by the insert).
async fn apply_charge(
    tx: &Tx,
    tenant: TenantId,
    old: Option<&MoneyLine>,
    new: Option<&MoneyLine>,
) -> Result<Option<MoneyLine>> {
    let table = TableRef {
        table: id("delta_mline"),
        alias: id("t0"),
    };
    let columns = vec![id("owner"), id("currency"), id("charge")];
    Ok(match (old, new) {
        (None, Some(line)) => {
            let rows = tx
                .insert(&Insert {
                    tenant,
                    table: id("delta_mline"),
                    alias: id("t0"),
                    columns,
                    computed: Vec::new(),
                    rows: vec![charge_values(line)],
                    returning: vec![id("id")],
                    money: fit_charge(),
                })
                .await?;
            let Some(Some(Value::Int(new_id))) = rows[0].first() else {
                panic!("an id");
            };
            Some(MoneyLine {
                id: *new_id,
                ..line.clone()
            })
        }
        (Some(_), Some(line)) => {
            let changed = tx
                .update(&Update {
                    tenant,
                    from: table,
                    columns,
                    computed: Vec::new(),
                    rows: vec![(line.id, charge_values(line))],
                    filter: Cond::True,
                    old: Vec::new(),
                    money: fit_charge(),
                })
                .await?;
            assert_eq!(changed, 1);
            Some(line.clone())
        }
        (Some(line), None) => {
            tx.delete(&Delete {
                tenant,
                from: table,
                ids: vec![line.id],
                filter: Cond::True,
            })
            .await?;
            None
        }
        (None, None) => None,
    })
}

/// Recomputes every owner of `tenant` in full and checks it equals the adjusted sum, as numbers
/// (the adjusted one keeps the scale its deltas had, the recompute the currency's).
async fn assert_money_adjusted(tx: &Tx, tenant: TenantId, step: usize) -> Result {
    tx.recompute(&money_full(tenant)).await?;
    let rows = tx
        .select(&Select {
            tenant,
            from: TableRef {
                table: id("delta_mowner"),
                alias: id("s"),
            },
            columns: vec![col("s", "id"), col("s", "total"), col("s", "full_total")],
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("s", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    assert_eq!(rows.len(), usize::try_from(OWNERS).unwrap());
    let number = |v: &Option<Value>| match v {
        Some(Value::Decimal(d)) => d.parse::<Dec>().unwrap(),
        other => panic!("step {step}: {other:?}"),
    };
    for row in &rows {
        assert_eq!(
            number(&row[1]).compare(&number(&row[2])),
            std::cmp::Ordering::Equal,
            "step {step}, tenant {tenant:?}: {row:?}"
        );
    }
    Ok(())
}

/// The money functions (`sql-0018-money`), migrated as the owner.
async fn money_functions(t: &TestDb) -> Result {
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    for entry in zn_sql::money::framework_migrations(&zn_sql::ddl::AppRole::new(id(&app))?)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(())
}
