//! `zn check` over the first-party modules in `modules/` (docs/structure.md section 6 rule 10). Every
//! module folder ships its compiled `dist/manifest.json` (CI rebuilds them with `zn-build --frozen`
//! and refuses a diff); this test reads them in dependency order, proves the engine writes each back
//! unchanged, runs the real `zn check` over all of them as one installation, and checks that every
//! logic bundle a manifest names is there. Errors fail; warnings are printed. When the `zn` CLI has
//! `zn check`, CI may call it instead. It also pins the access module `base` compiles to (who may
//! write the principal model, decisions 7.1), so a loosened grant or rule fails here.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

mod common;

use serde_json::Value;
use zn_engine::check::{Severity, check};
use zn_engine::manifest::{LOGIC_FILE, Manifest};
use zn_engine::physical::Catalog;
use zn_engine::registry::{Operation, Registry, Storage};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (build the module: pnpm build:modules)",
            path.display()
        )
    });
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every module folder under `modules/` (a folder holding `module.ts`), by name, with its manifest.
fn modules() -> BTreeMap<String, (Value, Manifest)> {
    let dir = repo().join("modules");
    let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    let mut found = BTreeMap::new();
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("{e}"));
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // Hidden folders are never modules: `.gen` holds the typed registry `zn-types` writes.
        if name.starts_with('.') {
            continue;
        }
        assert!(
            path.join("module.ts").is_file(),
            "modules/{name} has no module.ts: every folder in modules/ is a module"
        );
        let json = read_json(&path.join("dist/manifest.json"));
        let manifest: Manifest = serde_json::from_value(json.clone())
            .unwrap_or_else(|e| panic!("modules/{name}: the engine rejects the manifest: {e}"));
        assert_eq!(
            manifest.module.name, name,
            "modules/{name} builds a module of another name"
        );
        found.insert(name, (json, manifest));
    }
    found
}

/// The manifests with every module after the modules it depends on (ties by name). Panics on a
/// dependency outside `modules/` or a cycle.
fn in_dependency_order(modules: &BTreeMap<String, (Value, Manifest)>) -> Vec<Manifest> {
    let mut ordered: Vec<Manifest> = Vec::new();
    while ordered.len() < modules.len() {
        let ready = modules.iter().find(|(name, (_, manifest))| {
            !ordered.iter().any(|done| &done.module.name == *name)
                && manifest
                    .module
                    .depends
                    .iter()
                    .all(|dep| ordered.iter().any(|done| &done.module.name == dep))
        });
        let Some((_, (_, manifest))) = ready else {
            let left: Vec<&String> = modules
                .keys()
                .filter(|name| !ordered.iter().any(|done| &done.module.name == *name))
                .collect();
            for name in &left {
                for dep in &modules[name.as_str()].1.module.depends {
                    assert!(
                        modules.contains_key(dep),
                        "modules/{name} depends on {dep}, which is not in modules/"
                    );
                }
            }
            panic!("the dependencies of {left:?} form a cycle");
        };
        ordered.push(manifest.clone());
    }
    ordered
}

#[test]
fn modules_pass_check() {
    let modules = modules();
    assert!(
        modules.contains_key("base"),
        "modules/base is missing: every module depends on it"
    );
    for (name, (json, manifest)) in &modules {
        let back = serde_json::to_value(manifest).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            &back, json,
            "modules/{name}: the engine writes the manifest back differently"
        );
        assert!(
            manifest.module.disabled.is_empty(),
            "modules/{name} is a dev build (module.ts disables {:?}); never commit one",
            manifest.module.disabled
        );
    }
    let findings = check(&in_dependency_order(&modules));
    for finding in findings.iter().filter(|f| f.severity == Severity::Warning) {
        eprintln!(
            "warning {} {}{}: {}",
            finding.code, finding.module, finding.pointer, finding.message
        );
    }
    let errors: Vec<_> = findings.iter().filter(|f| f.is_error()).collect();
    assert!(errors.is_empty(), "zn check rejects modules/: {errors:#?}");
}

/// Every manifest that names a logic bundle ships it beside the manifest, with every source file the
/// bundle was built from (an inlined SDK library lives in `packages/sdk/src`).
#[test]
fn module_logic_bundles_exist() {
    for (name, (_, manifest)) in modules() {
        let Some(logic) = manifest.logic else {
            continue;
        };
        let dir = repo().join("modules").join(&name);
        assert_eq!(logic.file, LOGIC_FILE, "modules/{name}");
        let text = fs::read_to_string(dir.join(&logic.file))
            .unwrap_or_else(|e| panic!("modules/{name}/{}: {e}", logic.file));
        for export in &logic.exports {
            assert!(
                text.contains(&format!("export function {export}(")),
                "modules/{name}: {export} is not declared in {}",
                logic.file
            );
        }
        for file in &logic.files {
            let source = match file.path.strip_prefix("@znova/sdk/") {
                Some(library) => repo()
                    .join("packages/sdk/src")
                    .join(format!("{library}.ts")),
                None => dir.join(&file.path),
            };
            assert!(source.is_file(), "modules/{name}: {} is missing", file.path);
        }
    }
}

// ── Access of module base: what decisions 7.1 asks of the module that declares the principal ──

fn base_registry() -> Registry {
    let base = modules()
        .remove("base")
        .unwrap_or_else(|| panic!("modules/base is missing"))
        .1;
    Registry::load(&[base], &Catalog::default()).unwrap_or_else(|f| panic!("{f:#?}"))
}

fn rows(reg: &Registry, roles: &[&str], model: &str, op: Operation) -> String {
    common::scoped(reg, roles, model, op, None).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Rows per (model, role, operation) for a caller with user id 7 in companies 3 and 4: a plain user
/// writes nothing the principal reads rights from (users, roles, companies) nor the reference data,
/// reads the companies they belong to, the colleagues sharing one and their own user record, and
/// owns only their own preferences; an administrator writes users, companies and reference data, renames roles but never
/// creates or deletes one, and has no reach into other users' preferences.
#[test]
fn base_access_matches_decisions() {
    const COLLEAGUES: &str = concat!(
        "(EXISTS(base_user__companies t1 ON t1.source = t0.id WHERE t1.target IN [3, 4]) ",
        "OR t0.id = 7)"
    );
    const OWN: &str = "t0.user = 7";
    let reference = [
        "base:currency",
        "base:country",
        "base:language",
        "base:unit",
        "base:unit_category",
    ];
    let mut expected: Vec<(&str, &str, [&str; 4])> = vec![
        (
            "base:user",
            "base:user",
            [COLLEAGUES, "DENY", "DENY", "DENY"],
        ),
        ("base:user", "base:admin", ["TRUE", "TRUE", "TRUE", "TRUE"]),
        ("base:role", "base:user", ["TRUE", "DENY", "DENY", "DENY"]),
        ("base:role", "base:admin", ["TRUE", "DENY", "TRUE", "DENY"]),
        (
            "base:company",
            "base:user",
            ["t0.id IN [3, 4]", "DENY", "DENY", "DENY"],
        ),
        (
            "base:company",
            "base:admin",
            ["TRUE", "TRUE", "TRUE", "TRUE"],
        ),
        ("base:user_preference", "base:user", [OWN, OWN, OWN, OWN]),
        ("base:user_preference", "base:admin", [OWN, OWN, OWN, OWN]),
    ];
    for model in reference {
        expected.push((model, "base:user", ["TRUE", "DENY", "DENY", "DENY"]));
        expected.push((model, "base:admin", ["TRUE", "TRUE", "TRUE", "TRUE"]));
    }
    let reg = base_registry();
    let ops = [
        Operation::Read,
        Operation::Create,
        Operation::Update,
        Operation::Delete,
    ];
    for (model, role, want) in expected {
        let got: Vec<String> = ops
            .iter()
            .map(|op| rows(&reg, &[role], model, *op))
            .collect();
        assert_eq!(
            got, want,
            "{model} for {role} (read, create, update, delete)"
        );
    }
}

/// Above the inline bound (`Ctx::with_inline_companies`), `$ctx companies` reads the caller's own
/// company links instead of a bound array: base's company and colleague rules, and a caller's
/// `not_in`, compile to a membership `EXISTS` on `base_user__companies` with `source = $ctx user`,
/// and a run as a role (no user, every company) tests the company table itself. No cap on a user's
/// companies (decisions 7.1).
#[test]
fn many_companies_compile_to_a_membership_exists() {
    use zn_engine::compile::{Access, Compiler, Ctx};
    let reg = base_registry();
    let linked = common::ctx().with_inline_companies(1);
    assert!(linked.companies_linked() && !common::ctx().companies_linked());
    let rows = |ctx: &Ctx, roles: &[&str], model: &str, filter: Option<&Value>| {
        let set = reg.role_set(roles.iter().copied());
        match Compiler::new(&reg, ctx).scope_json(
            common::handle(&reg, model),
            &set,
            Operation::Read,
            filter,
        ) {
            Ok(Access::Allow(scope)) => common::show(&scope.rows),
            other => panic!("{model}: {other:?}"),
        }
    };
    assert_eq!(
        rows(&linked, &["base:user"], "base:company", None),
        "EXISTS(base_user__companies t1 ON t1.target = t0.id WHERE t1.source = 7)"
    );
    assert_eq!(
        rows(&linked, &["base:user"], "base:user", None),
        "(EXISTS(base_user__companies t1 ON t1.source = t0.id WHERE \
         EXISTS(base_user__companies t2 ON t2.target = t1.target WHERE t2.source = 7)) \
         OR t0.id = 7)"
    );
    let outside = serde_json::json!(["id", "not_in", {"$ctx": "companies"}]);
    assert_eq!(
        rows(&linked, &["base:admin"], "base:company", Some(&outside)),
        "(NOT EXISTS(base_user__companies t1 ON t1.target = t0.id WHERE t1.source = 7) \
         OR t0.id IS NULL)"
    );
    let role = common::role_ctx().with_inline_companies(0);
    assert!(!role.companies_linked());
    assert_eq!(
        rows(&role, &["base:user"], "base:company", None),
        EVERY_COMPANY
    );
}

/// The inline bound is inclusive: a caller with exactly `with_inline_companies(n)` companies binds
/// them as one array, one more company than the bound reads the links (`EXISTS`); a run as a role
/// binds no array on either side of the bound.
#[test]
fn the_inline_bound_holds_its_own_count_as_an_array() {
    use zn_engine::compile::{Access, Compiler, Ctx};
    let reg = base_registry();
    let rows = |ctx: &Ctx| {
        let set = reg.role_set(["base:user"]);
        match Compiler::new(&reg, ctx).scope_json(
            common::handle(&reg, "base:company"),
            &set,
            Operation::Read,
            None,
        ) {
            Ok(Access::Allow(scope)) => common::show(&scope.rows),
            other => panic!("base:company: {other:?}"),
        }
    };
    // `common::ctx()` holds two companies (3 and 4).
    let at = common::ctx().with_inline_companies(2);
    let above = common::ctx().with_inline_companies(1);
    assert!(!at.companies_linked() && above.companies_linked());
    assert_eq!(rows(&at), "t0.id IN [3, 4]");
    assert_eq!(
        rows(&above),
        "EXISTS(base_user__companies t1 ON t1.target = t0.id WHERE t1.source = 7)"
    );
    for n in [1, 2] {
        let role = common::role_ctx().with_inline_companies(n);
        assert!(!role.companies_linked());
        assert_eq!(rows(&role), EVERY_COMPANY);
    }
}

/// A user reads their own user record whatever companies it shares (SDK-12, rule `themselves`), and
/// that grant is the caller's own id, never a constant: user 8 in the same companies reads id 8 and
/// not id 7, and every other user record still needs a shared company. A run as a role has no user,
/// so the rule grants it nothing (decisions 4 "Filters": `$ctx user` fails closed), and it shares
/// every company, so it reads every user linked to one.
#[test]
fn a_user_reads_their_own_record_and_no_other_without_a_shared_company() {
    use zn_engine::compile::{Access, Compiler, Ctx};
    const SHARED: &str =
        "EXISTS(base_user__companies t1 ON t1.source = t0.id WHERE t1.target IN [3, 4])";
    let reg = base_registry();
    let read = |ctx: &Ctx| {
        let set = reg.role_set(["base:user"]);
        match Compiler::new(&reg, ctx).scope_json(
            common::handle(&reg, "base:user"),
            &set,
            Operation::Read,
            None,
        ) {
            Ok(Access::Allow(scope)) => common::show(&scope.rows),
            other => panic!("base:user: {other:?}"),
        }
    };
    assert_eq!(
        read(&common::user_ctx(7)),
        format!("({SHARED} OR t0.id = 7)")
    );
    assert_eq!(
        read(&common::user_ctx(8)),
        format!("({SHARED} OR t0.id = 8)")
    );
    assert_eq!(
        read(&common::role_ctx()),
        "EXISTS(base_user__companies t1 ON t1.source = t0.id WHERE t1.target IS NOT NULL)",
        "a role run has no own record and reads every user linked to a company"
    );
}

// ── A run as a role in every company (decisions 2.3 "Role runs in every company") ──

/// `$ctx companies` of a run as a role on the company model's own id: the company row exists.
const EVERY_COMPANY: &str = "t0.id IS NOT NULL";

/// Whether `cond` binds a list anywhere (an `IN` array).
fn binds_a_list(cond: &zn_sql::query::Cond) -> bool {
    use zn_sql::query::Cond;
    match cond {
        Cond::In { .. } => true,
        Cond::And(parts) | Cond::Or(parts) => parts.iter().any(binds_a_list),
        Cond::Not(inner) => binds_a_list(inner),
        Cond::Exists(e) => binds_a_list(&e.filter),
        _ => false,
    }
}

/// A run as a role works in every company of its tenant without a list (no array, the same text at
/// any number of companies), through base's own rules and a caller's filter alike: a column holding
/// company ids by construction (the company's own id, a reference to it, its link targets) is a
/// company when it holds a value, and any other int column is probed against the company table.
/// `$ctx company` fails closed under every operator and polarity, as `$ctx user` does: no current
/// company to stand in.
#[test]
fn a_role_run_tests_every_company_against_the_company_table() {
    use zn_engine::compile::{Access, CompanyScope, Compiler};
    use zn_engine::filter::Filter;
    let reg = base_registry();
    let role = common::role_ctx();
    assert_eq!(
        (role.companies(), role.company(), role.companies_linked()),
        (CompanyScope::Every, None, false)
    );
    let scope = |roles: &[&str], model: &str, filter: Option<&Value>| {
        let set = reg.role_set(roles.iter().copied());
        match Compiler::new(&reg, &role).scope_json(
            common::handle(&reg, model),
            &set,
            Operation::Read,
            filter,
        ) {
            Ok(Access::Allow(scope)) => scope.rows,
            other => panic!("{model}: {other:?}"),
        }
    };
    let company = scope(&["base:user"], "base:company", None);
    assert!(!binds_a_list(&company), "{company:?}");
    assert_eq!(common::show(&company), EVERY_COMPANY);
    let outside = serde_json::json!(["id", "not_in", {"$ctx": "companies"}]);
    let out = scope(&["base:admin"], "base:company", Some(&outside));
    assert!(!binds_a_list(&out), "{out:?}");
    assert_eq!(common::show(&out), "t0.id IS NULL");
    // A reference to a company (the user's current one) and the targets of a link to companies.
    let current = serde_json::json!(["company", "in", {"$ctx": "companies"}]);
    assert_eq!(
        common::show(&scope(&["base:admin"], "base:user", Some(&current))),
        "t0.company IS NOT NULL"
    );
    let elsewhere = serde_json::json!(["companies", "not_in", {"$ctx": "companies"}]);
    assert_eq!(
        common::show(&scope(&["base:admin"], "base:user", Some(&elsewhere))),
        "NOT EXISTS(base_user__companies t1 ON t1.source = t0.id WHERE t1.target IS NOT NULL)"
    );
    // Any other int column: an `EXISTS` on the company table, two-valued under `not_in`.
    let by = |op: &str| serde_json::json!(["created_by", op, {"$ctx": "companies"}]);
    let probed = scope(&["base:admin"], "base:user", Some(&by("in")));
    assert!(!binds_a_list(&probed), "{probed:?}");
    assert_eq!(
        common::show(&probed),
        "EXISTS(base_company t1 ON t1.id = t0.created_by WHERE TRUE)"
    );
    assert_eq!(
        common::show(&scope(&["base:admin"], "base:user", Some(&by("not_in")))),
        "(NOT EXISTS(base_company t1 ON t1.id = t0.created_by WHERE TRUE) OR t0.created_by IS NULL)"
    );
    // `$ctx company`: nothing to bind, so nothing matches, `!=`, lists and `not` included.
    let id = |op: &str| serde_json::json!(["id", op, {"$ctx": "company"}]);
    let listed = |op: &str| serde_json::json!(["id", op, [{"$ctx": "company"}]]);
    for leaf in [id("="), id("!="), listed("in"), listed("not_in")] {
        for filter in [
            leaf.clone(),
            serde_json::json!({ "not": leaf }),
            serde_json::json!({ "not": { "not": leaf } }),
        ] {
            assert_eq!(
                common::show(&scope(&["base:admin"], "base:company", Some(&filter))),
                "FALSE",
                "{filter}"
            );
        }
    }
    // Where a match refuses (`immutable_when`), the same condition refuses the role run.
    let parse = |v: &Value| Filter::from_json(v).unwrap_or_else(|e| panic!("{v}: {e}"));
    let model = common::handle(&reg, "base:user");
    let locked = Compiler::new(&reg, &role)
        .denying_filter(
            model,
            &parse(&serde_json::json!(["company", "!=", {"$ctx": "company"}])),
            "base",
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(common::show(&locked), "TRUE");
}

// ── The principal's links are written only through the principal model | decisions 7.9 ──

/// The account gate (decisions 7.9 "Account administration") guards a user's roles and companies
/// through writes to the principal model. That holds only while no other field shares their link
/// tables; this fails the day one does, across every module shipped, so the gate is extended first.
#[test]
fn only_the_principal_model_writes_the_principals_link_tables() {
    let reg = Registry::load(&in_dependency_order(&modules()), &Catalog::default())
        .unwrap_or_else(|f| panic!("{f:#?}"));
    let principal = reg.principal().unwrap_or_else(|| panic!("no principal"));
    let user = reg
        .get(principal.model)
        .unwrap_or_else(|| panic!("no principal model"));
    let guarded: Vec<_> = [&principal.roles, &principal.companies]
        .into_iter()
        .map(|name| match user.field(name).map(|f| &f.storage) {
            Some(Storage::Link(table)) => table.clone(),
            other => panic!("{name} is not a link field: {other:?}"),
        })
        .collect();
    let mut seen = BTreeMap::new();
    for model in reg.models() {
        for field in model.fields() {
            let Storage::Link(table) = &field.storage else {
                continue;
            };
            let at = format!("{}.{}", model.id, field.name);
            if let Some(first) = seen.insert(table.clone(), at.clone()) {
                panic!("{first} and {at} share the link table {table}");
            }
            if guarded.contains(table) {
                assert_eq!(
                    model.handle(),
                    principal.model,
                    "{at} writes a principal link table"
                );
            }
        }
    }
}

// ── What base declares for money and languages (docs/decisions.md 7.20 parts 2 and 8) ──

/// Base holds the currency model and says where a user's language is read: dropping either
/// declaration fails here, not first in a module that needs it.
#[test]
fn base_declares_the_currency_and_the_users_language() {
    let reg = base_registry();
    let currency = reg
        .currency()
        .unwrap_or_else(|| panic!("base declares no currency capability"));
    assert_eq!(
        reg.get(currency.model).map(|m| m.id.as_str()),
        Some("base:currency")
    );
    assert_eq!(
        (
            currency.code.as_str(),
            currency.decimals.as_str(),
            currency.symbol.as_deref()
        ),
        ("code", "decimals", Some("symbol"))
    );
    let language = reg
        .principal()
        .and_then(|p| p.language.as_ref())
        .unwrap_or_else(|| panic!("base declares no language for the principal"));
    assert_eq!(
        (
            reg.get(language.model).map(|m| m.id.as_str()),
            language.user.as_str(),
            language.path.as_str()
        ),
        (Some("base:user_preference"), "user", "language.code")
    );
}
