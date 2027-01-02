//! Functions and partial indexes: the exact text, and every refusal of `Function::new`.

use super::*;
use crate::IdentError;

fn role(name: &str) -> AppRole {
    AppRole::new(id(name)).expect("a valid role")
}

/// An invoker function in the shape of a guard: plpgsql, a scalar result.
fn guard_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_probe_guard"),
        args: vec![
            (id("bad"), SqlType::Int8Array),
            (id("verdict"), SqlType::Text),
            (id("op"), SqlType::Int4),
        ],
        returns: Returns::Scalar(SqlType::Int4),
        body: FunctionBody::Fixed("BEGIN\n  RETURN 0;\nEND"),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        execute: vec![role("zn_app")],
        public: false,
        parallel_safe: false,
        strict: false,
    }
}

/// A definer function of the fixed list with a small body.
fn depth_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_queue_depth"),
        args: vec![(id("cap"), SqlType::Int4)],
        returns: Returns::Table(vec![
            (id("ready"), SqlType::Int8),
            (id("running"), SqlType::Int8),
            (id("tenants"), SqlType::Int8),
        ]),
        body: FunctionBody::Fixed("SELECT 1::int8, 2::int8, 3::int8;"),
        language: Language::SqlAtomic,
        volatility: Volatility::Stable,
        security: Security::Definer {
            owner: role("zn_across"),
            reads: vec![ReadGrant {
                table: id("zn_job"),
                columns: vec![id("tenant_id"), id("state")],
                policy: id("across"),
            }],
        },
        execute: vec![role("zn_app")],
        public: false,
        parallel_safe: false,
        strict: false,
    }
}

fn built(spec: FunctionSpec) -> DdlOp {
    DdlOp::Function(Function::new(spec).expect("a valid function"))
}

fn refused(spec: FunctionSpec) -> String {
    Function::new(spec).expect_err("refused").to_string()
}

#[test]
fn an_invoker_function_has_a_fixed_search_path_and_no_public_execute() {
    let op = built(guard_spec());
    assert_eq!(
        op.statements(),
        vec![
            "CREATE OR REPLACE FUNCTION \"zn_probe_guard\"(\"bad\" int8[], \"verdict\" text, \"op\" int4)\n \
             RETURNS int4\n LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp\n\
             AS $zn$\nBEGIN\n  RETURN 0;\nEND\n$zn$"
                .to_owned(),
            mark("zn_probe_guard", "int8[], text, int4"),
            drop_overloads("zn_probe_guard", "int8[], text, int4"),
            "REVOKE ALL ON FUNCTION \"zn_probe_guard\"(int8[], text, int4) FROM PUBLIC".to_owned(),
            "GRANT EXECUTE ON FUNCTION \"zn_probe_guard\"(int8[], text, int4) TO \"zn_app\"".to_owned(),
        ]
    );
    assert!(op.in_transaction());
    assert_eq!(op.lock(), Lock::NewObject);
    let DdlOp::Function(f) = &op else {
        unreachable!("built a function")
    };
    assert_eq!(f.name().as_str(), "zn_probe_guard");
    assert!(!f.is_definer());
    assert!(f.reads().is_empty(), "an invoker is granted nothing");
}

#[test]
fn a_definer_function_gets_its_reads_first_and_its_owner_last() {
    let op = built(depth_spec());
    assert_eq!(
        op.statements(),
        vec![
            "DO $zn$BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles AS r WHERE r.rolname = 'zn_across' \
             AND NOT r.rolcanlogin AND NOT r.rolsuper AND NOT r.rolbypassrls AND NOT r.rolcreaterole \
             AND NOT r.rolcreatedb AND NOT r.rolreplication \
             AND NOT pg_has_role('zn_app', r.oid, 'MEMBER') \
             AND NOT EXISTS (SELECT 1 FROM pg_roles AS m WHERE m.oid <> r.oid \
             AND pg_has_role(r.oid, m.oid, 'MEMBER')) \
             AND NOT EXISTS (SELECT 1 FROM pg_auth_members AS a JOIN pg_roles AS m ON m.oid = a.member \
             WHERE a.roleid = r.oid AND NOT m.rolsuper AND m.oid <> (SELECT d.datdba FROM pg_database \
             AS d WHERE d.datname = current_database())) \
             AND NOT has_database_privilege(r.oid, current_database(), 'CREATE') \
             AND NOT EXISTS (SELECT 1 FROM pg_namespace AS n WHERE n.nspname NOT LIKE 'pg\\_%' \
             AND n.nspname <> 'information_schema' AND has_schema_privilege(r.oid, n.oid, 'CREATE'))) \
             THEN RAISE EXCEPTION 'ZN-S389: role % cannot own %: it must pass the start check on the \
             across role (ZN-H497)', 'zn_across', 'zn_queue_depth'; END IF; END$zn$"
                .to_owned(),
            "REVOKE SELECT ON \"zn_job\" FROM \"zn_across\"".to_owned(),
            "GRANT SELECT (\"tenant_id\", \"state\") ON \"zn_job\" TO \"zn_across\"".to_owned(),
            "DROP POLICY IF EXISTS \"across\" ON \"zn_job\"".to_owned(),
            "CREATE POLICY \"across\" ON \"zn_job\" AS PERMISSIVE FOR SELECT TO \"zn_across\" USING (true)"
                .to_owned(),
            "CREATE OR REPLACE FUNCTION \"zn_queue_depth\"(\"cap\" int4)\n \
             RETURNS TABLE (\"ready\" int8, \"running\" int8, \"tenants\" int8)\n \
             LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp\n\
             BEGIN ATOMIC\nSELECT 1::int8, 2::int8, 3::int8;\nEND"
                .to_owned(),
            mark("zn_queue_depth", "int4"),
            drop_overloads("zn_queue_depth", "int4"),
            "REVOKE ALL ON FUNCTION \"zn_queue_depth\"(int4) FROM PUBLIC".to_owned(),
            "GRANT EXECUTE ON FUNCTION \"zn_queue_depth\"(int4) TO \"zn_app\"".to_owned(),
            "DO $zn$BEGIN EXECUTE format('GRANT CREATE ON SCHEMA %I TO \"zn_across\"', current_schema()); END$zn$"
                .to_owned(),
            "ALTER FUNCTION \"zn_queue_depth\"(int4) OWNER TO \"zn_across\"".to_owned(),
            "DO $zn$BEGIN EXECUTE format('REVOKE CREATE ON SCHEMA %I FROM \"zn_across\"', current_schema()); END$zn$"
                .to_owned(),
        ]
    );
    assert!(op.in_transaction());
    assert_eq!(op.lock(), Lock::AccessExclusive);
    assert!(op.unit().starts_with("BEGIN;\nDO $zn$BEGIN IF NOT EXISTS"));
    let mut two = depth_spec();
    two.execute.push(role("zn_jobs"));
    let guard = built(two).statements().remove(0);
    assert!(
        guard.contains(
            "AND NOT pg_has_role('zn_app', r.oid, 'MEMBER') \
             AND NOT pg_has_role('zn_jobs', r.oid, 'MEMBER') AND NOT EXISTS"
        ),
        "{guard}"
    );
}

#[test]
fn several_execute_roles_each_get_a_grant() {
    let mut spec = guard_spec();
    spec.execute.push(role("zn_jobs"));
    let statements = built(spec).statements();
    assert_eq!(
        statements[4..],
        [
            "GRANT EXECUTE ON FUNCTION \"zn_probe_guard\"(int8[], text, int4) TO \"zn_app\"",
            "GRANT EXECUTE ON FUNCTION \"zn_probe_guard\"(int8[], text, int4) TO \"zn_jobs\"",
        ]
    );
}

#[test]
fn every_listed_definer_returns_only_tenant_ids_and_counts() {
    for Definer {
        name,
        returns: columns,
        ..
    } in DEFINERS
    {
        assert!(name.starts_with("zn_"), "{name}");
        assert!(!columns.is_empty(), "{name}");
        for (column, ty) in columns {
            let tenant = *column == TENANT_COLUMN && *ty == SqlType::Int8;
            let count = *column != TENANT_COLUMN && *column != "id" && ty.is_count();
            assert!(tenant || count, "{name}.{column} {}", ty.as_sql());
        }
    }
    assert!(!SqlType::Text.is_count());
    assert!(!SqlType::Int8Array.is_count());
}

#[test]
fn a_definer_outside_the_list_or_its_columns_is_refused() {
    let mut spec = depth_spec();
    spec.name = id("zn_list_rows");
    let e = refused(spec);
    assert!(
        e.starts_with("ZN-S389: \"zn_list_rows\"") && e.contains("not in the fixed list"),
        "{e}"
    );

    let mut spec = depth_spec();
    spec.returns = Returns::Table(vec![
        (id("ready"), SqlType::Int8),
        (id("running"), SqlType::Int8),
        (id("name"), SqlType::Text),
    ]);
    let e = refused(spec);
    assert!(
        e.contains("must return exactly (ready int8, running int8, tenants int8)"),
        "{e}"
    );

    let mut spec = depth_spec();
    spec.returns = Returns::Table(vec![
        (id("ready"), SqlType::Int8),
        (id("running"), SqlType::Int8),
        (id("tenants"), SqlType::Int8),
        (id("id"), SqlType::Int8),
    ]);
    assert!(refused(spec).starts_with("ZN-S389"));

    let mut spec = depth_spec();
    spec.returns = Returns::Scalar(SqlType::Int8);
    assert!(refused(spec).starts_with("ZN-S389"));

    // Other arguments make another identity in the catalog: an overload, refused.
    let mut spec = depth_spec();
    spec.args = vec![(id("cap"), SqlType::Int8)];
    let e = refused(spec);
    assert!(
        e.starts_with("ZN-S389") && e.contains("the arguments of zn_queue_depth(int4)"),
        "{e}"
    );
    let mut spec = depth_spec();
    spec.args.push((id("more"), SqlType::Int4));
    assert!(refused(spec).starts_with("ZN-S389"));
}

#[test]
fn a_definer_must_be_standard_sql_read_columns_and_not_run_as_its_caller() {
    let mut spec = depth_spec();
    spec.language = Language::Plpgsql;
    spec.body = FunctionBody::Fixed("BEGIN RETURN; END");
    let e = refused(spec);
    assert!(
        e.starts_with("ZN-S389") && e.contains("BEGIN ATOMIC"),
        "{e}"
    );

    let mut spec = depth_spec();
    spec.security = Security::Definer {
        owner: role("zn_across"),
        reads: vec![],
    };
    assert!(refused(spec).contains("it reads no table"));

    let mut spec = depth_spec();
    spec.security = Security::Definer {
        owner: role("zn_across"),
        reads: vec![ReadGrant {
            table: id("zn_job"),
            columns: vec![],
            policy: id("across"),
        }],
    };
    assert!(refused(spec).contains("its read of \"zn_job\" names no column"));

    let mut spec = depth_spec();
    spec.execute.push(role("zn_across"));
    assert!(refused(spec).contains("its owner \"zn_across\" is in the execute list"));
}

#[test]
fn a_function_that_cannot_be_rendered_is_refused() {
    type Change = fn(&mut FunctionSpec);
    let cases: [(Change, &str); 8] = [
        (
            |s| s.body = FunctionBody::Fixed("  \n "),
            "the body is empty",
        ),
        (
            |s| s.body = FunctionBody::Fixed("BEGIN RETURN 0;\0 END"),
            "the body holds NUL",
        ),
        (
            |s| s.body = FunctionBody::Fixed("BEGIN RETURN $zn$ x $zn$; END"),
            "the body holds the quote tag $zn$",
        ),
        (
            |s| {
                s.language = Language::SqlAtomic;
                s.body = FunctionBody::Fixed("SELECT 0");
            },
            "must end its last statement with ;",
        ),
        (
            |s| s.args.push((id("op"), SqlType::Int8)),
            "\"op\" is used twice",
        ),
        (
            |s| s.returns = Returns::Table(vec![(id("bad"), SqlType::Int4)]),
            "\"bad\" is used twice",
        ),
        (
            |s| s.returns = Returns::Table(vec![]),
            "the result table has no column",
        ),
        (|s| s.execute.clear(), "no role may execute it"),
    ];
    for (change, why) in cases {
        let mut spec = guard_spec();
        change(&mut spec);
        let e = Function::new(spec).expect_err(why);
        assert_eq!(e.code(), "ZN-S391", "{e}");
        assert!(
            e.to_string()
                .starts_with("ZN-S391: function \"zn_probe_guard\"")
                && e.to_string().contains(why),
            "{e}"
        );
    }
    let named = FunctionError::name("sql-0001-across", &IdentError::Empty);
    assert_eq!(named.code(), "ZN-S391");
    assert!(named.to_string().contains("a name is invalid"), "{named}");
}

#[test]
fn a_partial_index_is_built_concurrently_over_the_rows_it_keeps() {
    let index = Index {
        name: id("zn_job__ready__ix"),
        table: id("zn_job"),
        columns: vec![id("tenant_id"), id("run_at")],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    let op = DdlOp::CreatePartialIndex(PartialIndex {
        index,
        filter: IndexFilter::Equals {
            column: id("state"),
            value: Literal::Text(text("ready")),
        },
    });
    assert_eq!(
        one(&op),
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__ready__ix\" ON \"zn_job\" \
         (\"tenant_id\", \"run_at\") WHERE \"state\" = E'ready'"
    );
    assert_eq!(op.unit(), one(&op));
    assert!(!op.in_transaction());
    assert_eq!(op.lock(), Lock::ShareUpdateExclusive);
}

/// The statement after every `CREATE OR REPLACE FUNCTION`: each other function of `name` in the
/// current schema dropped, so a changed signature leaves no old overload behind.
fn drop_overloads(name: &str, types: &str) -> String {
    format!(
        "DO $zn$DECLARE p regprocedure; BEGIN FOR p IN SELECT o.oid::regprocedure \
         FROM pg_catalog.pg_proc AS o WHERE o.proname = '{name}' \
         AND o.pronamespace = pg_catalog.to_regnamespace(pg_catalog.current_schema()) \
         AND o.oid IS DISTINCT FROM pg_catalog.to_regprocedure(pg_catalog.format('%I.%s', \
         pg_catalog.current_schema(), '\"{name}\"({types})')) \
         LOOP EXECUTE pg_catalog.format('DROP FUNCTION %s', p); END LOOP; END$zn$"
    )
}

/// A trigger function: no arguments, plpgsql, volatile, invoker, executed by nobody.
fn trigger_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_probe_changed"),
        args: vec![],
        returns: Returns::Trigger,
        body: FunctionBody::Fixed("BEGIN\n  RETURN NULL;\nEND"),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        execute: vec![],
        public: false,
        parallel_safe: false,
        strict: false,
    }
}

#[test]
fn a_trigger_function_returns_trigger_and_nobody_may_execute_it() {
    let op = built(trigger_spec());
    assert_eq!(
        op.statements(),
        vec![
            "CREATE OR REPLACE FUNCTION \"zn_probe_changed\"()\n RETURNS trigger\n LANGUAGE plpgsql \
             VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp\n\
             AS $zn$\nBEGIN\n  RETURN NULL;\nEND\n$zn$"
                .to_owned(),
            mark("zn_probe_changed", ""),
            drop_overloads("zn_probe_changed", ""),
            "REVOKE ALL ON FUNCTION \"zn_probe_changed\"() FROM PUBLIC".to_owned(),
        ]
    );
    assert_eq!(op.lock(), Lock::NewObject);
}

#[test]
fn a_trigger_function_of_another_shape_is_refused() {
    type Change = fn(&mut FunctionSpec);
    let cases: [(Change, &str); 5] = [
        (
            |s| s.args = vec![(id("a"), SqlType::Int8)],
            "a trigger function takes no arguments",
        ),
        (
            |s| {
                s.language = Language::SqlAtomic;
                s.body = FunctionBody::Fixed("SELECT 1;");
            },
            "a trigger function is plpgsql",
        ),
        (
            |s| s.volatility = Volatility::Stable,
            "a trigger function is VOLATILE",
        ),
        (
            |s| {
                s.security = Security::Definer {
                    owner: role("zn_across"),
                    reads: vec![],
                }
            },
            "a trigger function runs as the writer (SECURITY INVOKER)",
        ),
        (
            |s| s.execute = vec![role("zn_app")],
            "a trigger function is run by its triggers only: no role may execute it",
        ),
    ];
    for (change, why) in cases {
        let mut spec = trigger_spec();
        change(&mut spec);
        assert_eq!(
            refused(spec),
            format!("ZN-S391: function \"zn_probe_changed\" cannot be rendered: {why}")
        );
    }
}

#[test]
fn a_trigger_runs_a_trigger_function_after_each_row_written() {
    let DdlOp::Function(f) = built(trigger_spec()) else {
        unreachable!("built a function")
    };
    let events = [
        TriggerEvent::Insert,
        TriggerEvent::Update,
        TriggerEvent::Insert,
        TriggerEvent::Delete,
    ];
    let t = Trigger::after_row(id("zn_probe__changed__tg"), id("zn_probe"), &events, &f)
        .expect("a valid trigger");
    assert_eq!(
        t.events(),
        [
            TriggerEvent::Insert,
            TriggerEvent::Update,
            TriggerEvent::Delete
        ],
        "each event once"
    );
    let op = DdlOp::Trigger(t);
    assert_eq!(
        op.statements(),
        vec![
            "CREATE OR REPLACE TRIGGER \"zn_probe__changed__tg\" AFTER INSERT OR UPDATE OR DELETE \
             ON \"zn_probe\" FOR EACH ROW EXECUTE FUNCTION \"zn_probe_changed\"()"
                .to_owned()
        ]
    );
    assert!(op.in_transaction());
    assert_eq!(op.lock(), Lock::ShareRowExclusive);
    let update = Trigger::after_row(id("t"), id("zn_probe"), &[TriggerEvent::Update], &f)
        .expect("a valid trigger");
    assert_eq!(update.function().as_str(), "zn_probe_changed");
    assert_eq!(
        DdlOp::Trigger(update).unit(),
        "CREATE OR REPLACE TRIGGER \"t\" AFTER UPDATE ON \"zn_probe\" FOR EACH ROW EXECUTE \
         FUNCTION \"zn_probe_changed\"()"
    );
    let none = Trigger::after_row(id("t"), id("zn_probe"), &[], &f).expect_err("no event");
    assert_eq!(
        none.to_string(),
        "ZN-S391: function \"zn_probe_changed\" cannot be rendered: a trigger needs at least one event"
    );
    let DdlOp::Function(guard) = built(guard_spec()) else {
        unreachable!("built a function")
    };
    let ordinary = Trigger::after_row(id("t"), id("zn_probe"), &[TriggerEvent::Insert], &guard)
        .expect_err("not a trigger function");
    assert_eq!(ordinary.code(), "ZN-S391");
    assert!(
        ordinary
            .to_string()
            .ends_with("a trigger runs a function that returns trigger"),
        "{ordinary}"
    );
}

/// The mark every framework function carries (R-rights3), rendered right after it.
fn mark(name: &str, types: &str) -> String {
    format!("COMMENT ON FUNCTION \"{name}\"({types}) IS 'znova framework function'")
}

// ── Writer definers (docs/decisions.md 7.7 "Writer definers") ──

/// `zn_audit_append(bytea) RETURNS int8`, as its entry says, with a small block body.
fn append_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_audit_append"),
        args: vec![(id("body"), SqlType::Bytea)],
        returns: Returns::Scalar(SqlType::Int8),
        body: FunctionBody::Fixed("BEGIN\n  RETURN 1;\nEND"),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Writer {
            owner: role("zn_audit"),
        },
        execute: vec![role("zn_app")],
        public: false,
        parallel_safe: false,
        strict: false,
    }
}

fn writer_refused(spec: FunctionSpec) -> String {
    Function::writer(spec).expect_err("refused").to_string()
}

#[test]
fn a_writer_renders_with_its_guard_first_and_its_owner_last() {
    let f = Function::writer(append_spec()).expect("the entry's shape");
    assert!(f.is_writer() && !f.is_definer());
    assert!(
        f.reads().is_empty(),
        "a writer's rights come with its migration"
    );
    let op = DdlOp::Function(f);
    let statements = op.statements();
    assert_eq!(
        statements[0],
        "DO $zn$BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles AS r WHERE r.rolname = 'zn_audit' \
         AND NOT r.rolcanlogin AND NOT r.rolsuper AND NOT r.rolbypassrls AND NOT r.rolcreaterole \
         AND NOT r.rolcreatedb AND NOT r.rolreplication \
         AND NOT EXISTS (SELECT 1 FROM pg_roles AS m WHERE m.oid <> r.oid \
         AND pg_has_role(r.oid, m.oid, 'MEMBER')) \
         AND NOT EXISTS (WITH RECURSIVE up (oid) AS (SELECT a.member FROM pg_auth_members AS a \
         WHERE a.roleid = r.oid UNION SELECT a.member FROM pg_auth_members AS a \
         JOIN up ON a.roleid = up.oid) \
         SELECT m.rolname FROM up JOIN pg_roles AS m ON m.oid = up.oid \
         WHERE m.oid <> r.oid AND NOT m.rolsuper \
         AND m.oid <> (SELECT d.datdba FROM pg_database AS d WHERE d.datname = current_database())) \
         AND NOT has_database_privilege(r.oid, current_database(), 'CREATE') \
         AND NOT EXISTS (SELECT 1 FROM pg_namespace AS n WHERE n.nspname NOT LIKE 'pg\\_%' \
         AND n.nspname <> 'information_schema' AND has_schema_privilege(r.oid, n.oid, 'CREATE'))) \
         THEN RAISE EXCEPTION 'ZN-S389: role % cannot own the writer %: it must pass the start \
         check on the audit role (ZN-H665)', 'zn_audit', 'zn_audit_append'; END IF; END$zn$"
    );
    assert_eq!(
        statements[1..],
        [
            "CREATE OR REPLACE FUNCTION \"zn_audit_append\"(\"body\" bytea)\n RETURNS int8\n \
             LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp\n\
             AS $zn$\nBEGIN\n  RETURN 1;\nEND\n$zn$"
                .to_owned(),
            mark("zn_audit_append", "bytea"),
            drop_overloads("zn_audit_append", "bytea"),
            "REVOKE ALL ON FUNCTION \"zn_audit_append\"(bytea) FROM PUBLIC".to_owned(),
            "GRANT EXECUTE ON FUNCTION \"zn_audit_append\"(bytea) TO \"zn_app\"".to_owned(),
            "DO $zn$BEGIN EXECUTE format('GRANT CREATE ON SCHEMA %I TO \"zn_audit\"', current_schema()); END$zn$"
                .to_owned(),
            "ALTER FUNCTION \"zn_audit_append\"(bytea) OWNER TO \"zn_audit\"".to_owned(),
            "DO $zn$BEGIN EXECUTE format('REVOKE CREATE ON SCHEMA %I FROM \"zn_audit\"', current_schema()); END$zn$"
                .to_owned(),
        ]
    );
    assert_eq!(
        op.lock(),
        Lock::NewObject,
        "a writer reads no table to grant"
    );
}

#[test]
fn a_table_writer_and_a_declare_body_are_its_entry_too() {
    let spec = FunctionSpec {
        name: id("zn_tenant_move"),
        args: vec![
            (id("to_state"), SqlType::Text),
            (id("tenants"), SqlType::Int8Array),
            (id("days"), SqlType::Int4),
            (id("bodies"), SqlType::ByteaArray),
        ],
        returns: Returns::Table(vec![(id("tenant_id"), SqlType::Int8)]),
        body: FunctionBody::Fixed("DECLARE n int8;\nBEGIN\n  RETURN;\nEND;"),
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Writer {
            owner: role("zn_audit"),
        },
        execute: vec![role("zn_operator")],
        public: false,
        parallel_safe: false,
        strict: false,
    };
    let f = Function::writer(spec).expect("the entry's shape");
    assert_eq!(
        f.signature(),
        "\"zn_tenant_move\"(text, int8[], int4, bytea[])"
    );
}

#[test]
fn a_writer_unlike_its_entry_is_refused_with_s389() {
    let mut other = append_spec();
    other.name = id("zn_audit_erase");
    assert!(writer_refused(other).contains("not in the reviewed list of writers"));
    let mut args = append_spec();
    args.args = vec![(id("body"), SqlType::Text)];
    assert!(writer_refused(args).contains("the arguments of zn_audit_append(bytea)"));
    let mut ret = append_spec();
    ret.returns = Returns::Scalar(SqlType::Int4);
    assert!(writer_refused(ret).contains("it must return bigint"));
    let mut table = append_spec();
    table.returns = Returns::Table(vec![(id("seq"), SqlType::Int8)]);
    assert!(writer_refused(table).contains("it must return bigint"));
    let mut sql = append_spec();
    sql.language = Language::SqlAtomic;
    sql.body = FunctionBody::Fixed("SELECT 1;");
    assert!(writer_refused(sql).contains("LANGUAGE plpgsql"));
    for body in ["RETURN 1;", "BEGIN RETURN 1; APPEND", "SELECT 1; END"] {
        let mut spec = append_spec();
        spec.body = FunctionBody::Fixed(body);
        assert!(writer_refused(spec).contains("one plpgsql block"), "{body}");
    }
    let mut stable = append_spec();
    stable.volatility = Volatility::Stable;
    assert!(writer_refused(stable).contains("VOLATILE"));
    let mut own = append_spec();
    own.execute.push(role("zn_audit"));
    assert!(writer_refused(own).contains("its owner \"zn_audit\" is in the execute list"));
    let mut invoker = append_spec();
    invoker.security = Security::Invoker;
    assert!(writer_refused(invoker).contains("Security::Writer"));
    let e = Function::writer(append_spec().clone()).map(|_| ());
    assert!(e.is_ok());
    let mut empty = append_spec();
    empty.body = FunctionBody::Fixed("  ");
    let e = Function::writer(empty).expect_err("refused");
    assert_eq!(e.code(), "ZN-S391", "{e}");
    let mut named = append_spec();
    named.args = vec![];
    let e = Function::writer(named).expect_err("refused");
    assert_eq!(e.code(), "ZN-S389");
    assert!(
        e.to_string().starts_with(
            "ZN-S389: \"zn_audit_append\" cannot be a writer definer: it must take exactly"
        ) && e
            .to_string()
            .ends_with("(docs/decisions.md 7.7 \"Writer definers\")"),
        "{e}"
    );
}

#[test]
fn the_writers_are_the_four_reviewed_entries_with_their_reserved_migrations() {
    let entries: Vec<(String, String, &str)> = WRITERS
        .iter()
        .map(|w| (w.signature(), w.result(), w.migration))
        .collect();
    assert_eq!(
        entries,
        [
            (
                "zn_audit_append(bytea)".to_owned(),
                "bigint".to_owned(),
                AUDIT_LOG_MIGRATION
            ),
            (
                "zn_control_audit_append(bytea[])".to_owned(),
                "bigint".to_owned(),
                CONTROL_AUDIT_MIGRATION
            ),
            (
                "zn_tenant_create(text, text, int4, bytea)".to_owned(),
                "bigint".to_owned(),
                OPERATOR_WRITES_MIGRATION
            ),
            (
                "zn_tenant_move(text, int8[], int4, bytea[])".to_owned(),
                "TABLE(tenant_id bigint)".to_owned(),
                TENANT_LIFECYCLE_MIGRATION
            ),
        ]
    );
    assert_eq!(SqlType::Bytea.as_sql(), "bytea");
    assert_eq!(SqlType::ByteaArray.as_sql(), "bytea[]");
    assert!(!SqlType::Bytea.is_count() && !SqlType::ByteaArray.is_count());
    let names: Vec<&str> = [
        SqlType::Int4,
        SqlType::Int8,
        SqlType::Int8Array,
        SqlType::Text,
        SqlType::Bytea,
        SqlType::ByteaArray,
    ]
    .map(SqlType::catalog_name)
    .to_vec();
    assert_eq!(
        names,
        ["integer", "bigint", "bigint[]", "text", "bytea", "bytea[]"]
    );
    // No writer is a cross-tenant reader: the two lists never share a name.
    assert!(
        WRITERS
            .iter()
            .all(|w| DEFINERS.iter().all(|d| d.name != w.name))
    );
}

#[test]
fn a_definer_named_like_a_writer_is_still_refused_as_a_definer() {
    let mut spec = depth_spec();
    spec.name = id("zn_audit_append");
    assert!(refused(spec).contains("not in the fixed list"));
}

/// A pure SQL function every role may run (the audit log's hash).
fn public_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_probe_hash"),
        args: vec![(id("p_at"), SqlType::Timestamptz)],
        returns: Returns::Scalar(SqlType::Bytea),
        body: FunctionBody::Fixed("SELECT pg_catalog.int8send(1);"),
        language: Language::SqlAtomic,
        volatility: Volatility::Immutable,
        security: Security::Invoker,
        execute: vec![],
        public: true,
        parallel_safe: false,
        strict: false,
    }
}

#[test]
fn a_public_function_is_an_immutable_standard_sql_invoker() {
    let statements = built(public_spec()).statements();
    assert!(
        statements[0].contains("LANGUAGE sql IMMUTABLE SECURITY INVOKER"),
        "{statements:?}"
    );
    assert!(
        statements[0].contains("\"p_at\" timestamptz"),
        "{statements:?}"
    );
    assert_eq!(
        statements.last().map(String::as_str),
        Some("GRANT EXECUTE ON FUNCTION \"zn_probe_hash\"(timestamptz) TO PUBLIC")
    );
    assert_eq!(
        SqlType::Timestamptz.catalog_name(),
        "timestamp with time zone"
    );
    let refusals = [
        FunctionSpec {
            security: Security::Definer {
                owner: role("zn_across"),
                reads: vec![],
            },
            ..public_spec()
        },
        FunctionSpec {
            volatility: Volatility::Stable,
            ..public_spec()
        },
        FunctionSpec {
            language: Language::Plpgsql,
            body: FunctionBody::Fixed("BEGIN\n  RETURN NULL;\nEND"),
            ..public_spec()
        },
        FunctionSpec {
            returns: Returns::Table(vec![(id("n"), SqlType::Int8)]),
            ..public_spec()
        },
    ];
    for spec in refusals {
        let why = refused(spec);
        assert!(why.contains("PUBLIC may execute"), "{why}");
    }
    // Without PUBLIC, a function still needs a role to execute it.
    let unheld = refused(FunctionSpec {
        public: false,
        parallel_safe: false,
        ..public_spec()
    });
    assert!(unheld.contains("no role may execute it"), "{unheld}");
}

// ── a partial index over several values | the job purge's index ──

#[test]
fn a_partial_index_may_keep_the_rows_of_several_values() {
    let index = Index {
        name: id("zn_job__finished__ix"),
        table: id("zn_job"),
        columns: vec![id("tenant_id"), id("state"), id("finished_at")],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    let op = |values: Vec<Literal>| {
        DdlOp::CreatePartialIndex(PartialIndex {
            index: index.clone(),
            filter: IndexFilter::OneOf {
                column: id("state"),
                values,
            },
        })
    };
    let finished = op(vec![
        Literal::Text(text("done")),
        Literal::Text(text("dead")),
    ]);
    assert_eq!(
        one(&finished),
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__finished__ix\" ON \"zn_job\" \
         (\"tenant_id\", \"state\", \"finished_at\") WHERE \"state\" IN (E'done', E'dead')"
    );
    assert!(!finished.in_transaction());
    assert_eq!(finished.lock(), Lock::ShareUpdateExclusive);
    // No value keeps no row, never an `IN ()` Postgres refuses.
    assert!(one(&op(Vec::new())).ends_with(" WHERE false"));
}

#[test]
fn a_partial_index_may_compare_two_columns_of_the_row() {
    let index = Index {
        name: id("zn_job__last_attempt__ix"),
        table: id("zn_job"),
        columns: vec![id("tenant_id"), id("lease_until")],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    let op = |compare| {
        DdlOp::CreatePartialIndex(PartialIndex {
            index: index.clone(),
            filter: IndexFilter::EqualsAndCompare {
                column: id("state"),
                value: Literal::Text(text("running")),
                left: id("attempts"),
                compare,
                right: id("max_attempts"),
            },
        })
    };
    let last = op(Compare::AtLeast);
    assert_eq!(
        one(&last),
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__last_attempt__ix\" ON \"zn_job\" \
         (\"tenant_id\", \"lease_until\") WHERE \"state\" = E'running' AND \"attempts\" >= \
         \"max_attempts\""
    );
    assert!(!last.in_transaction());
    assert_eq!(last.lock(), Lock::ShareUpdateExclusive);
    assert!(
        one(&op(Compare::Less))
            .ends_with(" WHERE \"state\" = E'running' AND \"attempts\" < \"max_attempts\"")
    );
}

// ── Inline functions and PARALLEL SAFE (docs/decisions.md 7.20, the money functions) ──

/// An inline function: one expression, an immutable, parallel-safe invoker.
fn inline_spec() -> FunctionSpec {
    FunctionSpec {
        name: id("zn_probe_twice"),
        args: vec![(id("d"), SqlType::Int4)],
        returns: Returns::Scalar(SqlType::Numeric),
        body: FunctionBody::Fixed("d * 2"),
        language: Language::SqlInline,
        volatility: Volatility::Immutable,
        security: Security::Invoker,
        execute: vec![role("zn_app")],
        public: false,
        parallel_safe: true,
        strict: false,
    }
}

#[test]
fn an_inline_function_is_a_standard_body_without_a_search_path() {
    let op = built(inline_spec());
    assert_eq!(
        op.statements()[0],
        "CREATE OR REPLACE FUNCTION \"zn_probe_twice\"(\"d\" int4)\n RETURNS numeric\n LANGUAGE sql \
         IMMUTABLE PARALLEL SAFE SECURITY INVOKER\nRETURN d * 2"
    );
    // A plpgsql function keeps its search path, and says PARALLEL SAFE only when asked to.
    let mut spec = guard_spec();
    spec.volatility = Volatility::Immutable;
    spec.parallel_safe = true;
    spec.returns = Returns::Scalar(SqlType::Bool);
    assert!(built(spec.clone()).statements()[0].contains(
        "\n RETURNS bool\n LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE SECURITY INVOKER SET \
         search_path = pg_catalog, pg_temp\nAS $zn$"
    ));
    spec.parallel_safe = false;
    assert!(
        built(spec).statements()[0]
            .contains(" LANGUAGE plpgsql IMMUTABLE SECURITY INVOKER SET search_path")
    );
}

#[test]
fn an_inline_function_of_another_shape_is_refused() {
    type Change = fn(&mut FunctionSpec);
    let cases: [(Change, &str); 6] = [
        (
            |s| s.body = FunctionBody::Fixed("d * 2;"),
            "an inline body is one expression, without ;",
        ),
        (
            |s| s.volatility = Volatility::Stable,
            "an inline function is IMMUTABLE",
        ),
        (
            |s| s.returns = Returns::Table(vec![(id("v"), SqlType::Numeric)]),
            "an inline function returns one value",
        ),
        (
            |s| s.public = true,
            "PUBLIC may not execute an inline function",
        ),
        (
            |s| {
                s.security = Security::Definer {
                    owner: role("zn_across"),
                    reads: Vec::new(),
                };
            },
            "an inline function runs as its caller (SECURITY INVOKER)",
        ),
        (
            |s| {
                s.language = Language::Plpgsql;
                s.body = FunctionBody::Fixed("BEGIN\n  RETURN 0;\nEND");
                s.volatility = Volatility::Volatile;
            },
            "a VOLATILE function is never PARALLEL SAFE",
        ),
    ];
    for (change, why) in cases {
        let mut spec = inline_spec();
        change(&mut spec);
        let e = refused(spec);
        assert!(e.starts_with("ZN-S391") && e.contains(why), "{why}: {e}");
    }
}

#[test]
fn a_number_keys_body_is_a_trigger_functions_and_an_inline_function_is_not_strict() {
    let body = || FunctionBody::NumberKey {
        column: id("price"),
        key: id("price__nk"),
    };
    let text = refused(FunctionSpec {
        body: body(),
        ..guard_spec()
    });
    assert!(
        text.contains("a number key's body is a trigger function's"),
        "{text}"
    );
    assert!(
        Function::new(FunctionSpec {
            body: body(),
            ..trigger_spec()
        })
        .is_ok()
    );
    let text = refused(FunctionSpec {
        strict: true,
        ..inline_spec()
    });
    assert!(text.contains("an inline function is not STRICT"), "{text}");
}
