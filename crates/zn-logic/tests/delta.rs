//! Delta recompute against Postgres 18 as `zn_app` with row-level security forced (docs/decisions.md
//! 4 "Delta recompute"): 1,000 random child creates, updates (amount, rate and owner) and deletes over
//! 20 owners in two tenants holding the same owner ids; after each step every owner's sum moved by
//! `zn_logic::formula::delta` and `zn_sql::query::Adjust` equals a full `Recompute` to the last digit.

#![allow(clippy::unwrap_used)]

use std::error::Error;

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
