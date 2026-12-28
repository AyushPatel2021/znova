use super::*;

fn role(name: &str) -> AppRole {
    AppRole::new(Ident::new(name).expect("valid")).expect("a valid role")
}

fn int(n: i64) -> Value {
    Value::Int(n)
}

#[test]
fn bounds_hold_at_the_maximum_and_refuse_one_above_and_zero() {
    for (what, max) in [
        ("limit", MAX_DUE_LIMIT),
        ("scan", MAX_DUE_SCAN),
        ("cap", MAX_DEPTH_CAP),
    ] {
        assert_eq!(bound(what, max, max), Ok(()));
        assert_eq!(bound(what, 1, max), Ok(()));
        for asked in [0, max + 1] {
            let e = bound(what, asked, max).expect_err("out of range");
            assert_eq!(e.code(), "ZN-S390");
            assert_eq!(
                e,
                DbError::Listing {
                    what,
                    asked,
                    min: 1,
                    max
                }
            );
            assert_eq!(
                e.to_string(),
                format!(
                    "ZN-S390: the cross-tenant listing's {what} is {asked}; it must be between 1 \
                     and {max}"
                )
            );
        }
    }
    assert_eq!(
        (MAX_DUE_LIMIT, MAX_DUE_SCAN, READY_CAP, MAX_DEPTH_CAP),
        (1_000, 10_000, 1_000, 100_000)
    );
}

#[test]
fn due_rows_are_tenants_then_a_resume_marker_per_half() {
    let rows = vec![
        vec![Some(int(7)), Some(int(3)), Some(int(0)), None],
        vec![Some(int(9)), Some(int(0)), Some(int(2)), None],
        vec![Some(int(9)), None, None, Some(int(3))],
        vec![Some(int(7)), None, None, Some(int(1))],
        vec![Some(int(4)), None, None, Some(int(2))],
    ];
    assert_eq!(
        due_rows(rows),
        Ok(Due {
            tenants: vec![
                DueTenant {
                    tenant: TenantId(7),
                    ready: 3,
                    schedules: 0
                },
                DueTenant {
                    tenant: TenantId(9),
                    ready: 0,
                    schedules: 2
                },
            ],
            resume: Resume {
                ready: Some(TenantId(7)),
                leases: Some(TenantId(4)),
                schedules: Some(TenantId(9)),
            },
        })
    );
    assert_eq!(due_rows(vec![]), Ok(Due::default()));
    for bad in [
        vec![vec![None, Some(int(1)), Some(int(0)), None]],
        vec![vec![Some(int(1)), Some(int(1)), Some(int(0))]],
        vec![vec![Some(int(1)), Some(int(-1)), Some(int(0)), None]],
        vec![vec![Some(int(1)), None, Some(int(0)), None]],
        vec![vec![Some(int(1)), None, None, None]],
        vec![vec![Some(int(1)), None, None, Some(int(0))]],
        vec![vec![Some(int(1)), None, None, Some(int(4))]],
        vec![vec![Some(int(1)), Some(int(1)), Some(int(0)), Some(int(1))]],
        vec![vec![
            Some(int(1)),
            Some(Value::Text("1".into())),
            Some(int(0)),
            None,
        ]],
    ] {
        assert_eq!(
            due_rows(bad).map_err(|e| e.code()),
            Err("ZN-S322"),
            "refused"
        );
    }
}

#[test]
fn depth_counts_stop_at_the_cap() {
    let depth = depth_rows(&[vec![Some(int(11)), Some(int(10)), Some(int(0))]], 10);
    assert_eq!(
        depth,
        Ok(QueueDepth {
            ready: Counted {
                n: 10,
                capped: true
            },
            running: Counted {
                n: 10,
                capped: false
            },
            tenants: Counted {
                n: 0,
                capped: false
            },
        })
    );
    assert_eq!(depth_rows(&[], 10).map_err(|e| e.code()), Err("ZN-S322"));
    assert_eq!(
        depth_rows(&[vec![Some(int(1)), None, Some(int(0))]], 10).map_err(|e| e.code()),
        Err("ZN-S322")
    );
}

fn flag(b: bool) -> Value {
    Value::Bool(b)
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

/// The sixteen columns of the role check, every one fit.
fn fit_row() -> Row {
    let mut row = vec![Some(flag(false)); ROLE_COLUMNS];
    for at in [3, 6, 11, 12, 13, 14, 15] {
        row[at] = None;
    }
    row
}

#[test]
fn every_unfit_across_role_is_named_first_problem_first() {
    assert_eq!(role_row(&[fit_row()]), Ok(AcrossRole::Fit));
    assert_eq!(role_row(&[]), Ok(AcrossRole::Missing));
    let cases: [(usize, Option<Value>, Unfit, &str); 15] = [
        (
            5,
            Some(flag(true)),
            Unfit::IsApp,
            "it is the application role",
        ),
        (
            4,
            Some(flag(true)),
            Unfit::AppMember,
            "could SET ROLE to it",
        ),
        (
            0,
            Some(flag(true)),
            Unfit::Login,
            "it can log in (it must be NOLOGIN)",
        ),
        (1, Some(flag(true)), Unfit::Superuser, "it is a superuser"),
        (2, Some(flag(true)), Unfit::BypassRls, "it has BYPASSRLS"),
        (7, Some(flag(true)), Unfit::CreateRole, "it has CREATEROLE"),
        (8, Some(flag(true)), Unfit::CreateDb, "it has CREATEDB"),
        (
            9,
            Some(flag(true)),
            Unfit::Replication,
            "it has REPLICATION",
        ),
        (
            3,
            Some(text("zn_owner")),
            Unfit::MemberOf("zn_owner".into()),
            "it is a member of \"zn_owner\"",
        ),
        (
            11,
            Some(text("ops")),
            Unfit::Member("ops".into()),
            "\"ops\" is its member",
        ),
        (
            10,
            Some(flag(true)),
            Unfit::CreatesInDatabase,
            "it may create schemas in the database",
        ),
        (
            6,
            Some(text("public")),
            Unfit::CreatesIn("public".into()),
            "it may create objects in schema \"public\"",
        ),
        (
            12,
            Some(text("zn_queue_depth(int4)")),
            Unfit::NotInPlace("zn_queue_depth(int4)".into()),
            "function \"zn_queue_depth(int4)\" is missing, not owned by it",
        ),
        (
            13,
            Some(text("public.zn_peek()")),
            Unfit::OtherDefiner("public.zn_peek()".into()),
            "\"public.zn_peek()\" is a SECURITY DEFINER function outside the reviewed list",
        ),
        (
            14,
            Some(text("public.zn_t_view")),
            Unfit::Owns("public.zn_t_view".into()),
            "it owns \"public.zn_t_view\", which is not a reviewed function",
        ),
    ];
    for (at, value, unfit, why) in cases {
        let mut row = fit_row();
        row[at] = value;
        assert!(unfit.to_string().contains(why), "{unfit}");
        assert_eq!(role_row(&[row]), Ok(AcrossRole::Unfit(unfit)));
    }
    let mut both = fit_row();
    both[0] = Some(flag(true));
    both[5] = Some(flag(true));
    assert_eq!(role_row(&[both]), Ok(AcrossRole::Unfit(Unfit::IsApp)));
    let mut late = fit_row();
    late[12] = Some(text(QUEUE_DEPTH));
    late[6] = Some(text("public"));
    assert_eq!(
        role_row(&[late]),
        Ok(AcrossRole::Unfit(Unfit::CreatesIn("public".into()))),
        "the role's own attributes come before its functions"
    );
    let short = vec![Some(flag(false)), Some(flag(false))];
    assert_eq!(role_row(&[short]).map_err(|e| e.code()), Err("ZN-S322"));
    let mut null_flag = fit_row();
    null_flag[10] = None;
    assert_eq!(role_row(&[null_flag]).map_err(|e| e.code()), Err("ZN-S322"));
}

#[test]
fn the_caps_and_clamps_in_the_bodies_are_the_constants() {
    let cap = format!("LIMIT {READY_CAP}) AS c");
    assert_eq!(DUE_TENANTS_BODY.matches(&cap).count(), 2);
    assert_eq!(
        DUE_TENANTS_BODY
            .matches(&format!("least(count(*), {READY_CAP})"))
            .count(),
        1
    );
    assert_eq!(
        DUE_TENANTS_BODY
            .matches(&format!("coalesce(l.n, 0), {READY_CAP})"))
            .count(),
        1
    );
    // Each half is bounded on its own: the two walks and the schedule read.
    let limit = format!("least(greatest($4, 1), {MAX_DUE_LIMIT})");
    let scan = format!("least(greatest($5, 1), {MAX_DUE_SCAN})");
    assert_eq!(DUE_TENANTS_BODY.matches(&limit).count(), 3);
    assert_eq!(DUE_TENANTS_BODY.matches(&scan).count(), 3);
    let depth = format!("least(greatest($1, 1), {MAX_DEPTH_CAP})");
    assert_eq!(QUEUE_DEPTH_BODY.matches(&depth).count(), 3);
    // Every read of a queue table is ordered like the index it walks.
    for body in [DUE_TENANTS_BODY, QUEUE_DEPTH_BODY] {
        let jobs = body.matches("FROM zn_job AS j").count();
        let schedules = body.matches("FROM zn_job_schedule AS d").count();
        assert!(jobs >= 4, "{body}");
        assert_eq!(body.matches("ORDER BY j.tenant_id, j.").count(), jobs);
        // The schedules are read over the `(next_at)` exception index (decisions 7.1).
        assert_eq!(body.matches("ORDER BY d.next_at").count(), schedules);
    }
}

#[test]
fn the_functions_are_definers_owned_by_the_across_role() {
    let ops = functions(&role("zn_app"), &role("zn_across")).expect("constants are valid");
    assert_eq!(ops.len(), 2);
    let names: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            DdlOp::Function(f) => {
                assert!(f.is_definer());
                Some(f.signature())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        [
            "\"zn_due_tenants\"(int8, int8, int8, int4, int4)",
            "\"zn_queue_depth\"(int4)"
        ]
    );
    let due = ops[0].statements();
    assert_eq!(
        due[1..9],
        [
            "REVOKE SELECT ON \"zn_job\" FROM \"zn_across\"",
            "GRANT SELECT (\"tenant_id\", \"state\", \"run_at\", \"lease_until\") ON \"zn_job\" TO \"zn_across\"",
            "DROP POLICY IF EXISTS \"across\" ON \"zn_job\"",
            "CREATE POLICY \"across\" ON \"zn_job\" AS PERMISSIVE FOR SELECT TO \"zn_across\" USING (true)",
            "REVOKE SELECT ON \"zn_job_schedule\" FROM \"zn_across\"",
            "GRANT SELECT (\"tenant_id\", \"next_at\") ON \"zn_job_schedule\" TO \"zn_across\"",
            "DROP POLICY IF EXISTS \"across\" ON \"zn_job_schedule\"",
            "CREATE POLICY \"across\" ON \"zn_job_schedule\" AS PERMISSIVE FOR SELECT TO \"zn_across\" USING (true)",
        ]
    );
    assert!(due[9].starts_with(
        "CREATE OR REPLACE FUNCTION \"zn_due_tenants\"(\"ready_after\" int8, \"lease_after\" int8, \
         \"schedule_after\" int8, \"limit\" int4, \"scan\" int4)\n \
         RETURNS TABLE (\"tenant_id\" int8, \"ready\" int4, \"schedules\" int4, \"resume\" int4)\n \
         LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp\nBEGIN ATOMIC\n\
         WITH RECURSIVE ready_walk"
    ));
    assert!(due[9].ends_with("LIMIT 1);\nEND"), "{}", due[9]);
    assert_eq!(
        due[10],
        "COMMENT ON FUNCTION \"zn_due_tenants\"(int8, int8, int8, int4, int4) \
         IS 'znova framework function'"
    );
    assert!(
        due[11].starts_with("DO $zn$DECLARE p regprocedure;")
            && due[11].contains("'\"zn_due_tenants\"(int8, int8, int8, int4, int4)'"),
        "the old signatures go: {}",
        due[11]
    );
    assert_eq!(
        due[12..14],
        [
            "REVOKE ALL ON FUNCTION \"zn_due_tenants\"(int8, int8, int8, int4, int4) FROM PUBLIC",
            "GRANT EXECUTE ON FUNCTION \"zn_due_tenants\"(int8, int8, int8, int4, int4) TO \"zn_app\"",
        ]
    );
    assert_eq!(
        due[15],
        "ALTER FUNCTION \"zn_due_tenants\"(int8, int8, int8, int4, int4) OWNER TO \"zn_across\""
    );
    let depth = ops[1].statements();
    assert_eq!(
        depth[2],
        "GRANT SELECT (\"tenant_id\", \"state\", \"run_at\", \"lease_until\") ON \"zn_job\" TO \"zn_across\"",
        "the depth's grant stands alone: every column its body reads"
    );
}

/// Each op revokes the across role's `SELECT` on a table and grants its own list again, so every
/// definer reading a table must list the same columns, or the last op to run would take the others'.
#[test]
fn every_definer_reading_a_table_lists_the_same_columns() {
    let ops = functions(&role("zn_app"), &role("zn_across")).expect("constants are valid");
    let mut seen: Vec<(String, Vec<String>)> = Vec::new();
    for op in &ops {
        let DdlOp::Function(f) = op else {
            unreachable!("only functions")
        };
        assert!(!f.reads().is_empty(), "{}", f.signature());
        for read in f.reads() {
            let table = read.table.as_str().to_owned();
            let columns: Vec<String> = read.columns.iter().map(|c| c.as_str().to_owned()).collect();
            match seen.iter().find(|(t, _)| *t == table) {
                Some((_, first)) => assert_eq!(*first, columns, "{table}"),
                None => seen.push((table, columns)),
            }
        }
    }
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].1, JOB_COLUMNS);
    assert_eq!(seen[1].1, SCHEDULE_COLUMNS);
}

#[test]
fn the_migration_builds_the_indexes_then_the_functions() {
    let lists = framework_migrations(&role("zn_app"), &role("zn_across")).expect("valid");
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].id, "sql-0001-across");
    let ops = &lists[0].ops;
    assert_eq!(ops.len(), 5);
    let texts: Vec<String> = ops[..3].iter().map(DdlOp::unit).collect();
    assert_eq!(
        texts,
        [
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__ready__ix\" ON \"zn_job\" \
             (\"tenant_id\", \"run_at\") WHERE \"state\" = E'ready'",
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__running__ix\" ON \"zn_job\" \
             (\"tenant_id\", \"lease_until\") WHERE \"state\" = E'running'",
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job_schedule__next_at__ix\" ON \
             \"zn_job_schedule\" (\"next_at\")",
        ]
    );
    assert!(ops[..3].iter().all(|op| !op.in_transaction()));
    assert!(
        ops[3..]
            .iter()
            .all(|op| matches!(op, DdlOp::Function(f) if f.is_definer()))
    );
}

// ── held tenants listed across tenants ──

#[test]
fn the_held_listing_bound_holds_at_its_maximum() {
    assert_eq!(MAX_HELD_LIMIT, 10_000);
    assert_eq!(bound("limit", MAX_HELD_LIMIT, MAX_HELD_LIMIT), Ok(()));
    for asked in [0, MAX_HELD_LIMIT + 1] {
        assert_eq!(
            bound("limit", asked, MAX_HELD_LIMIT).map_err(|e| e.code()),
            Err("ZN-S390")
        );
    }
    // The body clamps to the same bound again.
    assert!(
        HELD_TENANTS_BODY.ends_with("LIMIT least(greatest($2, 1), 10000);"),
        "{HELD_TENANTS_BODY}"
    );
}

#[test]
fn held_rows_are_tenant_ids_only() {
    let rows = vec![vec![Some(int(3))], vec![Some(int(5))]];
    assert_eq!(held_rows(&rows), Ok(vec![TenantId(3), TenantId(5)]));
    assert_eq!(held_rows(&[]), Ok(vec![]));
    for bad in [
        vec![None],
        vec![Some(Value::Text("3".into()))],
        vec![Some(int(3)), Some(int(90))],
        vec![],
    ] {
        let e = held_rows(std::slice::from_ref(&bad)).expect_err("another shape");
        assert_eq!(e.code(), "ZN-S322", "{bad:?}");
    }
}

#[test]
fn the_held_listing_is_a_definer_reading_the_tenant_column_only() {
    let op = held_function(&role("zn_app"), &role("zn_across")).expect("constants are valid");
    let DdlOp::Function(f) = &op else {
        unreachable!("a function op")
    };
    assert!(f.is_definer());
    assert_eq!(f.signature(), "\"zn_held_tenants\"(int8, int4)");
    let statements = op.statements();
    assert_eq!(
        statements[1..5],
        [
            "REVOKE SELECT ON \"zn_tenant_hold\" FROM \"zn_across\"",
            "GRANT SELECT (\"tenant_id\") ON \"zn_tenant_hold\" TO \"zn_across\"",
            "DROP POLICY IF EXISTS \"across\" ON \"zn_tenant_hold\"",
            "CREATE POLICY \"across\" ON \"zn_tenant_hold\" AS PERMISSIVE FOR SELECT TO \
             \"zn_across\" USING (true)",
        ]
    );
    assert!(statements[5].starts_with(
        "CREATE OR REPLACE FUNCTION \"zn_held_tenants\"(\"after\" int8, \"limit\" int4)\n \
         RETURNS TABLE (\"tenant_id\" int8)\n \
         LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp\nBEGIN ATOMIC\n"
    ));
    assert!(
        statements
            .iter()
            .any(|s| s == "GRANT EXECUTE ON FUNCTION \"zn_held_tenants\"(int8, int4) TO \"zn_app\""),
        "{statements:?}"
    );
    assert!(
        statements
            .iter()
            .any(|s| s == "ALTER FUNCTION \"zn_held_tenants\"(int8, int4) OWNER TO \"zn_across\""),
        "{statements:?}"
    );
    // Never the code or the message, and ordered by the primary key it walks.
    assert!(!HELD_TENANTS_BODY.contains("message") && !HELD_TENANTS_BODY.contains("code"));
    assert!(HELD_TENANTS_BODY.contains("ORDER BY h.tenant_id\n"));
    let lists = held_migrations(&role("zn_app"), &role("zn_across")).expect("valid");
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].id, "sql-0004-held-tenants");
    assert_eq!(lists[0].ops, vec![op]);
    assert!(lists[0].ops.iter().all(DdlOp::in_transaction));
}

#[test]
fn a_definer_a_newer_release_added_is_tolerated_after_every_problem() {
    let mut newer = fit_row();
    newer[15] = Some(Value::Json(serde_json::json!([
        "public.zn_next(int8)",
        "public.zn_other()"
    ])));
    assert_eq!(
        role_row(std::slice::from_ref(&newer)),
        Ok(AcrossRole::Newer(vec![
            "public.zn_next(int8)".into(),
            "public.zn_other()".into()
        ])),
        "every tolerated definer, not only the first"
    );
    let mut empty = fit_row();
    empty[15] = Some(Value::Json(serde_json::json!([])));
    assert_eq!(role_row(&[empty]), Ok(AcrossRole::Fit));
    let mut odd = fit_row();
    odd[15] = Some(Value::Json(serde_json::json!([1])));
    assert_eq!(
        role_row(&[odd]).map_err(|e| e.code()),
        Err("ZN-S322"),
        "a name that is not text"
    );
    let mut odd = fit_row();
    odd[15] = Some(text("public.zn_next(int8)"));
    assert_eq!(role_row(&[odd]).map_err(|e| e.code()), Err("ZN-S322"));
    newer[14] = Some(text("public.zn_t_view"));
    assert_eq!(
        role_row(std::slice::from_ref(&newer)),
        Ok(AcrossRole::Unfit(Unfit::Owns("public.zn_t_view".into())))
    );
    newer[14] = None;
    newer[0] = Some(flag(true));
    assert_eq!(role_row(&[newer]), Ok(AcrossRole::Unfit(Unfit::Login)));
}

// ── the planner's schema, read with the across role check (#833 step 5a) ──

#[test]
fn the_role_check_reads_the_current_schema_last() {
    let mut row = fit_row();
    row[ROLE_COLUMNS - 1] = Some(Value::Text("public".into()));
    assert_eq!(schema_of(&[row]), Ok("public".to_owned()));
    assert_eq!(schema_of(&[]), Ok(String::new()), "no role row, no schema");
    let code = |rows: &[Row]| schema_of(rows).err().map(|e| e.code());
    assert_eq!(code(&[fit_row()]), Some("ZN-S322"), "not a text");
    let mut null = fit_row();
    null[ROLE_COLUMNS - 1] = None;
    assert_eq!(code(&[null]), Some("ZN-S322"), "no current schema");
}
