//! The money functions as built: their shapes, their tables tied to [`MAX_DECIMALS`], the
//! migration that creates them, the decimals expression and the states' codes.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::control::functions;

fn app() -> AppRole {
    AppRole::new(Ident::new("zn_app").unwrap()).unwrap()
}

#[test]
fn the_tables_are_the_exact_powers_up_to_max_decimals() {
    let d = usize::from(MAX_DECIMALS);
    let pow: Vec<String> = (0..=d).map(|i| format!("1{}", "0".repeat(i))).collect();
    let unit: Vec<String> = (0..=d)
        .map(|i| match i {
            0 => "1".to_owned(),
            _ => format!("0.{}1", "0".repeat(i - 1)),
        })
        .collect();
    assert_eq!(POW10_BODY, table_body(&pow));
    assert_eq!(UNIT10_BODY, table_body(&unit));
    // Every power fits a signed 64-bit integer (decisions 7.20 part 2).
    assert!(10_i64.checked_pow(u32::from(MAX_DECIMALS)).is_some());
    for body in [DECIMALS_BODY, POW10_BODY, UNIT10_BODY] {
        assert!(
            body.contains(&format!("BETWEEN 0 AND {MAX_DECIMALS}")),
            "{body}"
        );
    }
    assert!(FIT_BODY.contains(&format!("d > {MAX_DECIMALS}")));
}

#[test]
fn the_migration_creates_six_invokers_the_raise_helper_first() {
    let lists = framework_migrations(&app()).unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].id, "sql-0018-money");
    let names: Vec<String> = lists[0]
        .ops
        .iter()
        .map(|op| match op {
            DdlOp::Function(f) => f.name().as_str().to_owned(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        [
            "zn_raise_numeric",
            "zn_money_d",
            "zn_pow10",
            "zn_unit10",
            "zn_money_fit",
            "zn_money_mixed"
        ]
    );
    let built: Vec<String> = lists[0]
        .ops
        .iter()
        .map(|op| match op {
            DdlOp::Function(f) => f.signature(),
            other => panic!("{other:?}"),
        })
        .collect();
    let quoted: Vec<String> = signatures()
        .map(|s| {
            let (name, rest) = s.split_once('(').unwrap();
            format!("\"{name}\"({rest}")
        })
        .collect();
    assert_eq!(built, quoted);
    // The application role's own set names each of them.
    let own = functions(crate::append_only::Holder::App);
    for s in super::signatures() {
        assert!(own.contains(&s), "{s} in {own:?}");
    }
}

#[test]
fn the_inline_three_have_no_set_clause_and_the_others_keep_the_fixed_path() {
    let lists = framework_migrations(&app()).unwrap();
    for (i, op) in lists[0].ops.iter().enumerate() {
        let sql = op.unit();
        let inline = (1..=3).contains(&i);
        assert!(
            sql.contains("IMMUTABLE PARALLEL SAFE SECURITY INVOKER"),
            "{sql}"
        );
        assert_eq!(sql.contains("SET search_path"), !inline, "{sql}");
        assert_eq!(
            sql.contains("\nRETURN CASE WHEN d BETWEEN 0 AND 18"),
            inline,
            "{sql}"
        );
        assert_eq!(sql.contains("LANGUAGE plpgsql"), !inline, "{sql}");
        let DdlOp::Function(f) = op else {
            panic!("a function");
        };
        let signature = f.signature();
        assert!(
            sql.contains(&format!("REVOKE ALL ON FUNCTION {signature} FROM PUBLIC")),
            "{sql}"
        );
        assert!(
            sql.contains(&format!(
                "GRANT EXECUTE ON FUNCTION {signature} TO \"zn_app\""
            )),
            "{sql}"
        );
        assert!(!sql.contains("TO PUBLIC"), "{sql}");
    }
}

#[test]
fn each_state_has_its_code_and_others_are_not_ours() {
    for (state, sqlstate, code) in [
        (MoneyState::Fit, "ZNM01", "ZN-S361"),
        (MoneyState::Mixed, "ZNM02", "ZN-S362"),
        (MoneyState::Decimals, "ZNM03", "ZN-S363"),
        (MoneyState::NoCurrency, "ZNM04", "ZN-S365"),
    ] {
        assert_eq!(MoneyState::from_sqlstate(sqlstate), Some(state));
        assert_eq!(state.sqlstate(), sqlstate);
        assert_eq!(state.code(), code);
        let e = crate::DbError::Money {
            state,
            at: Some(3),
            row: Some(9),
        };
        assert_eq!(e.code(), code);
        assert_eq!(e.sqlstate(), Some(sqlstate));
        assert_eq!(
            e.to_string(),
            format!("{code}: {} (at 3) (record 9)", state.describe())
        );
        let bare = crate::DbError::Money {
            state,
            at: None,
            row: None,
        };
        assert_eq!(bare.to_string(), format!("{code}: {}", state.describe()));
    }
    for other in ["ZNM00", "ZNM05", "ZNV01", "22003", ""] {
        assert_eq!(MoneyState::from_sqlstate(other), None, "{other}");
    }
}

#[test]
fn the_decimals_expression_reads_the_currency_row_by_its_key_and_tenant() {
    let table = CurrencyTable {
        table: Ident::new("base_currency").unwrap(),
        decimals: Ident::new("decimals").unwrap(),
    };
    let mut w = Writer::new(5);
    decimals(&mut w, &table, Some("\"t0\""), |w| {
        w.push("\"t0\".\"currency\"");
        Ok(())
    })
    .unwrap();
    decimals(&mut w, &table, None, |w| {
        w.push("\"zn$rows\".\"currency\"");
        Ok(())
    })
    .unwrap();
    let s = w.finish().unwrap();
    assert_eq!(
        s.sql,
        "(SELECT \"zn$c1\".\"decimals\"::int8 FROM \"base_currency\" AS \"zn$c1\" WHERE \
         \"zn$c1\".\"tenant_id\" = $1::int8 AND \"zn$c1\".\"tenant_id\" = \"t0\".\"tenant_id\" AND \
         \"zn$c1\".\"id\" = \"t0\".\"currency\")(SELECT \"zn$c2\".\"decimals\"::int8 FROM \
         \"base_currency\" AS \"zn$c2\" WHERE \"zn$c2\".\"tenant_id\" = $1::int8 AND \
         \"zn$c2\".\"id\" = \"zn$rows\".\"currency\")"
    );
    // A writer error stops it.
    let mut w = Writer::new(5);
    let refused = decimals(&mut w, &table, None, |_| Err(RenderError::NoDecimals));
    assert_eq!(refused, Err(RenderError::NoDecimals));
}
