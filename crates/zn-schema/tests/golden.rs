//! Golden plans: for each fixture the expand script, the contract script and the catalog changes are
//! compared with committed files (`<name>.expand.sql`, `<name>.contract.sql`, `<name>.catalog.txt`).
//! Run with `ZN_BLESS=1` to rewrite them after an intended change, then review the diff.

#![cfg(test)]

mod common;

use std::fmt::Write as _;

use zn_schema::{Phase, Plan};

use common::{fixture, fixtures_dir, upgrade_retired};

/// Catalog changes and warnings, one per line.
fn catalog(plan: &Plan) -> String {
    let mut out = String::new();
    for change in &plan.catalog {
        // Writing to a String cannot fail.
        let _ = writeln!(out, "{change:?}");
    }
    for warning in &plan.warnings {
        let _ = writeln!(
            out,
            "warning {} {}: {}",
            warning.code, warning.pointer, warning.message
        );
    }
    out
}

fn compare(file: &str, actual: &str) {
    let path = fixtures_dir().join(file);
    if std::env::var_os("ZN_BLESS").is_some() {
        std::fs::write(&path, actual).expect("golden file is writable");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        expected == actual,
        "{} differs from the plan; rerun with ZN_BLESS=1 and review the diff\n--- actual ---\n{actual}",
        path.display()
    );
}

fn compare_all(name: &str, plan: &Plan) {
    compare(&format!("{name}.expand.sql"), &plan.script(Phase::Expand));
    compare(
        &format!("{name}.contract.sql"),
        &plan.script(Phase::Contract),
    );
    compare(&format!("{name}.catalog.txt"), &catalog(plan));
}

#[test]
fn every_kind_fresh_install() {
    let plan = common::fresh(&fixture("every_kind"));
    assert_eq!(
        plan.script(Phase::Contract),
        "SET lock_timeout = '2000ms';\n",
        "a fresh install has nothing to contract"
    );
    compare_all("every_kind", &plan);
}

#[test]
fn every_kind_upgrade() {
    let plan = common::upgrade(
        &fixture("every_kind"),
        &fixture("upgrade"),
        &upgrade_retired(),
    )
    .expect("upgrade plans");
    compare_all("upgrade", &plan);
}

/// The goldens may only come from manifests `zn check` accepts.
#[test]
fn fixtures_pass_zn_check() {
    for name in ["every_kind", "upgrade"] {
        let errors: Vec<_> = zn_engine::check::check(&fixture(name))
            .into_iter()
            .filter(|f| f.severity == zn_engine::check::Severity::Error)
            .collect();
        assert!(errors.is_empty(), "{name}: {errors:#?}");
    }
}
