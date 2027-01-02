//! Columns shown on some rows only ([`Mask`]): what each read writes for them. A condition on the
//! row's own columns stands in place, one that reads other rows in the lateral; the texts without
//! masks are pinned by the other tests of this folder.

use super::*;
use crate::query::{
    FileJoin, GroupRecords, GroupedRead, KeyPath, Mask, Nested, Read, RefJoin, Walk,
};

const SCOPE: &str =
    r#"(SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t" "#;

/// A mask by the row's own company.
fn own(alias: &str, columns: &[&str]) -> Mask {
    Mask {
        columns: columns.iter().map(|c| id(c)).collect(),
        shown: cmp_at(alias, "company", Value::Int(3)),
    }
}

/// A mask by the company of the record's group: a rule through a reference.
fn through(alias: &str, columns: &[&str]) -> Mask {
    Mask {
        columns: columns.iter().map(|c| id(c)).collect(),
        shown: Cond::Exists(Box::new(Exists {
            from: table("demo_group", "e1"),
            join: vec![(col("e1", "id"), col(alias, "group"))],
            filter: cmp_at("e1", "company", Value::Int(4)),
        })),
    }
}

fn join(column: Col, alias: &str) -> RefJoin {
    RefJoin {
        column,
        from: table("demo_vendor", alias),
        filter: Cond::True,
        display: None,
        inner: false,
    }
}

/// A page of items: their cost, their vendor, and no more.
fn page(masks: Vec<Mask>) -> Read {
    Read {
        root: Select {
            tenant: TenantId(7),
            from: table("demo_item", "t0"),
            columns: vec![col("t0", "id"), col("t0", "cost"), col("t0", "vendor")],
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("t0", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(50),
            offset: None,
        },
        refs: vec![join(col("t0", "vendor"), "r1")],
        files: Vec::new(),
        nested: Vec::new(),
        count: None,
        names: crate::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks,
    }
}

const PAGE: &str = concat!(
    r#"FROM (SELECT "t0".* FROM "demo_item" AS "t0" WHERE "zn$t"."t" IS NOT NULL AND "#,
    r#""t0"."tenant_id" = $1::int8 ORDER BY "t0"."id" ASC NULLS LAST LIMIT $3::int8) AS "t0""#,
);

#[test]
fn a_condition_on_the_row_itself_stands_in_place() {
    let s = scoped_read(&page(vec![own("t0", &["cost", "vendor"])])).unwrap();
    let shown = r#"(("t0"."company" = $2::int8) IS TRUE)"#;
    let want = [
        r#"SELECT "zn$q".* FROM "#,
        SCOPE,
        r#"CROSS JOIN LATERAL (SELECT "t0"."id" AS "c0", CASE WHEN "#,
        shown,
        r#" THEN "t0"."cost" END AS "c1", CASE WHEN "#,
        shown,
        r#" THEN "t0"."vendor" END AS "c2", "r1"."id" AS "c3", "#,
        shown,
        r#" AS "c4" "#,
        PAGE,
        r#" LEFT JOIN "demo_vendor" AS "r1" ON "r1"."tenant_id" = $1::int8 AND "r1"."id" = CASE WHEN "#,
        shown,
        r#" THEN "t0"."vendor" END AND "r1"."tenant_id" = "t0"."tenant_id" "#,
        r#"ORDER BY "t0"."id" ASC NULLS LAST OFFSET 0) AS "zn$q""#,
    ]
    .concat();
    assert_eq!(s.sql, want);
    // The value is bound once, whatever the number of places.
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Int(3)),
            Some(Value::Int(50))
        ]
    );
}

#[test]
fn a_condition_on_other_rows_is_worked_out_once_a_row() {
    let s = scoped_read(&page(vec![through("t0", &["cost", "vendor"])]))
        .unwrap()
        .sql;
    assert_eq!(s.matches("EXISTS").count(), 1, "{s}");
    assert!(
        s.contains(
            &[
                PAGE,
                r#" CROSS JOIN LATERAL (SELECT (EXISTS (SELECT 1 FROM "demo_group" AS "e1" WHERE "#,
            ]
            .concat()
        ),
        "the page is cut first: {s}"
    );
    for part in [
        r#") IS TRUE AS "m0" OFFSET 0) AS "zn$m" LEFT JOIN "demo_vendor""#,
        r#"CASE WHEN "zn$m"."m0" THEN "t0"."cost" END AS "c1""#,
        r#""r1"."id" = CASE WHEN "zn$m"."m0" THEN "t0"."vendor" END"#,
        r#""zn$m"."m0" AS "c4""#,
    ] {
        assert!(s.contains(part), "{part}: {s}");
    }
}

/// Two masks on one column: the row shows it when both do. Each keeps its own place among the
/// flags, the lateral holding only the one that needs it.
#[test]
fn a_column_of_two_masks_needs_both() {
    let masks = vec![
        own("t0", &["cost"]),
        through("t0", &["cost"]),
        Mask {
            columns: vec![id("vendor")],
            shown: Cond::Or(vec![
                Cond::Not(Box::new(through("t0", &[]).shown)),
                cmp_at("t0", "company", Value::Int(5)),
            ]),
        },
    ];
    let s = scoped_read(&page(masks)).unwrap().sql;
    let first = r#"(("t0"."company" = $2::int8) IS TRUE)"#;
    for part in [
        format!(r#"CASE WHEN {first} AND "zn$m"."m1" THEN "t0"."cost" END AS "c1""#),
        r#"CASE WHEN "zn$m"."m2" THEN "t0"."vendor" END AS "c2""#.to_owned(),
        format!(r#"{first} AS "c4", "zn$m"."m1" AS "c5", "zn$m"."m2" AS "c6""#),
        r#") IS TRUE AS "m1", ("#.to_owned(),
        r#") IS TRUE AS "m2" OFFSET 0) AS "zn$m""#.to_owned(),
    ] {
        assert!(s.contains(&part), "{part}: {s}");
    }
    assert!(!s.contains(r#""m0""#), "{s}");
    assert_eq!(s.matches("CROSS JOIN LATERAL (SELECT (").count(), 1, "{s}");
}

/// A mask that names no column of the read changes none, and still says what it hides.
#[test]
fn a_mask_on_a_column_nobody_reads_writes_its_flag_alone() {
    let s = scoped_read(&page(vec![own("t0", &["salary"])]))
        .unwrap()
        .sql;
    assert!(!s.contains("CASE WHEN"), "{s}");
    assert!(
        s.contains(r#"(("t0"."company" = $2::int8) IS TRUE) AS "c4""#),
        "{s}"
    );
    // The same name on another table's alias is another column.
    let s = scoped_read(&page(vec![own("x9", &["cost"])]));
    assert!(s.is_err(), "a condition on an alias out of scope");
}

#[test]
fn a_masked_file_is_joined_by_what_the_row_shows() {
    let mut q = page(vec![own("t0", &["photo"])]);
    q.refs.clear();
    q.files = vec![FileJoin {
        column: col("t0", "photo"),
        file: id("f1"),
        blob: id("b1"),
    }];
    let s = scoped_read(&q).unwrap().sql;
    assert!(
        s.contains(
            r#""f1"."id" = CASE WHEN (("t0"."company" = $2::int8) IS TRUE) THEN "t0"."photo" END"#
        ),
        "{s}"
    );
}

#[test]
fn a_child_row_has_its_own_masks() {
    let mut q = page(vec![through("t0", &["cost"])]);
    q.nested = vec![Nested {
        from: table("demo_line", "n1"),
        columns: vec![col("n1", "id"), col("n1", "price")],
        join: (col("n1", "item"), col("t0", "id")),
        filter: Cond::True,
        refs: vec![join(col("n1", "vendor"), "r2")],
        files: Vec::new(),
        order: vec![OrderBy {
            col: col("n1", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        cap: 5,
        masks: vec![through("n1", &["price", "vendor"]), own("n1", &["price"])],
    }];
    let s = scoped_read(&q).unwrap().sql;
    for part in [
        // Columns, the reference's id, one flag per mask.
        r#"array_agg(ROW("zn$x"."c0", "zn$x"."c1", "zn$x"."c2", "zn$x"."c3", "zn$x"."c4")"#,
        r#""r2"."id" = CASE WHEN "zn$m"."m0" THEN "n1"."vendor" END"#,
        r#"("n1"."company" = "#,
        r#"THEN "n1"."price" END AS "c1""#,
        // The root's own flag after its lists.
        r#""zn$n0"."a" AS "c4", "zn$m"."m0" AS "c5""#,
    ] {
        assert!(s.contains(part), "{part}: {s}");
    }
    assert_eq!(s.matches(r#"OFFSET 0) AS "zn$m""#).count(), 2, "{s}");
}

/// The branches of a page read by arms list their columns: a mask's condition names some.
#[test]
fn a_page_by_arms_reads_the_columns_of_the_conditions() {
    let mut q = page(vec![own("t0", &["cost"]), through("t0", &["vendor"])]);
    q.root.filter = Cond::Or(vec![
        cmp_at("t0", "seller", Value::Int(1)),
        cmp_at("t0", "state", Value::Text("new".into())),
    ]);
    q.arms = vec![
        cmp_at("t0", "seller", Value::Int(1)),
        cmp_at("t0", "state", Value::Text("new".into())),
    ];
    let s = scoped_read(&q).unwrap().sql;
    assert!(s.contains(" UNION ALL "), "{s}");
    let list = r#"(SELECT "t0"."tenant_id", "t0"."id", "t0"."company", "t0"."cost", "t0"."group", "t0"."vendor" FROM "demo_item""#;
    assert_eq!(s.matches(list).count(), 2, "{s}");
    // A child row's condition may name the record too.
    q.nested = vec![Nested {
        from: table("demo_line", "n1"),
        columns: vec![col("n1", "id")],
        join: (col("n1", "item"), col("t0", "id")),
        filter: Cond::True,
        refs: Vec::new(),
        files: Vec::new(),
        order: Vec::new(),
        cap: 5,
        masks: vec![Mask {
            columns: vec![id("price")],
            shown: cmp_at("t0", "badge", Value::Int(1)),
        }],
    }];
    let s = scoped_read(&q).unwrap().sql;
    assert!(
        s.contains(r#""t0"."id", "t0"."badge", "t0"."company""#),
        "{s}"
    );
}

fn totals(masks: Vec<Mask>) -> Aggregate {
    Aggregate {
        tenant: TenantId(7),
        from: table("demo_item", "t0"),
        group_by: vec![col("t0", "state")],
        measures: vec![(Agg::Count, None), (Agg::Sum, Some(col("t0", "cost")))],
        filter: Cond::True,
        limit: Some(10),
        masks,
    }
}

#[test]
fn a_total_and_a_group_key_read_what_the_row_shows() {
    let s = aggregate(&totals(vec![own("t0", &["cost", "state"])]))
        .unwrap()
        .sql;
    let shown = r#"CASE WHEN (("t0"."company" = $2::int8) IS TRUE) THEN "t0".""#;
    let want = [
        "SELECT ",
        shown,
        r#"state" END, count(*), sum("#,
        shown,
        r#"cost" END) FROM "demo_item" AS "t0" WHERE "t0"."tenant_id" = $1::int8 GROUP BY "#,
        shown,
        r#"state" END ORDER BY "#,
        shown,
        r#"state" END ASC NULLS LAST LIMIT $3::int8"#,
    ]
    .concat();
    assert_eq!(s, want);
    let s = aggregate(&totals(vec![through("t0", &["cost"])]))
        .unwrap()
        .sql;
    assert!(
        s.contains(r#"FROM "demo_item" AS "t0" CROSS JOIN LATERAL (SELECT (EXISTS ("#)
            && s.contains(r#"OFFSET 0) AS "zn$m" WHERE "t0"."tenant_id" = $1::int8"#),
        "{s}"
    );
}

fn board(path: KeyPath, mask: fn(&str, &[&str]) -> Mask) -> GroupedRead {
    GroupedRead {
        groups: Aggregate {
            measures: vec![(Agg::Count, None)],
            ..totals(vec![mask("t0", &["state"])])
        },
        key_refs: vec![],
        records: GroupRecords {
            from: table("demo_item", "g1"),
            columns: vec![col("g1", "id"), col("g1", "name")],
            // A required column: the mask makes it nullable.
            keys: vec![(col("g1", "state"), false)],
            filter: Cond::True,
            refs: vec![],
            files: vec![],
            order: vec![OrderBy {
                col: col("g1", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            cap: 5,
            names: vec![],
            path,
            masks: vec![mask("g1", &["state"])],
        },
    }
}

/// A group's records are matched by the column and the condition apart, which an index serves; the
/// null group holds the rows that hide the key, and no order tells their keys.
#[test]
fn a_masked_group_key_matches_by_its_column_and_gathers_the_hidden_rows() {
    let s = grouped_read(&board(KeyPath::Index, own)).unwrap().sql;
    let flag = r#"(("g1"."company" = "#;
    assert_eq!(s.matches(" UNION ALL ").count(), 1, "{s}");
    assert!(
        s.contains(&format!(
            r#""zn$g"."c0" IS NOT NULL AND "g1"."state" = "zn$g"."c0" AND {flag}"#
        )),
        "{s}"
    );
    assert!(
        s.contains(&format!(r#""zn$g"."c0" IS NULL AND CASE WHEN {flag}"#)),
        "{s}"
    );
    assert!(!s.contains(r#"ORDER BY "g1"."state""#), "{s}");
    assert_eq!(
        s.matches(r#" ORDER BY "g1"."id" ASC NULLS LAST LIMIT"#)
            .count(),
        2,
        "{s}"
    );
    // The record's flag is its last value.
    assert!(
        s.contains(r#"ROW("zn$x"."c0", "zn$x"."c1", "zn$x"."c2")"#),
        "{s}"
    );
    // A condition on other rows stands beside the table where the key is matched, and again where
    // the group's rows are written.
    let s = grouped_read(&board(KeyPath::Index, through)).unwrap().sql;
    assert!(
        s.contains(r#""g1"."state" = "zn$g"."c0" AND "zn$m"."m0" ORDER BY"#),
        "{s}"
    );
    assert_eq!(s.matches(r#"OFFSET 0) AS "zn$m" WHERE"#).count(), 3, "{s}");
}

#[test]
fn a_masked_key_partitions_the_scan_by_what_the_row_shows() {
    let path = KeyPath::Scan {
        rows: 100,
        walk: Walk::Laterals,
    };
    let s = grouped_read(&board(path, own)).unwrap().sql;
    assert!(
        s.contains(r#"row_number() OVER (PARTITION BY CASE WHEN (("g1"."company" = "#),
        "{s}"
    );
    assert!(s.contains(r#"THEN "g1"."state" END AS "k0""#), "{s}");
}

/// A mask on a column that is no key leaves the matching as it is.
#[test]
fn a_mask_beside_the_keys_changes_the_select_list_alone() {
    let mut q = board(KeyPath::Index, own);
    q.groups.masks.clear();
    q.records.masks = vec![through("g1", &["name"])];
    let s = grouped_read(&q).unwrap().sql;
    assert!(!s.contains(" UNION ALL "), "the key stays required: {s}");
    assert!(
        s.contains(r#"AND "g1"."state" = "zn$g"."c0" ORDER BY "g1"."state" ASC NULLS LAST"#),
        "{s}"
    );
    assert_eq!(s.matches(r#"AS "zn$m""#).count(), 1, "{s}");
}
