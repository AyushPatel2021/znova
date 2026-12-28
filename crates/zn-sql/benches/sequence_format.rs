//! What rendering a number's format costs (docs/decisions.md 7.17 parts 1 and 7, #557), through
//! `zn_sql::sequence::probe`, which renders a counter with the same builders the draw uses: the
//! widest format (64 characters: literals, `{year}`, `{yy}`, `{month}`, `{day}` and `{n:18}`),
//! four scope values (two integers, two texts) and a daily reset. Nothing is sent.
//!
//! `sequence_format <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N
//! iterations and divides the difference by N, so start-up cancels out. The render allocates (its
//! text and its parameters).

use std::hint::black_box;

use zn_sql::query::TenantId;
use zn_sql::sequence::{Part, Reset, ScopeKind, probe};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    // DOCUMENT-{year}-{yy}/{month}/{day}-NUMBER-{n:18}-END-OF-THE-WIDE: 64 characters.
    let parts = vec![
        Part::Text("DOCUMENT-".to_owned()),
        Part::Year,
        Part::Text("-".to_owned()),
        Part::Yy,
        Part::Text("/".to_owned()),
        Part::Month,
        Part::Text("/".to_owned()),
        Part::Day,
        Part::Text("-NUMBER-".to_owned()),
        Part::Counter { width: 18 },
        Part::Text("-END-OF-THE-WIDE".to_owned()),
    ];
    let scope = [
        (ScopeKind::Int, Some("7".to_owned())),
        (ScopeKind::Text, Some("north".to_owned())),
        (ScopeKind::Int, Some("42".to_owned())),
        (ScopeKind::Text, Some("retail".to_owned())),
    ];
    for _ in 0..n {
        black_box(probe(
            TenantId(1),
            black_box(&parts),
            black_box(123_456_789),
            "2026-12-28",
            black_box(&scope),
            Reset::Day,
        )?);
    }
    Ok(())
}
