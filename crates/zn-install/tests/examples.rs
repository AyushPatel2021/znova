//! The SDK's built examples (`spec/examples`) load from a module path and their logic bundles pass the
//! install checks: the hash, a trial load in QuickJS-ng and the exports, with the decimal library the
//! build inlines first (`logic.files` starts with `@znova/sdk/decimal`).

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
    let first = sales
        .manifest
        .logic
        .as_ref()
        .and_then(|l| l.files.first())
        .map(|f| f.path.as_str());
    assert_eq!(first, Some("@znova/sdk/decimal"));
    Ok(())
}
