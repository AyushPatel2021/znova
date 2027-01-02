//! The texts of the number key: the migration, the trigger op and what the start compares. What they do is
//! proven on a real Postgres in `tests/num_key.rs` and `tests/control.rs`.

use super::*;
use crate::ddl::{Lock, NumberKey};

fn id(name: &str) -> Ident {
    Ident::new(name).expect("a valid name")
}

fn key(name: &str, column: &str, key: &str) -> Result<NumberKey, FunctionError> {
    NumberKey::new(id(name), id("plan_line"), id(column), id(key))
}

/// The expression `trigger_body` gives for the literals `'price__nk'` and `'price'`, written out once by hand:
/// the text is a contract (docs/decisions.md 5, *Number keys*), so a change here needs a release that accepts
/// the new text before one that makes it.
const BODY_OF_PRICE: &str = concat!(
    "'BEGIN NEW.' || '\"' || pg_catalog.replace('price__nk', '\"', '\"\"') || '\"' || ' := ' || ",
    "'\"' || pg_catalog.replace(pg_catalog.current_schema()::text, '\"', '\"\"') || '\"' || ",
    "'.zn_num_key(NEW.' || '\"' || pg_catalog.replace('price', '\"', '\"\"') || '\"' || '); RETURN NEW; END'",
);

#[test]
fn the_migration_makes_the_function_for_the_application_role_alone() {
    let app = AppRole::new(id("zn_app")).expect("a role");
    let list = framework_migrations(&app).expect("builds");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "sql-0031-num-key");
    assert_eq!(list[0].ops.len(), 1);
    let sql = list[0].ops[0].statements();
    assert!(
        sql[0].starts_with(
            "CREATE OR REPLACE FUNCTION \"zn_num_key\"(\"v\" numeric)\n RETURNS bytea\n LANGUAGE plpgsql \
             IMMUTABLE STRICT PARALLEL SAFE SECURITY INVOKER SET search_path = pg_catalog, pg_temp\n\
             AS $zn$\nDECLARE\n"
        ),
        "{}",
        sql[0]
    );
    let grants: Vec<&String> = sql.iter().filter(|s| s.contains(" ON FUNCTION ")).collect();
    assert!(
        grants
            .iter()
            .any(|s| s.starts_with("REVOKE ALL") && s.ends_with("FROM PUBLIC")),
        "{sql:?}"
    );
    let given: Vec<_> = grants.iter().filter(|s| s.starts_with("GRANT")).collect();
    assert_eq!(given.len(), 1, "{sql:?}");
    assert!(given[0].contains("TO \"zn_app\""), "{sql:?}");
    assert_eq!(signature(), "zn_num_key(numeric)");
}

#[test]
fn a_key_is_kept_by_a_function_and_a_before_row_trigger_of_its_column() {
    assert_eq!(trigger_body("'price__nk'", "'price'"), BODY_OF_PRICE);
    let op = DdlOp::NumberKey(key("plan_line__price__nk", "price", "price__nk").expect("a key"));
    let sql = op.statements();
    assert_eq!(
        sql[0],
        format!(
            "DO $zn$BEGIN EXECUTE 'CREATE OR REPLACE FUNCTION \"plan_line__price__nk\"()\n RETURNS trigger\n \
             LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp\nAS ' \
             || pg_catalog.quote_literal({BODY_OF_PRICE}); END$zn$"
        )
    );
    assert!(
        sql.contains(&"REVOKE ALL ON FUNCTION \"plan_line__price__nk\"() FROM PUBLIC".to_owned()),
        "{sql:?}"
    );
    assert!(!sql.iter().any(|s| s.starts_with("GRANT")), "{sql:?}");
    assert_eq!(
        sql.last().map(String::as_str),
        Some(
            "CREATE OR REPLACE TRIGGER \"plan_line__price__nk\" BEFORE INSERT OR UPDATE OF \"price\" ON \
             \"plan_line\" FOR EACH ROW EXECUTE FUNCTION \"plan_line__price__nk\"()"
        )
    );
    assert_eq!(op.lock(), Lock::ShareRowExclusive);
    assert!(op.in_transaction());
}

#[test]
fn a_key_the_start_would_not_read_is_refused() {
    for (column, name, why) in [
        ("price", "price_key", "__nk at its end"),
        ("price", "price__nk2", "__nk at its end"),
        ("price__nk", "price__nk", "another column than the number"),
    ] {
        let e = key("plan_line__price__nk", column, name).expect_err("refused");
        assert_eq!(e.code(), "ZN-S391");
        assert!(e.to_string().contains(why), "{e}");
    }
    let made = key("k", "price", "price__nk").expect("a key");
    assert_eq!(
        (
            made.table(),
            made.column(),
            made.key(),
            made.function().name()
        ),
        (&id("plan_line"), &id("price"), &id("price__nk"), &id("k"))
    );
}

#[test]
fn the_start_compares_with_the_text_the_function_is_made_from() {
    let sql = reviewed("g");
    assert!(
        sql.contains(&format!(
            "nf.prosrc = {}",
            trigger_body("nk.attname::text", "nv.attname::text")
        )),
        "{sql}"
    );
    assert!(!sql.contains('$'), "it binds nothing: {sql}");
    for part in [
        "g.tgtype = 23",
        "g.tgenabled = 'O'",
        "g.tgnargs = 0",
        "g.tgqual IS NULL",
        "array_length(g.tgattr, 1) = 1",
        "nf.pronamespace IN (SELECT oid FROM fs)",
        "NOT nf.prosecdef",
        "nf.proconfig = ARRAY['search_path=pg_catalog, pg_temp']",
        "right(nk.attname::text, 4) = '__nk'",
        "nk.atttypid = 'bytea'::regtype",
    ] {
        assert!(sql.contains(part), "{part}: {sql}");
    }
}
