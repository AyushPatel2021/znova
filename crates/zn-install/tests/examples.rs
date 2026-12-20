//! The SDK's built examples (`spec/examples`) load from a module path and their logic bundles pass the
//! install checks: the hash, a trial load in QuickJS-ng and the exports, with the hardener and then the
//! decimal library the build inlines first (`logic.files` starts with `@znova/sdk/harden`, then
//! `@znova/sdk/decimal`).

use std::path::PathBuf;

#[test]
fn the_spec_examples_pass_the_bundle_checks() -> Result<(), Box<dyn std::error::Error>> {
    let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/examples");
    let modules = zn_install::load_path(&[examples])?;
    let names: Vec<&str> = modules.iter().map(zn_install::Module::name).collect();
    assert_eq!(
        names,
        ["base", "contacts", "invoicing", "sales", "sales_invoicing"]
    );
    let mut checked = Vec::new();
    for module in &modules {
        if let Some(bundle) = zn_install::bundle::check(module)? {
            checked.push(bundle.module);
        }
    }
    assert_eq!(checked, ["sales"]);
    let sales = modules
        .iter()
        .find(|m| m.name() == "sales")
        .ok_or("sales")?;
    let first: Vec<&str> = sales.manifest.logic.as_ref().map_or_else(Vec::new, |l| {
        l.files.iter().take(2).map(|f| f.path.as_str()).collect()
    });
    assert_eq!(first, ["@znova/sdk/harden", "@znova/sdk/decimal"]);
    Ok(())
}
