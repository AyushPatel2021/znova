use super::*;
use crate::tests::{Scratch, zn};

#[test]
fn names_labels_and_types() {
    for good in ["a", "sales", "order_line", "country_be", "x1_y2"] {
        assert!(is_snake(good), "{good}");
    }
    for bad in ["", "A", "1a", "_a", "a_", "a__b", "a-b", "a b", "aB", "é"] {
        assert!(!is_snake(bad), "{bad}");
    }
    assert_eq!(label("sales_order"), "Sales order");
    assert_eq!(label(""), "");
    assert_eq!(pascal("sales_order_line"), "SalesOrderLine");
    assert_eq!(pascal("x"), "X");
}

#[test]
fn new_module_writes_module_ts_and_models() -> Result<(), CliError> {
    let s = Scratch::new("newmod");
    let (status, out, err) = zn(
        &["new", "module", "crm", "--depends", "base, contacts"],
        s.path(),
        &[],
    );
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, "wrote crm/module.ts\nwrote crm/models\n");
    let text = std::fs::read_to_string(s.path().join("crm/module.ts"))?;
    assert!(text.contains("name: \"crm\","), "{text}");
    assert!(
        text.contains("depends: [\"base\", \"contacts\"],"),
        "{text}"
    );
    assert!(text.contains("label: \"Crm\","), "{text}");
    assert!(s.path().join("crm/models").is_dir());
    let (status, _, err) = zn(&["new", "module", "crm"], s.path(), &[]);
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C706") && err.contains("exists already"),
        "{err}"
    );
    let plain = new_module(s.path(), "plain", &[])?;
    let text = std::fs::read_to_string(&plain[0])?;
    assert!(!text.contains("depends"), "{text}");
    Ok(())
}

#[test]
fn new_module_refuses_bad_names() {
    let s = Scratch::new("badmod");
    for (args, expected) in [
        (
            &["new", "module", "Bad"][..],
            "ZN-C706: module name \"Bad\"",
        ),
        (
            &["new", "module", "zn"],
            "ZN-C706: the module name \"zn\" is reserved",
        ),
        (
            &["new", "module", "zn_tenant"],
            "ZN-C706: the module name \"zn_tenant\" is reserved",
        ),
        (
            &["new", "module", "pg"],
            "ZN-C706: the module name \"pg\" is reserved",
        ),
        (
            &["new", "module", "ok", "--depends", "a,B"],
            "ZN-C706: module name \"B\"",
        ),
        (&["new", "module"], "ZN-C701: zn new module needs a name"),
        (
            &["new", "module", "a", "b"],
            "ZN-C701: zn new module takes at most 1",
        ),
        (&["new"], "ZN-C701: zn new needs module or model"),
        (
            &["new", "view"],
            "ZN-C701: zn new \"view\": expected module or model",
        ),
    ] {
        let (status, _, err) = zn(args, s.path(), &[]);
        assert_ne!(status, 0, "{args:?}");
        assert!(err.starts_with(expected), "{args:?}: {err}");
    }
    assert!(!s.path().join("ok").exists());
}

#[test]
fn new_model_finds_the_module_folder() -> Result<(), CliError> {
    let s = Scratch::new("newmodel");
    new_module(s.path(), "crm", &[])?;
    // From the parent folder: ./crm.
    let (status, out, err) = zn(&["new", "model", "crm:lead_source"], s.path(), &[]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(
        out,
        "wrote crm/models/lead_source.ts\nwrote crm/tests/models/lead_source.test.ts\n"
    );
    let model = std::fs::read_to_string(s.path().join("crm/models/lead_source.ts"))?;
    assert!(
        model.contains("export const LeadSource = model(\"crm:lead_source\", {"),
        "{model}"
    );
    assert!(model.contains("\"crm:lead_source\""), "{model}");
    assert!(model.contains("label: \"Lead source\""), "{model}");
    let test = std::fs::read_to_string(s.path().join("crm/tests/models/lead_source.test.ts"))?;
    assert!(
        test.contains("import { test } from \"node:test\";"),
        "{test}"
    );
    assert!(test.contains("\"../../models/lead_source.ts\""), "{test}");
    assert!(!s.path().join("crm/models/lead_source.test.ts").exists());
    // From inside the module folder, and with --dir.
    let crm = s.path().join("crm");
    let (status, _, err) = zn(&["new", "model", "crm:lead"], &crm, &[]);
    assert_eq!((status, err.as_str()), (0, ""));
    let (status, _, err) = zn(
        &["new", "model", "crm:stage", "--dir", "crm"],
        s.path(),
        &[],
    );
    assert_eq!((status, err.as_str()), (0, ""));
    assert!(crm.join("models/stage.ts").is_file());
    Ok(())
}

#[test]
fn new_model_refusals_leave_nothing_behind() -> Result<(), CliError> {
    let s = Scratch::new("badmodel");
    new_module(s.path(), "crm", &[])?;
    let crm = s.path().join("crm");
    std::fs::create_dir_all(crm.join("tests/models"))?;
    std::fs::write(crm.join("tests/models/lead.test.ts"), "")?;
    let (status, _, err) = zn(&["new", "model", "crm:lead"], s.path(), &[]);
    assert_eq!(status, 1);
    assert!(
        err.contains("tests/models/lead.test.ts exists already"),
        "{err}"
    );
    assert!(!crm.join("models/lead.ts").exists());
    for (args, expected) in [
        (
            &["new", "model", "crm"][..],
            "ZN-C701: \"crm\" is not <module>:<entity>",
        ),
        (&["new", "model"], "ZN-C701: zn new model needs"),
        (
            &["new", "model", "crm:Lead"],
            "ZN-C706: entity name \"Lead\"",
        ),
        (
            &["new", "model", "other:lead"],
            "ZN-C706: no module other here",
        ),
        (&["new", "model", "x:lead", "--dir", "nowhere"], "ZN-C706: "),
    ] {
        let (status, _, err) = zn(args, s.path(), &[]);
        assert_ne!(status, 0, "{args:?}");
        assert!(err.starts_with(expected), "{args:?}: {err}");
    }
    Ok(())
}

#[test]
fn a_dangling_symlink_is_never_followed() -> Result<(), CliError> {
    let s = Scratch::new("symlink");
    let target = s.path().join("outside.ts");
    let link = s.path().join("models/item.ts");
    std::fs::create_dir_all(s.path().join("models"))?;
    std::os::unix::fs::symlink(&target, &link)?;
    let err = create(&link, "x").err().map(|e| e.code());
    assert_eq!(err, Some("ZN-C706"));
    assert!(!target.exists(), "the link's target was written");
    Ok(())
}

#[test]
fn io_errors_name_their_path() {
    let missing = Path::new("/nonexistent/zn-cli/x");
    let e = std::fs::read(missing)
        .err()
        .map(|e| CliError::io(missing, &e));
    let text = e.map_or_else(String::new, |e| e.to_string());
    assert!(
        text.starts_with("ZN-C710: /nonexistent/zn-cli/x: "),
        "{text}"
    );
}

/// Names beside the reserved `zn_` and `pg_` prefixes whose tables never reach them are free (`zn check`
/// agrees).
#[test]
fn new_module_takes_names_near_the_reserved_prefixes() -> Result<(), CliError> {
    let s = Scratch::new("nearzn");
    for name in ["znx", "z_n", "zn1", "pgx", "p_g"] {
        let written = new_module(s.path(), name, &[])?;
        assert!(!written.is_empty(), "{name}");
    }
    Ok(())
}
