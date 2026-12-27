//! What declaring a statement's parameter types costs (docs/decisions.md 3 "Values travel as text
//! parameters with declared types", #824): the scan of the SQL that every statement sent unprepared
//! runs before its Bind (a prepared one carries its types and skips it), over a rendered list read
//! with a day in a zone, two lists, a number, a text pattern and the keyset: eleven parameters.
//!
//! `declare <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out. The scan allocates nothing: 0 heap blocks.

use std::hint::black_box;
use std::sync::Arc;

use tokio_postgres::types::Type;
use zn_sql::Ident;
use zn_sql::query::{CmpOp, Col, Cond, Dir, LocalTime, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::render::scoped_select;

fn col(alias: &str, column: &str) -> Result<Col, Box<dyn std::error::Error>> {
    Ok(Col {
        alias: Ident::new(alias)?,
        column: Ident::new(column)?,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let at = |local: &str| LocalTime {
        local: local.to_owned(),
        zone: Arc::from("Europe/Berlin"),
    };
    let select = Select {
        tenant: TenantId(1),
        from: TableRef {
            table: Ident::new("demo_item")?,
            alias: Ident::new("l")?,
        },
        columns: ["id", "name", "amount", "due", "seen"]
            .iter()
            .map(|c| col("l", c))
            .collect::<Result<_, _>>()?,
        filter: Cond::And(vec![
            Cond::Local {
                col: col("l", "seen")?,
                op: CmpOp::Ge,
                at: at("2026-06-10"),
            },
            Cond::Local {
                col: col("l", "seen")?,
                op: CmpOp::Lt,
                at: at("2026-06-11"),
            },
            Cond::In {
                col: col("l", "due")?,
                values: ["2026-06-02", "2026-06-10", "2026-07-01"]
                    .map(|d| Value::Date(d.to_owned()))
                    .to_vec(),
                negated: false,
            },
            Cond::In {
                col: col("l", "group")?,
                values: (1..=20).map(Value::Int).collect(),
                negated: false,
            },
            Cond::Cmp {
                col: col("l", "amount")?,
                op: CmpOp::Gt,
                value: Value::Decimal("10.50".to_owned()),
            },
            Cond::Like {
                col: col("l", "name")?,
                pattern: "a%".to_owned(),
                case_insensitive: true,
                negated: false,
            },
            Cond::Cmp {
                col: col("l", "id")?,
                op: CmpOp::Gt,
                value: Value::Int(1_000),
            },
        ]),
        order: vec![OrderBy {
            col: col("l", "id")?,
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: Some(80),
        offset: None,
    };
    let st = scoped_select(&select)?;
    let mut types = vec![Type::UNKNOWN; st.params.len()];
    for _ in 0..n {
        zn_sql::param::declared(black_box(&st.sql), black_box(&mut types));
    }
    black_box(&types);
    Ok(())
}
