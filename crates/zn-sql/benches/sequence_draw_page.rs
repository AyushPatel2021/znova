//! What rendering a page's sequence draw costs (docs/decisions.md 7.17 parts 3 and 7, #557): a
//! create of 1,000 records numbered by two fields as they are made, one `fast` and one `gapless`,
//! with 10 numbers the write keeps on the gapless one. Kept apart from `sequence_draw` so the band
//! of this larger render never hides a change of the one-record render. Nothing is sent.
//!
//! `sequence_draw_page <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N
//! iterations (declared under `[package.metadata.zn-bench.iterations]`) and divides the difference
//! by N. The render allocates (its text, its parameters and the id lists' texts).

use std::hint::black_box;

use zn_sql::Ident;
use zn_sql::query::TenantId;
use zn_sql::sequence::{Assign, Draw, Kept, Kind, Numbered, Part, Reset, Target, draw};

fn field(column: &str, stable: u32, kind: Kind) -> Result<Numbered, Box<dyn std::error::Error>> {
    Ok(Numbered {
        model: "demo:1".to_owned(),
        field: format!("demo:{stable}"),
        column: Ident::new(column)?,
        parts: vec![
            Part::Text("D-".to_owned()),
            Part::Year,
            Part::Text("-".to_owned()),
            Part::Counter { width: 6 },
        ],
        reset: Reset::Year,
        scope: vec![Ident::new("company")?],
        date: Some(Ident::new("dated")?),
        assign: Assign::Create,
        start: 1,
        kind,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let fast = field("code", 4, Kind::Fast)?;
    let gapless = field("number", 2, Kind::Gapless)?;
    let ids: Vec<i64> = (10_001..=11_000).collect();
    let kept: Vec<Kept> = (0..10)
        .map(|i| Kept {
            id: 20_001 + i,
            n: 500 + i,
            year: Some(2026),
            yy: None,
            month: None,
            day: None,
        })
        .collect();
    let d = Draw {
        tenant: TenantId(1),
        tables: vec![(
            Ident::new("demo_doc")?,
            vec![
                Target {
                    field: &fast,
                    ids: ids.clone(),
                    kept: vec![],
                },
                Target {
                    field: &gapless,
                    ids,
                    kept,
                },
            ],
        )],
    };
    for _ in 0..n {
        black_box(draw(black_box(&d))?);
    }
    Ok(())
}
