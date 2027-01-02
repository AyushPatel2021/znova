//! The board of `grouped` (20 groups by a required and a nullable key, a count and a sum, each
//! group listing 20 records of 8 columns with 2 references) with no index leading with its keys and
//! its records' order held by one: the small groups by one partitioned scan and the large ones
//! walked along the order index from their seek (docs/decisions.md section 5, *The bounded walk*,
//! #881), cut to the answer's cells as `grouped` does and rendered as the statement the database
//! receives. No database.
//!
//! `grouped_walk <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N
//! iterations and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use zn_sql::Ident;
use zn_sql::query::{
    Agg, Aggregate, CmpOp, Col, Cond, Dir, GroupRecords, GroupedRead, KeyPath, MAX_ANSWER_CELLS,
    OrderBy, RefJoin, Seek, TableRef, TenantId, Value, Walk,
};

fn ident(name: &str) -> Result<Ident, Box<dyn std::error::Error>> {
    Ok(Ident::new(name)?)
}

fn col(alias: &str, column: &str) -> Result<Col, Box<dyn std::error::Error>> {
    Ok(Col {
        alias: ident(alias)?,
        column: ident(column)?,
    })
}

/// A reference of the records to `table` under alias `alias`, joined on `column`.
fn reference(
    alias: &str,
    table: &str,
    column: &str,
) -> Result<RefJoin, Box<dyn std::error::Error>> {
    Ok(RefJoin {
        column: col("g1", column)?,
        from: TableRef {
            table: ident(table)?,
            alias: ident(alias)?,
        },
        filter: Cond::True,
        display: Some(ident("name")?),
        inner: false,
    })
}

/// The board's read before it is cut: 20 groups by `stage, owner`, 20 records each, the large
/// groups walked from their earliest `due`.
fn board() -> Result<GroupedRead, Box<dyn std::error::Error>> {
    let visible = Cond::Cmp {
        col: col("t0", "created_by")?,
        op: CmpOp::Eq,
        value: Value::Int(7),
    };
    let columns = [
        "id", "version", "title", "stage", "owner", "amount", "due", "customer",
    ];
    Ok(GroupedRead {
        groups: Aggregate {
            tenant: TenantId(1),
            from: TableRef {
                table: ident("deals_deal")?,
                alias: ident("t0")?,
            },
            group_by: vec![col("t0", "stage")?, col("t0", "owner")?],
            measures: vec![(Agg::Count, None), (Agg::Sum, Some(col("t0", "amount")?))],
            filter: visible.clone(),
            limit: Some(20),
            masks: Vec::new(),
        },
        key_refs: vec![],
        records: GroupRecords {
            from: TableRef {
                table: ident("deals_deal")?,
                alias: ident("g1")?,
            },
            columns: columns
                .iter()
                .map(|c| col("g1", c))
                .collect::<Result<_, _>>()?,
            keys: vec![(col("g1", "stage")?, false), (col("g1", "owner")?, true)],
            filter: visible.rebase(&ident("t0")?, &ident("g1")?),
            refs: vec![
                reference("r1", "contacts_contact", "customer")?,
                reference("r2", "base_user", "owner")?,
            ],
            files: vec![],
            order: vec![
                OrderBy {
                    col: col("g1", "due")?,
                    dir: Dir::Asc,
                    nulls_first: false,
                },
                OrderBy {
                    col: col("g1", "id")?,
                    dir: Dir::Asc,
                    nulls_first: false,
                },
            ],
            cap: 20,
            names: vec![],
            path: KeyPath::Scan {
                rows: 2_000,
                walk: Walk::Order {
                    seek: Seek::Extreme,
                },
            },
            masks: Vec::new(),
        },
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    for _ in 0..n {
        let mut read = board()?;
        zn_server::records::fit_grouped(&mut read, MAX_ANSWER_CELLS).map_err(|e| e.message)?;
        black_box(zn_sql::render::scoped_grouped_read(&read)?);
        // A bound the page does not fit: the largest equal number of records a group that does (4).
        let mut tight = board()?;
        zn_server::records::fit_grouped(&mut tight, 1_500).map_err(|e| e.message)?;
        black_box(zn_sql::render::scoped_grouped_read(&tight)?);
    }
    Ok(())
}
