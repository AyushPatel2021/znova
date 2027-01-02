//! Columns shown on some rows only ([`Mask`], docs/decisions.md section 7 "Masked columns") against
//! Postgres 18 as `zn_app`: the value, the reference and its label are null on a row that hides them,
//! whatever part of the read asks, the row says which masks hide it, totals and groups count what the
//! rows show, and a group's records are the same along every path. Each answer is compared with the
//! plain read of the same rows, hidden here by hand.
mod common;

use std::error::Error;

use common::{col, id, setup, table, text};
use zn_sql::TenantId;
use zn_sql::db::{Joined, ReadRows};
use zn_sql::query::{
    Agg, Aggregate, CmpOp, Cond, Dir, Exists, GroupRecords, GroupedRead, KeyPath, Mask, Names,
    Nested, OrderBy, Read, RefJoin, Seek, Select, Value, Walk,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Tenant 1: two people, and twelve cards whose region repeats every three and whose cost is their
/// number; every fourth has no region, every fifth no owner. Tenant 2 has one of each.
const CARDS: &str = r"
CREATE TABLE person (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE card (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  region text,
  state text NOT NULL,
  owner bigint,
  cost int8,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, owner) REFERENCES person (tenant_id, id)
);
CREATE INDEX card_state ON card (tenant_id, state, id);
ALTER TABLE person ENABLE ROW LEVEL SECURITY;
ALTER TABLE person FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON person USING ({policy}) WITH CHECK ({policy});
ALTER TABLE card ENABLE ROW LEVEL SECURITY;
ALTER TABLE card FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON card USING ({policy}) WITH CHECK ({policy});
INSERT INTO person (tenant_id, name) VALUES (1, 'Ada'), (1, 'Bea'), (2, 'Zed');
INSERT INTO card (tenant_id, region, state, owner, cost)
  SELECT 1, CASE WHEN g % 4 > 0 THEN 'r' || g % 3 END, CASE WHEN g % 2 = 0 THEN 'new' ELSE 'won' END,
         CASE WHEN g % 5 > 0 THEN 1 + g % 2 END, CASE WHEN g <> 7 THEN g END
  FROM generate_series(1, 12) g;
INSERT INTO card (tenant_id, region, state, owner, cost) VALUES (2, 'r1', 'new', 3, 99);
";

fn schema() -> String {
    let cards = CARDS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    format!("{}{cards}", setup())
}

fn asc(alias: &str, column: &str) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

fn eq(alias: &str, column: &str, v: &str) -> Cond {
    Cond::Cmp {
        col: col(alias, column),
        op: CmpOp::Eq,
        value: Value::Text(v.into()),
    }
}

/// Shown where the region is `r1`: null on the cards without a region, which hides them.
fn by_region(alias: &str, columns: &[&str]) -> Mask {
    Mask {
        columns: columns.iter().map(|c| id(c)).collect(),
        shown: eq(alias, "region", "r1"),
    }
}

/// Shown where the owner is Ada: a condition on another row.
fn by_owner(alias: &str, columns: &[&str]) -> Mask {
    Mask {
        columns: columns.iter().map(|c| id(c)).collect(),
        shown: Cond::Exists(Box::new(Exists {
            from: table("person", "e1"),
            join: vec![(col("e1", "id"), col(alias, "owner"))],
            filter: eq("e1", "name", "Ada"),
        })),
    }
}

/// Tenant 1's cards by id: id, region, state, owner, cost, and the owner joined by name.
fn cards(masks: Vec<Mask>) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("card", "t0"),
            columns: ["id", "region", "state", "owner", "cost"]
                .map(|c| col("t0", c))
                .to_vec(),
            filter: Cond::True,
            order: vec![asc("t0", "id")],
            limit: Some(50),
            offset: None,
        },
        refs: vec![RefJoin {
            column: col("t0", "owner"),
            from: table("person", "r1"),
            filter: Cond::True,
            display: Some(id("name")),
            inner: false,
        }],
        files: vec![],
        nested: vec![],
        count: None,
        names: Names::default(),
        keyset: None,
        arms: vec![],
        masks,
    }
}

/// Whether a card of the plain read shows its columns under each of the two masks.
fn shows(columns: &[Option<Value>]) -> [bool; 2] {
    [columns[1] == text("r1"), columns[3] == Some(Value::Int(1))]
}

async fn plain(t: &TestDb) -> Result<ReadRows> {
    let all = t.db().read(&cards(vec![])).await?;
    assert_eq!(all.rows.len(), 12);
    assert!(all.rows.iter().all(|r| r.hidden.is_empty()));
    // The fixture has rows on both sides of each mask, and a null behind a shown one.
    for side in 0..2 {
        let shown = all.rows.iter().filter(|r| shows(&r.columns)[side]).count();
        assert!(shown > 0 && shown < 12, "{side}: {shown}");
    }
    assert!(
        all.rows
            .iter()
            .any(|r| r.columns[4].is_none() && shows(&r.columns)[0])
    );
    Ok(all)
}

#[tokio::test]
async fn a_hidden_value_reads_null_with_its_reference_and_the_row_says_so() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let all = plain(&t).await?;
    let masks = vec![
        by_region("t0", &["cost"]),
        by_owner("t0", &["owner", "state"]),
    ];
    let read = cards(masks);
    for (form, found) in [
        ("a reader", t.db().read(&read).await?),
        ("a transaction", {
            let mut tx = t.db().begin(TenantId(1)).await?;
            let found = tx.read(&read).await?;
            tx.rollback().await?;
            found
        }),
    ] {
        assert_eq!(found.rows.len(), 12, "{form}");
        for (got, was) in found.rows.iter().zip(&all.rows) {
            let [cost, owner] = shows(&was.columns);
            let mut want = was.clone();
            if !cost {
                want.columns[4] = None;
                want.hidden.push(0);
            }
            if !owner {
                want.columns[2] = None;
                want.columns[3] = None;
                want.refs = vec![Joined {
                    id: None,
                    display: None,
                }];
                want.hidden.push(1);
            }
            assert_eq!(*got, want, "{form}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_child_row_hides_its_own_values() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let all = plain(&t).await?;
    let mut people = cards(vec![]);
    people.root.from = table("person", "t0");
    people.root.columns = vec![col("t0", "id"), col("t0", "name")];
    people.refs = vec![];
    people.nested = vec![Nested {
        from: table("card", "n1"),
        columns: vec![col("n1", "id"), col("n1", "state"), col("n1", "cost")],
        join: (col("n1", "owner"), col("t0", "id")),
        filter: Cond::True,
        refs: vec![],
        files: vec![],
        order: vec![asc("n1", "id")],
        cap: 50,
        masks: vec![by_owner("n1", &["state"]), by_region("n1", &["cost"])],
    }];
    // The record's own mask beside the list's: each reads its own table.
    people.masks = vec![Mask {
        columns: vec![id("name")],
        shown: eq("t0", "name", "Bea"),
    }];
    let found = t.db().read(&people).await?;
    assert_eq!(found.rows.len(), 2);
    let names: Vec<_> = found
        .rows
        .iter()
        .map(|r| (r.columns[1].clone(), r.hidden.clone()))
        .collect();
    assert_eq!(names, [(None, vec![0]), (text("Bea"), vec![])]);
    for person in &found.rows {
        let owned: Vec<_> = all
            .rows
            .iter()
            .filter(|c| c.columns[3] == person.columns[0])
            .collect();
        assert!(!owned.is_empty());
        assert_eq!(person.nested[0].rows.len(), owned.len());
        for (got, was) in person.nested[0].rows.iter().zip(owned) {
            let [cost, state] = shows(&was.columns);
            let want = [
                was.columns[0].clone(),
                was.columns[2].clone().filter(|_| state),
                was.columns[4].clone().filter(|_| cost),
            ];
            assert_eq!(got.columns, want);
            let mut hidden = vec![];
            if !state {
                hidden.push(0);
            }
            if !cost {
                hidden.push(1);
            }
            assert_eq!(got.hidden, hidden);
        }
    }
    Ok(())
}

/// Groups as `(key, count, sum)` in the page's order.
type Totals = Vec<(Option<String>, i64, Option<i64>)>;

/// The groups of `all` by state, each value hidden by hand where `shown` says no.
fn by_hand(all: &ReadRows, shown: fn(&[Option<Value>]) -> bool) -> Totals {
    let mut keys: Vec<Option<String>> = vec![Some("new".into()), Some("won".into()), None];
    let of = |key: &Option<String>| {
        let rows: Vec<_> = all
            .rows
            .iter()
            .filter(|r| {
                let state = r.columns[2].clone().filter(|_| shown(&r.columns));
                state == key.clone().map(Value::Text)
            })
            .collect();
        let costs: Vec<i64> = rows
            .iter()
            .filter(|r| shown(&r.columns))
            .filter_map(|r| match r.columns[4] {
                Some(Value::Int(n)) => Some(n),
                _ => None,
            })
            .collect();
        let sum = (!costs.is_empty()).then(|| costs.iter().sum());
        (key.clone(), i64::try_from(rows.len()).unwrap_or(0), sum)
    };
    keys.retain(|k| of(k).1 > 0);
    keys.iter().map(of).collect()
}

fn totals(mask: Mask) -> Aggregate {
    Aggregate {
        tenant: TenantId(1),
        from: table("card", "t0"),
        group_by: vec![col("t0", "state")],
        measures: vec![(Agg::Count, None), (Agg::Max, Some(col("t0", "cost")))],
        filter: Cond::True,
        limit: Some(20),
        masks: vec![mask],
    }
}

#[tokio::test]
async fn totals_and_groups_count_what_the_rows_show() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let all = plain(&t).await?;
    let cases: [(Mask, fn(&[Option<Value>]) -> bool); 2] = [
        (by_region("t0", &["state", "cost"]), |c| shows(c)[0]),
        (by_owner("t0", &["state", "cost"]), |c| shows(c)[1]),
    ];
    for (mask, shown) in cases {
        let mut q = totals(mask);
        q.measures[1] = (Agg::Sum, Some(col("t0", "cost")));
        let rows = t.db().aggregate(&q).await?;
        let got: Totals = rows
            .iter()
            .map(|r| {
                let key = match &r[0] {
                    Some(Value::Text(s)) => Some(s.clone()),
                    _ => None,
                };
                let count = match r[1] {
                    Some(Value::Int(n)) => n,
                    _ => -1,
                };
                let sum = match &r[2] {
                    Some(Value::Decimal(d)) => d.parse().ok(),
                    Some(Value::Int(n)) => Some(*n),
                    _ => None,
                };
                (key, count, sum)
            })
            .collect();
        assert_eq!(got, by_hand(&all, shown));
        assert!(got.iter().any(|g| g.0.is_none()), "a hidden key's group");
    }
    Ok(())
}

/// How a mask is made for an alias, and whether a card's plain columns show its values.
type Case = (fn(&str, &[&str]) -> Mask, fn(&[Option<Value>]) -> bool);

/// Along an index, by the partitioned scan, by gated laterals and by the bounded walk, a group
/// lists the same records: those that show its key, and in the null group those that hide it.
#[tokio::test]
async fn a_groups_records_are_the_same_along_every_path() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let all = plain(&t).await?;
    let cases: [Case; 2] = [(by_region, |c| shows(c)[0]), (by_owner, |c| shows(c)[1])];
    let scan = |rows, walk| KeyPath::Scan { rows, walk };
    let paths = [
        KeyPath::Index,
        scan(2000, Walk::Laterals),
        scan(0, Walk::Laterals),
        scan(
            0,
            Walk::Order {
                seek: Seek::Extreme,
            },
        ),
        scan(
            2000,
            Walk::Order {
                seek: Seek::Extreme,
            },
        ),
    ];
    for (mask, shown) in cases {
        for path in paths {
            let q = GroupedRead {
                groups: totals(mask("t0", &["state", "cost"])),
                key_refs: vec![],
                records: GroupRecords {
                    from: table("card", "g1"),
                    columns: ["id", "state", "cost"].map(|c| col("g1", c)).to_vec(),
                    keys: vec![(col("g1", "state"), false)],
                    filter: Cond::True,
                    refs: vec![],
                    files: vec![],
                    order: vec![asc("g1", "id")],
                    cap: 3,
                    names: vec![],
                    path,
                    masks: vec![mask("g1", &["state", "cost"])],
                },
            };
            let found = t.db().grouped(&q).await?;
            let want = by_hand(&all, shown);
            assert_eq!(found.groups.len(), want.len(), "{path:?}");
            for (g, (key, count, _)) in found.groups.iter().zip(want) {
                let key = key.map(Value::Text);
                assert_eq!(g.keys, [key.clone()], "{path:?}");
                assert_eq!(g.values[0], Some(Value::Int(count)), "{path:?}");
                let rows: Vec<_> = all
                    .rows
                    .iter()
                    .filter(|r| r.columns[2].clone().filter(|_| shown(&r.columns)) == key)
                    .take(3)
                    .map(|r| {
                        let show = shown(&r.columns);
                        (
                            vec![
                                r.columns[0].clone(),
                                r.columns[2].clone().filter(|_| show),
                                r.columns[4].clone().filter(|_| show),
                            ],
                            if show { vec![] } else { vec![0] },
                        )
                    })
                    .collect();
                let got: Vec<_> = g
                    .records
                    .rows
                    .iter()
                    .map(|r| (r.columns.clone(), r.hidden.clone()))
                    .collect();
                assert_eq!(got, rows, "{path:?} {key:?}");
                assert_eq!(g.records.more, count > 3, "{path:?} {key:?}");
            }
        }
    }
    Ok(())
}
