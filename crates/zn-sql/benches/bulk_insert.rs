//! What a bulk insert page costs to render (docs/decisions.md 7.26 part 6, DD3, rule 20): 1,000
//! roots of 8 columns with a money fit and a runs sink, and 4,000 lines of 8 columns, 4 to a root,
//! rendered as the one statement the page sends. Each column is one array literal written straight
//! into its buffer, so the cost grows with the cells and the heap blocks with the columns.
//!
//! `bulk_insert <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use zn_sql::Ident;
use zn_sql::bulk::{Bulk, BulkModel, Kind, Parent, RunsInto};
use zn_sql::query::{CurrencyTable, Fit, Insert, TenantId, Value};
use zn_sql::render::bulk_insert;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn idents(names: &[&str]) -> Result<Vec<Ident>> {
    Ok(names
        .iter()
        .map(|n| Ident::new(n))
        .collect::<std::result::Result<_, _>>()?)
}

/// `n` rows of 8 values: a text, an integer, a decimal, a date, an instant, a flag, a JSON
/// document and an integer (the root's currency, a line's count).
fn rows(n: usize, prefix: &str) -> Vec<Vec<Option<Value>>> {
    (0..n)
        .map(|i| {
            vec![
                Some(Value::Text(format!("{prefix} {i}"))),
                Some(Value::Int(i64::try_from(i).unwrap_or(0))),
                Some(Value::Decimal(format!("{}.{:02}", i, i % 100))),
                Some(Value::Date(format!(
                    "2026-{:02}-{:02}",
                    i % 12 + 1,
                    i % 28 + 1
                ))),
                Some(Value::Timestamp(format!("2026-01-01T00:{:02}:00Z", i % 60))),
                Some(Value::Bool(i % 2 == 0)),
                (i % 3 != 0).then(|| Value::Json(serde_json::json!({"n": i, "tag": "x"}))),
                Some(Value::Int(7)),
            ]
        })
        .collect()
}

const KINDS: [Kind; 8] = [
    Kind::Text,
    Kind::Int,
    Kind::Decimal,
    Kind::Date,
    Kind::Timestamp,
    Kind::Bool,
    Kind::Json,
    Kind::Int,
];

fn main() -> Result<()> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let roots = BulkModel {
        insert: Insert {
            tenant: TenantId(1),
            table: Ident::new("sales_order")?,
            alias: Ident::new("t0")?,
            columns: idents(&[
                "name", "number", "amount", "due", "seen", "active", "data", "currency",
            ])?,
            computed: vec![],
            rows: rows(1_000, "order"),
            returning: vec![],
            money: vec![Fit {
                column: Ident::new("amount")?,
                currency: Ident::new("currency")?,
                table: CurrencyTable {
                    table: Ident::new("base_currency")?,
                    decimals: Ident::new("decimals")?,
                },
                at: 2,
            }],
        },
        kinds: KINDS.to_vec(),
        fill: vec![],
        guard: vec![],
        parent: None,
        runs: Some(RunsInto {
            table: Ident::new("id_map")?,
            keys: vec![
                (Ident::new("run")?, Value::Int(1)),
                (Ident::new("model")?, Value::Text("sales_order".into())),
            ],
            first_item: 1,
        }),
    };
    let lines = BulkModel {
        insert: Insert {
            tenant: TenantId(1),
            table: Ident::new("sales_line")?,
            alias: Ident::new("t0")?,
            columns: idents(&[
                "label", "seq", "price", "day", "at", "done", "meta", "count",
            ])?,
            computed: vec![],
            rows: rows(4_000, "line"),
            returning: vec![],
            money: vec![],
        },
        kinds: KINDS.to_vec(),
        fill: vec![],
        guard: vec![],
        parent: Some(Parent {
            model: 0,
            column: Ident::new("order")?,
            positions: (0..4_000).map(|i| i / 4 + 1).collect(),
        }),
        runs: None,
    };
    let page = Bulk {
        tenant: TenantId(1),
        models: vec![roots, lines],
    };
    for _ in 0..n {
        black_box(bulk_insert(black_box(&page))?);
    }
    Ok(())
}
