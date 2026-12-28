//! What rendering a confirm's sequence draw costs (docs/decisions.md 7.17 part 3, part 7, #557):
//! `zn_sql::sequence::draw` for one order confirmed on its own: one table, one field numbered when
//! its `state` becomes `confirmed`, scoped by `company`, dated by `quoted_on`, reset monthly,
//! formatted `ORD-{yy}{month}-{n:4}`, one id. The render the write path runs before it sends the
//! draw with its `COMMIT`; nothing is sent.
//!
//! `sequence_draw <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N
//! iterations and divides the difference by N, so start-up cancels out. The render allocates (its
//! text, its parameters and their texts).

use std::hint::black_box;

use zn_sql::Ident;
use zn_sql::query::TenantId;
use zn_sql::sequence::{Assign, Draw, Kind, Numbered, Part, Reset, Target, draw};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let field = Numbered {
        model: "sales:1".to_owned(),
        field: "sales:12".to_owned(),
        column: Ident::new("number")?,
        parts: vec![
            Part::Text("ORD-".to_owned()),
            Part::Yy,
            Part::Month,
            Part::Text("-".to_owned()),
            Part::Counter { width: 4 },
        ],
        reset: Reset::Month,
        scope: vec![Ident::new("company")?],
        date: Some(Ident::new("quoted_on")?),
        assign: Assign::When {
            column: Ident::new("state")?,
            values: vec!["confirmed".to_owned()],
        },
        start: 1,
        kind: Kind::Gapless,
    };
    let d = Draw {
        tenant: TenantId(1),
        tables: vec![(
            Ident::new("sales_order")?,
            vec![Target {
                field: &field,
                ids: vec![1_042],
                kept: vec![],
            }],
        )],
    };
    for _ in 0..n {
        black_box(draw(black_box(&d))?);
    }
    Ok(())
}
