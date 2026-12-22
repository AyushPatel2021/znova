//! Months, settings, declarations and the DDL of time partitions.

use super::*;
use crate::ddl::{Column, DdlOp};

const INDEX: TableIndex = TableIndex {
    name: "zn_t_log__kind__ix",
    columns: &["tenant_id", "kind", "at"],
    unique: false,
};

const KEEP: Keep = Keep {
    var: "ZN_T_LOG_KEEP_MONTHS",
    default: 12,
    min: 1,
    max: 1200,
};

const LOG: Table = Table {
    name: "zn_t_log",
    key: "at",
    primary_key: "zn_t_log__pk",
    key_columns: &["tenant_id", "at", "seq"],
    indexes: &[INDEX],
    keep: Some(KEEP),
};

fn month(year: i64, m: u32) -> Month {
    Month::new(year, m).unwrap_or_else(|| panic!("month {year}-{m}"))
}

fn role() -> AppRole {
    Ident::new("zn_app")
        .ok()
        .and_then(|i| AppRole::new(i).ok())
        .unwrap_or_else(|| panic!("role"))
}

fn column(name: &str, ty: ColumnType) -> TableColumn {
    TableColumn::Plain(Column {
        name: Ident::new(name).unwrap_or_else(|e| panic!("{e}")),
        ty,
        not_null: true,
        default: None,
    })
}

fn columns() -> Vec<TableColumn> {
    vec![
        column("tenant_id", ColumnType::Bigint),
        column("at", ColumnType::Timestamptz),
        column("seq", ColumnType::Bigint),
        column("kind", ColumnType::Text),
    ]
}

fn code<T: fmt::Debug>(r: Result<T, PartitionError>) -> &'static str {
    match r {
        Ok(v) => panic!("expected an error, got {v:?}"),
        Err(e) => e.code(),
    }
}

#[test]
fn months_follow_the_utc_calendar() {
    assert_eq!(Month::of_unix(0), month(1970, 1));
    // 2024-02-29 23:59:59 UTC, a leap day, and the next second.
    assert_eq!(Month::of_unix(1_709_251_199), month(2024, 2));
    assert_eq!(Month::of_unix(1_709_251_200), month(2024, 3));
    // 2026-12-31 23:59:59 and 2027-01-01 00:00:00.
    assert_eq!(Month::of_unix(1_798_761_599), month(2026, 12));
    assert_eq!(Month::of_unix(1_798_761_600), month(2027, 1));
    assert_eq!(month(2027, 1).start(), 1_798_761_600);
    assert_eq!(month(2024, 3).start(), 1_709_251_200);
    assert_eq!(month(1970, 1).start(), 0);
    // Every month's start is its own month and the second before it the month before.
    let mut m = month(1999, 1);
    while m < month(2101, 1) {
        assert_eq!(Month::of_unix(m.start()), m, "{m}");
        assert_eq!(Month::of_unix(m.start() - 1), m.minus(1), "{m}");
        m = m.plus(1);
    }
    assert_eq!(month(2026, 12).plus(1), month(2027, 1));
    assert_eq!(month(2026, 1).minus(1), month(2025, 12));
    assert_eq!(month(2026, 11).plus(14), month(2028, 1));
    assert_eq!((month(2026, 7).year(), month(2026, 7).month()), (2026, 7));
    assert_eq!(month(2026, 7).to_string(), "2026-07");
    assert!(Month::now() >= month(2026, 1));
}

#[test]
fn a_month_names_its_partition_and_reads_it_back() {
    let m = month(2026, 3);
    assert_eq!(m.suffix(), "_p202603");
    assert_eq!(m.literal(), "2026-03-01 00:00:00+00");
    assert_eq!(LOG.partition_name(m), "zn_t_log_p202603");
    assert_eq!(Table::index_name(&INDEX, m), "zn_t_log__kind__ix_p202603");
    assert_eq!(Month::of_partition("zn_t_log", "zn_t_log_p202603"), Some(m));
    for other in [
        "zn_t_log_p20260",
        "zn_t_log_p2026033",
        "zn_t_log_p202613",
        "zn_t_log_p202600",
        "zn_t_log_p196912",
        "zn_t_log_x202603",
        "zn_t_logs_p202603",
        "zn_t_log_p2026a3",
    ] {
        assert_eq!(Month::of_partition("zn_t_log", other), None, "{other}");
    }
    assert_eq!(Month::new(1969, 12), None);
    assert_eq!(Month::new(10_000, 1), None);
    assert_eq!(Month::new(2026, 0), None);
    assert_eq!(Month::new(2026, 13), None);
}

#[test]
fn settings_are_read_at_their_limits_and_refused_one_past() {
    let none = |_: &str| None;
    assert_eq!(Ahead::from_vars(none).map(Ahead::get), Ok(3));
    assert_eq!(Ahead::parse(" 1 ").map(Ahead::get), Ok(1));
    assert_eq!(Ahead::parse("24").map(Ahead::get), Ok(24));
    for bad in ["0", "25", "", "-1", "3.0", "x", &"9".repeat(40)] {
        assert_eq!(code(Ahead::parse(bad)), "ZN-M150", "{bad:?}");
    }
    assert_eq!(code(Ahead::new(25)), "ZN-M150");
    let long = Ahead::parse(&"9".repeat(40))
        .map_err(|e| e.to_string())
        .err()
        .unwrap_or_default();
    assert!(
        long.contains(&"9".repeat(32)) && !long.contains(&"9".repeat(33)),
        "{long}"
    );
    assert_eq!(
        Ahead::from_vars(|_| Some("7".to_owned())).map(Ahead::get),
        Ok(7)
    );

    assert_eq!(KEEP.from_vars(none).map(KeepMonths::get), Ok(12));
    assert_eq!(KEEP.parse("1").map(KeepMonths::get), Ok(1));
    assert_eq!(KEEP.parse("1200").map(KeepMonths::get), Ok(1200));
    for bad in ["0", "1201", "", "a"] {
        assert_eq!(code(KEEP.parse(bad)), "ZN-M152", "{bad:?}");
    }
    let msg = KEEP
        .parse("0")
        .map_err(|e| e.to_string())
        .err()
        .unwrap_or_default();
    assert!(
        msg.starts_with("ZN-M152: ZN_T_LOG_KEEP_MONTHS must be"),
        "{msg}"
    );

    assert_eq!(CheckEvery::from_vars(none), Ok(CheckEvery::DEFAULT));
    assert_eq!(
        CheckEvery::parse("1000").map(|c| c.get().as_millis()),
        Ok(1000)
    );
    assert_eq!(
        CheckEvery::parse("3600000").map(|c| c.get().as_millis()),
        Ok(3_600_000)
    );
    for bad in ["999", "3600001", "", "1e3"] {
        assert_eq!(code(CheckEvery::parse(bad)), "ZN-M159", "{bad:?}");
    }

    assert_eq!(StatementLimit::from_vars(none), Ok(StatementLimit::DEFAULT));
    assert_eq!(StatementLimit::DEFAULT.millis(), 60_000);
    assert_eq!(
        StatementLimit::parse(" 1000 ").map(StatementLimit::millis),
        Ok(1000)
    );
    assert_eq!(
        StatementLimit::parse("3600000").map(StatementLimit::millis),
        Ok(3_600_000)
    );
    assert_eq!(
        StatementLimit::new(1000).map(StatementLimit::millis),
        Ok(1000)
    );
    assert_eq!(
        StatementLimit::from_vars(|_| Some("2500".to_owned())).map(|s| s.get().as_millis()),
        Ok(2500)
    );
    for bad in ["999", "3600001", "", "x"] {
        assert_eq!(code(StatementLimit::parse(bad)), "ZN-M156", "{bad:?}");
    }
    for bad in [0, 999, 3_600_001] {
        assert_eq!(code(StatementLimit::new(bad)), "ZN-M156", "{bad}");
    }
}

#[test]
fn a_declaration_is_checked() {
    assert_eq!(LOG.check(), Ok(()));
    let long = "t".repeat(MAX_PARENT_NAME + 1);
    let fit = "t".repeat(MAX_PARENT_NAME);
    let leaked: &'static str = Box::leak(long.into_boxed_str());
    let fits: &'static str = Box::leak(fit.into_boxed_str());
    assert_eq!(Table { name: fits, ..LOG }.check(), Ok(()));
    let unique: &'static [TableIndex] = Box::leak(Box::new([TableIndex {
        name: "zn_t_log__u",
        columns: &["tenant_id", "kind"],
        unique: true,
    }]));
    let twice: &'static [TableIndex] = Box::leak(Box::new([INDEX, INDEX]));
    let empty: &'static [TableIndex] = Box::leak(Box::new([TableIndex {
        name: "zn_t_log__e",
        columns: &[],
        unique: false,
    }]));
    let bad_column: &'static [TableIndex] = Box::leak(Box::new([TableIndex {
        name: "zn_t_log__c",
        columns: &["Kind"],
        unique: false,
    }]));
    for wrong in [
        Table {
            name: leaked,
            ..LOG
        },
        Table { name: "Bad", ..LOG },
        Table {
            primary_key: leaked,
            ..LOG
        },
        Table { key: "kind", ..LOG },
        Table { key: "A", ..LOG },
        Table {
            indexes: unique,
            ..LOG
        },
        Table {
            indexes: twice,
            ..LOG
        },
        Table {
            indexes: empty,
            ..LOG
        },
        Table {
            indexes: bad_column,
            ..LOG
        },
        Table {
            keep: Some(Keep { min: 0, ..KEEP }),
            ..LOG
        },
        Table {
            keep: Some(Keep { default: 0, ..KEEP }),
            ..LOG
        },
        Table {
            keep: Some(Keep {
                min: 10,
                max: 5,
                ..KEEP
            }),
            ..LOG
        },
    ] {
        assert_eq!(code(wrong.check()), "ZN-M151", "{wrong:?}");
        assert_eq!(code(wrong.partition(month(2026, 1), &role())), "ZN-M151");
    }
    for table in TABLES {
        assert_eq!(table.check(), Ok(()), "{}", table.name);
    }
}

#[test]
fn the_parent_is_partitioned_by_range_with_row_level_security() {
    let op = LOG.create(columns(), vec![], &role());
    let statements = op
        .as_ref()
        .map(DdlOp::statements)
        .map_err(ToString::to_string);
    assert_eq!(
        statements,
        Ok(vec![
            "CREATE TABLE \"zn_t_log\" (\n  \"tenant_id\" bigint NOT NULL,\n  \"at\" timestamptz \
             NOT NULL,\n  \"seq\" bigint NOT NULL,\n  \"kind\" text NOT NULL,\n  CONSTRAINT \
             \"zn_t_log__pk\" PRIMARY KEY (\"tenant_id\", \"at\", \"seq\")\n) PARTITION BY RANGE \
             (\"at\")"
                .to_owned(),
            "ALTER TABLE \"zn_t_log\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"
                .to_owned(),
            format!(
                "CREATE POLICY \"tenant\" ON \"zn_t_log\" USING ({TENANT_POLICY_EXPR}) WITH CHECK \
                 ({TENANT_POLICY_EXPR})",
                TENANT_POLICY_EXPR = crate::TENANT_POLICY_EXPR
            ),
            "GRANT SELECT, INSERT, UPDATE, DELETE ON \"zn_t_log\" TO \"zn_app\"".to_owned(),
        ])
    );
    let op = op.unwrap_or_else(|e| panic!("{e}"));
    assert!(op.in_transaction());
    assert_eq!(op.lock(), crate::ddl::Lock::NewObject);
    if let DdlOp::CreatePartitioned(p) = &op {
        assert_eq!(p.table().as_str(), "zn_t_log");
    }
    // The key must be a timestamptz NOT NULL column.
    let mut text_key = columns();
    text_key[1] = column("at", ColumnType::Text);
    assert_eq!(code(LOG.create(text_key, vec![], &role())), "ZN-M151");
    let mut nullable = columns();
    if let TableColumn::Plain(c) = &mut nullable[1] {
        c.not_null = false;
    }
    assert_eq!(code(LOG.create(nullable, vec![], &role())), "ZN-M151");
    assert_eq!(
        code(LOG.create(columns()[..1].to_vec(), vec![], &role())),
        "ZN-M151"
    );
}

#[test]
fn a_partition_is_made_and_attached_in_one_transaction() {
    let op = LOG
        .partition(month(2026, 12), &role())
        .unwrap_or_else(|e| panic!("{e}"));
    if let DdlOp::CreatePartition(p) = &op {
        assert_eq!(p.name().as_str(), "zn_t_log_p202612");
        assert_eq!(p.month(), month(2026, 12));
    } else {
        panic!("{op:?}");
    }
    assert!(op.in_transaction());
    assert_eq!(op.lock(), crate::ddl::Lock::ShareUpdateExclusive);
    let expr = crate::TENANT_POLICY_EXPR;
    assert_eq!(
        op.statements(),
        vec![
            "CREATE TABLE \"zn_t_log_p202612\" (LIKE \"zn_t_log\" INCLUDING DEFAULTS INCLUDING \
             CONSTRAINTS, CONSTRAINT \"zn_partition_bounds\" CHECK (\"at\" >= E'2026-12-01 \
             00:00:00+00'::timestamptz AND \"at\" < E'2027-01-01 00:00:00+00'::timestamptz))"
                .to_owned(),
            "REVOKE ALL ON \"zn_t_log_p202612\" FROM PUBLIC".to_owned(),
            "REVOKE ALL ON \"zn_t_log_p202612\" FROM \"zn_app\"".to_owned(),
            "DO $zn$BEGIN IF EXISTS (SELECT 1 FROM pg_catalog.pg_class AS c, \
             pg_catalog.aclexplode(c.relacl) AS a WHERE c.oid = \
             pg_catalog.to_regclass('\"zn_t_log_p202612\"') AND a.grantee <> c.relowner) THEN \
             RAISE EXCEPTION '% grants rights to a role besides its owner (default privileges?); \
             rows are reached only through the parent: remove the default privileges on tables of \
             the owner, then run again', 'zn_t_log_p202612' USING ERRCODE = 'ZN153'; END IF; \
             END$zn$"
                .to_owned(),
            "COMMENT ON TABLE \"zn_t_log_p202612\" IS 'znova time partition'".to_owned(),
            "ALTER TABLE \"zn_t_log_p202612\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"
                .to_owned(),
            format!(
                "CREATE POLICY \"tenant\" ON \"zn_t_log_p202612\" USING ({expr}) WITH CHECK ({expr})"
            ),
            "ALTER TABLE \"zn_t_log_p202612\" ADD CONSTRAINT \"zn_t_log__pk_p202612\" PRIMARY KEY \
             (\"tenant_id\", \"at\", \"seq\")"
                .to_owned(),
            "CREATE INDEX \"zn_t_log__kind__ix_p202612\" ON \"zn_t_log_p202612\" (\"tenant_id\", \
             \"kind\", \"at\")"
                .to_owned(),
            "ALTER TABLE \"zn_t_log\" ATTACH PARTITION \"zn_t_log_p202612\" FOR VALUES FROM \
             (E'2026-12-01 00:00:00+00') TO (E'2027-01-01 00:00:00+00')"
                .to_owned(),
            "ALTER TABLE \"zn_t_log_p202612\" DROP CONSTRAINT \"zn_partition_bounds\"".to_owned(),
        ]
    );
    assert!(op.unit().starts_with("BEGIN;\n") && op.unit().ends_with("COMMIT"));
    // The mark and the guard's state go into literals as they are.
    assert!(MARKER.bytes().all(|b| b.is_ascii_lowercase() || b == b' '));
    assert!(SHAPE_STATE.bytes().all(|b| b.is_ascii_alphanumeric()) && SHAPE_STATE.len() == 5);
}

#[test]
fn indexes_detaches_and_drops_render_with_their_transaction_mode() {
    let id = |n: &str| Ident::new(n).unwrap_or_else(|e| panic!("{e}"));
    let on_parent = DdlOp::IndexOnParent(Index {
        name: id("zn_t_log__u"),
        table: id("zn_t_log"),
        columns: vec![id("tenant_id"), id("at")],
        unique: true,
        desc_nulls_last: vec![],
    });
    assert_eq!(
        on_parent.statements(),
        [
            "CREATE UNIQUE INDEX IF NOT EXISTS \"zn_t_log__u\" ON ONLY \"zn_t_log\" (\"tenant_id\", \
          \"at\")"
        ]
    );
    assert!(on_parent.in_transaction());
    assert_eq!(on_parent.lock(), crate::ddl::Lock::ShareRowExclusive);
    let attach = DdlOp::AttachIndex {
        index: id("zn_t_log__u"),
        partition_index: id("zn_t_log__u_p202612"),
    };
    assert_eq!(
        attach.statements(),
        ["ALTER INDEX \"zn_t_log__u\" ATTACH PARTITION \"zn_t_log__u_p202612\""]
    );
    assert!(attach.in_transaction());
    let detach = DdlOp::DetachPartition {
        parent: id("zn_t_log"),
        partition: id("zn_t_log_p202501"),
    };
    assert_eq!(
        detach.statements(),
        ["ALTER TABLE \"zn_t_log\" DETACH PARTITION \"zn_t_log_p202501\" CONCURRENTLY"]
    );
    assert!(!detach.in_transaction());
    assert_eq!(detach.lock(), crate::ddl::Lock::ShareUpdateExclusive);
    let finalize = DdlOp::FinalizeDetach {
        parent: id("zn_t_log"),
        partition: id("zn_t_log_p202501"),
    };
    assert_eq!(
        finalize.statements(),
        ["ALTER TABLE \"zn_t_log\" DETACH PARTITION \"zn_t_log_p202501\" FINALIZE"]
    );
    assert!(!finalize.in_transaction());
    let drop = DdlOp::DropDetached {
        table: id("zn_t_log_p202501"),
    };
    let statements = drop.statements();
    assert_eq!(statements.len(), 2);
    let guard = &statements[0];
    for part in [
        "to_regclass('\"zn_t_log_p202501\"')",
        "IF c.relispartition THEN RAISE EXCEPTION '% is still a partition",
        "obj_description(c.oid, 'pg_class') IS DISTINCT FROM 'znova time partition'",
        "USING ERRCODE = 'ZN153'",
    ] {
        assert!(guard.contains(part), "{part}: {guard}");
    }
    assert_eq!(
        guard.matches("USING ERRCODE = 'ZN153'").count(),
        2,
        "{guard}"
    );
    assert_eq!(statements[1], "DROP TABLE IF EXISTS \"zn_t_log_p202501\"");
    assert!(drop.in_transaction());
    assert_eq!(drop.lock(), crate::ddl::Lock::AccessExclusive);
}

#[test]
fn headroom_counts_to_the_end_of_the_newest_partition() {
    let now = month(2026, 12).start() + 86_400;
    let head = |newest, current, next| Head {
        table: "zn_t_log".to_owned(),
        newest,
        current,
        next,
    };
    let dec = head(Some(month(2026, 12)), true, false);
    assert_eq!(dec.headroom(now), month(2027, 1).start() - now);
    assert!(dec.short(), "only the current month");
    let jan = head(Some(month(2027, 1)), true, true);
    assert!(!jan.short(), "the current and the next month are made");
    assert_eq!(jan.headroom(now), month(2027, 2).start() - now);
    let gap = head(Some(month(2027, 3)), false, true);
    assert!(
        gap.short(),
        "later months do not stand in for a missing current one"
    );
    let none = head(None, false, false);
    assert!(none.short());
    assert_eq!(none.headroom(now), -86_400);
    let old = head(Some(month(2026, 10)), false, false);
    assert!(old.short());
    assert!(old.headroom(now) < 0);
}

#[test]
fn head_rows_decode_and_refuse_other_shapes() {
    let rows = vec![
        vec![
            Some(Value::Text("zn_t_log".to_owned())),
            Some(Value::Text("zn_t_log_p202703".to_owned())),
            Some(Value::Bool(true)),
            Some(Value::Bool(true)),
        ],
        vec![
            Some(Value::Text("zn_t_other".to_owned())),
            None,
            Some(Value::Bool(false)),
            Some(Value::Bool(false)),
        ],
    ];
    assert_eq!(
        heads_rows(rows),
        Ok(vec![
            Head {
                table: "zn_t_log".to_owned(),
                newest: Some(month(2027, 3)),
                current: true,
                next: true,
            },
            Head {
                table: "zn_t_other".to_owned(),
                newest: None,
                current: false,
                next: false,
            },
        ])
    );
    let bool = |b| Some(Value::Bool(b));
    assert!(heads_rows(vec![vec![None, None, bool(true), bool(true)]]).is_err());
    assert!(
        heads_rows(vec![vec![
            Some(Value::Text("t".to_owned())),
            Some(Value::Int(1)),
            bool(true),
            bool(true),
        ]])
        .is_err()
    );
    assert!(
        heads_rows(vec![vec![
            Some(Value::Text("t".to_owned())),
            None,
            None,
            bool(true)
        ]])
        .is_err(),
        "a missing month flag"
    );
    let st = heads_statement(&["zn_t_log"], month(2026, 12));
    assert_eq!(st.sql, HEADS);
    assert_eq!(
        st.params,
        vec![
            Some(Value::Json(serde_json::json!(["zn_t_log"]))),
            Some(Value::Text("_p202612".to_owned())),
            Some(Value::Text("_p202701".to_owned())),
        ]
    );
}

#[test]
fn every_error_names_its_code() {
    let all = [
        PartitionError::Ahead { given: "x".into() },
        PartitionError::declaration("t", "w"),
        PartitionError::Keep {
            var: "V",
            given: "x".into(),
            min: 1,
            max: 2,
        },
        PartitionError::shape("t", "w"),
        PartitionError::Step {
            table: "t".into(),
            step: "s".into(),
            error: DbError::Connect("c".into()),
        },
        PartitionError::Catalog(DbError::Connect("c".into())),
        PartitionError::CheckEvery { given: "x".into() },
        PartitionError::Statement { given: "x".into() },
    ];
    let codes: Vec<&str> = all.iter().map(PartitionError::code).collect();
    assert_eq!(
        codes,
        [
            "ZN-M150", "ZN-M151", "ZN-M152", "ZN-M153", "ZN-M154", "ZN-M155", "ZN-M159", "ZN-M156"
        ]
    );
    let tables: Vec<Option<&str>> = all.iter().map(PartitionError::table).collect();
    assert_eq!(
        tables,
        [
            None,
            Some("t"),
            None,
            Some("t"),
            Some("t"),
            None,
            None,
            None
        ]
    );
    for e in all {
        assert!(e.to_string().starts_with(&format!("{}: ", e.code())), "{e}");
    }
}

// ── Keys lead with the tenant (docs/decisions.md 7.7 slice 2, rule 8) ──

#[test]
fn every_key_and_index_of_a_partitioned_table_leads_with_the_tenant() {
    let index_without: &'static [TableIndex] = Box::leak(Box::new([TableIndex {
        name: "zn_t_log__k",
        columns: &["kind", "tenant_id", "at"],
        unique: false,
    }]));
    let wrong = [
        Table {
            key_columns: &["at", "tenant_id", "seq"],
            ..LOG
        },
        Table {
            key_columns: &["at", "seq"],
            ..LOG
        },
        Table {
            indexes: index_without,
            ..LOG
        },
    ];
    for table in wrong {
        let refused = table.check();
        assert_eq!(code(refused.clone()), "ZN-M151", "{table:?}");
        let why = refused.err().map_or_else(String::new, |e| e.to_string());
        assert!(why.contains("must lead with tenant_id"), "{why}");
        assert_eq!(code(table.partition(month(2026, 1), &role())), "ZN-M151");
        assert_eq!(code(table.create(columns(), vec![], &role())), "ZN-M151");
    }
    assert_eq!(LOG.check(), Ok(()));
}
