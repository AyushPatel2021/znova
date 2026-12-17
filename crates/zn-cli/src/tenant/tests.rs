use std::path::PathBuf;

use serde_json::json;
use zn_engine::physical::Catalog;

use super::*;
use crate::tests::{Scratch, zn};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.to_owned()).collect()
}

fn request(args: &[&str]) -> Result<Request, CliError> {
    parse(&strings(args))
}

#[test]
fn create_arguments_are_parsed() {
    let r = request(&[
        " Example ",
        "--host",
        "Example.TEST",
        "--admin",
        "admin@example.test",
        "--admin-name",
        "Admin",
        "--company",
        "Example Ltd",
        "--company-values",
        r#"{"currency": 1}"#,
        "--role",
        "base:admin",
    ])
    .expect("parses");
    assert_eq!(r.name, "Example");
    assert_eq!(r.host, "example.test");
    assert_eq!(r.admin, "admin@example.test");
    assert_eq!(r.admin_name.as_deref(), Some("Admin"));
    assert_eq!(r.company.as_deref(), Some("Example Ltd"));
    assert_eq!(r.company_values.get("currency"), Some(&json!(1)));
    assert_eq!(r.role.as_deref(), Some("base:admin"));

    let r = request(&["x", "--host", "x.test", "--admin", "a"]).expect("parses");
    assert!(r.company_values.is_empty());
    assert!(r.admin_name.is_none() && r.company.is_none() && r.role.is_none());
}

#[test]
fn bad_create_arguments_are_refused() {
    let usage = |args: &[&str]| request(args).expect_err("refused").code();
    assert_eq!(usage(&["--host", "x.test", "--admin", "a"]), "ZN-C701");
    assert_eq!(
        usage(&["  ", "--host", "x.test", "--admin", "a"]),
        "ZN-C701"
    );
    assert_eq!(
        usage(&["x", "y", "--host", "x.test", "--admin", "a"]),
        "ZN-C701"
    );
    assert_eq!(usage(&["x", "--admin", "a"]), "ZN-C701");
    assert_eq!(usage(&["x", "--host", "x.test"]), "ZN-C701");
    assert_eq!(usage(&["x", "--host", "x.test", "--bogus", "1"]), "ZN-C701");
    for values in ["[1]", "not json", "1"] {
        assert_eq!(
            usage(&[
                "x",
                "--host",
                "x.test",
                "--admin",
                "a",
                "--company-values",
                values
            ]),
            "ZN-C701"
        );
    }
    for host in ["bad host", "x.test:8080", ""] {
        let err = request(&["x", "--host", host, "--admin", "a"]).expect_err("not a host");
        assert_eq!(err.code(), "ZN-C707", "{host}");
    }
}

#[test]
fn the_subcommand_is_required_and_known() {
    let dir = Scratch::new("tenant-sub");
    let (status, _, err) = zn(&["tenant"], dir.path(), &[]);
    assert_eq!(status, 2);
    assert!(
        err.contains("ZN-C701") && err.contains("create, token or release"),
        "{err}"
    );
    let (status, _, err) = zn(&["tenant", "remove"], dir.path(), &[]);
    assert_eq!(status, 2);
    assert!(err.contains("\"remove\""), "{err}");
}

fn base_registry() -> Registry {
    let modules = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let loaded = zn_install::load_path(&[modules]).expect("modules load");
    let manifests: Vec<_> = loaded.iter().map(|m| m.manifest.clone()).collect();
    Registry::load(&manifests, &Catalog::default()).expect("registry")
}

fn with(values: Value, role: Option<&str>) -> Request {
    let mut r = request(&["Example", "--host", "example.test", "--admin", "a"]).expect("parses");
    if let Value::Object(map) = values {
        r.company_values = map;
    }
    r.role = role.map(str::to_owned);
    r
}

#[test]
fn the_shape_resolves_from_the_principal_declaration() {
    let registry = base_registry();
    let s = shape(&registry, &with(json!({"currency": 1}), None)).expect("resolves");
    assert_eq!(s.user_model, "base:user");
    assert_eq!(s.login, "login");
    assert_eq!(s.user_display.as_deref(), Some("name"));
    assert_eq!(s.role, "base:admin");
    assert_eq!(s.role_model, "base:role");
    assert_eq!(s.company_model, "base:company");
    assert_eq!(s.company_display.as_deref(), Some("name"));
}

#[test]
fn a_shape_that_cannot_work_is_refused_before_anything_is_written() {
    let registry = base_registry();
    let err = shape(&registry, &with(json!({}), None)).expect_err("currency missing");
    assert_eq!(err.code(), "ZN-C708");
    let text = err.to_string();
    assert!(text.contains("currency (a reference)"), "{text}");
    assert!(text.contains("'{\"currency\": ...}'"), "{text}");

    let err = shape(
        &registry,
        &with(json!({"currency": 1}), Some("base:nobody")),
    )
    .expect_err("unknown role");
    assert!(err.to_string().contains("base:admin"), "{err}");

    let empty = Registry::load(&[], &Catalog::default()).expect("empty registry");
    let err = shape(&empty, &with(json!({}), None)).expect_err("no principal");
    assert!(err.to_string().contains("principal"), "{err}");
}

#[test]
fn a_role_that_may_not_create_is_refused() {
    let registry = base_registry();
    let set = registry.role_set(["base:user"]);
    assert!(
        registry
            .model("base:company")
            .is_some_and(|m| !m.allows(&set, Operation::Create)),
        "base:user may not create companies"
    );
    let err =
        shape(&registry, &with(json!({"currency": 1}), Some("base:user"))).expect_err("weak role");
    assert!(
        err.to_string()
            .contains("the role base:user may not create"),
        "{err}"
    );
}

#[test]
fn token_arguments_are_parsed_or_refused() {
    let t = parse_token(&strings(&[
        "Example.TEST",
        "--admin",
        "a",
        "--role",
        "base:admin",
        "--reset-password",
    ]))
    .expect("parses");
    assert_eq!(
        t,
        TokenRequest {
            host: "example.test".to_owned(),
            admin: "a".to_owned(),
            typed: "a".to_owned(),
            role: Some("base:admin".to_owned()),
            reset_password: true,
        }
    );
    let plain = parse_token(&strings(&["x.test", "--admin", "a"])).expect("parses");
    assert!(!plain.reset_password);
    let usage = |args: &[&str]| parse_token(&strings(args)).expect_err("refused").code();
    assert_eq!(usage(&["--admin", "a"]), "ZN-C701");
    assert_eq!(usage(&["x.test"]), "ZN-C701");
    assert_eq!(usage(&["x.test", "y.test", "--admin", "a"]), "ZN-C701");
    assert_eq!(usage(&["bad host", "--admin", "a"]), "ZN-C707");
}

fn created() -> Created {
    Created {
        tenant: TenantId(4),
        company: 1,
        user: 2,
        user_model: "base:user".to_owned(),
        role: "base:admin".to_owned(),
        token: "tok-secret".to_owned(),
    }
}

#[test]
fn the_token_never_shows_in_debug_output() {
    let text = format!("{:?}", created());
    assert!(!text.contains("tok-secret"), "{text}");
    assert!(text.contains("token: \"<redacted>\""), "{text}");
    assert!(text.contains("user: 2"), "{text}");
}

#[test]
fn the_report_prints_the_token_what_it_is_and_how_to_use_it() {
    let mut out = Vec::new();
    write_created(&mut out, "example.test", "a", &created()).expect("writes");
    let text = String::from_utf8(out).expect("utf-8");
    assert!(
        text.starts_with("company 1, user 2 (a) with role base:admin\n"),
        "{text}"
    );
    assert!(text.contains("\ntok-secret\n"), "{text}");
    assert!(
        text.contains("a full administrator session that ends when the password is set"),
        "{text}"
    );
    assert!(text.contains("60 minutes if unused"), "{text}");
    assert!(text.contains("(8 h idle, 7 days at most)"), "{text}");
    assert!(
        text.contains("curl https://example.test/api/v1/models/base:user/records/2/password"),
        "{text}"
    );
    assert!(text.contains("--data-binary @-"), "{text}");
}

#[test]
fn release_needs_a_host_and_a_reason() {
    let args = |a: &[&str]| a.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
    assert_eq!(
        parse_release(&args(&[
            "Example.Test.",
            "--reason",
            "fixed by the next release"
        ]))
        .ok(),
        Some(ReleaseRequest {
            host: "example.test".to_owned(),
            reason: "fixed by the next release".to_owned(),
        })
    );
    let code = |a: &[&str]| parse_release(&args(a)).err().map(|e| e.code());
    assert_eq!(code(&["example.test"]), Some("ZN-C701"), "no --reason");
    assert_eq!(code(&["--reason", "r"]), Some("ZN-C701"), "no host");
    assert_eq!(
        code(&["a.test", "b.test", "--reason", "r"]),
        Some("ZN-C701")
    );
    assert_eq!(code(&["bad host", "--reason", "r"]), Some("ZN-C707"));
}

#[test]
fn audit_texts_refuse_control_characters() {
    assert!(super::release::plain("operator ($USER)", "ops on host-1 (é, 運用)").is_ok());
    for bad in [
        "ops\nforged line",
        "ops\r",
        "ops\u{1b}[2J",
        "ops\t",
        "ops\u{7f}",
        "ops\u{85}",
        "ops\u{202e}gro.kcatta",
        "ops\u{2028}forged line",
        "ops\u{2029}",
        "o\u{200b}ps",
        "\u{feff}ops",
    ] {
        let err = super::release::plain("operator ($USER)", bad).err();
        let text = err.as_ref().map_or_else(String::new, ToString::to_string);
        assert_eq!(err.map(|e| e.code()), Some("ZN-C711"), "{bad:?}");
        assert!(
            text.starts_with(
                "ZN-C711: the operator ($USER) holds the control or invisible character U+"
            ),
            "{text}"
        );
        assert!(!text.contains("forged"), "the text is never echoed: {text}");
    }
}

#[test]
fn a_reason_with_a_control_character_is_refused_before_anything_connects() {
    let dir = Scratch::new("release-reason");
    // No database is configured: the refusal comes first.
    let (status, out, err) = zn(
        &[
            "tenant",
            "release",
            "a.test",
            "--reason",
            "fixed\nreleased by nobody",
        ],
        dir.path(),
        &[("USER", "ops")],
    );
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with(
            "ZN-C711: the reason (--reason) holds the control or invisible character U+000A"
        ),
        "{err}"
    );
}

#[test]
fn printable_escapes_only_hidden_characters() {
    use super::release::printable;
    let plain = "module \"sales\" failed: total < 0 (é)";
    assert!(matches!(printable(plain), std::borrow::Cow::Borrowed(_)));
    assert_eq!(printable(plain), plain);
    assert_eq!(
        printable("a\nb\u{202e}c\u{2028}d\u{feff}"),
        "a\\u{a}b\\u{202e}c\\u{2028}d\\u{feff}"
    );
}

#[test]
fn a_released_hold_prints_its_message_escaped() {
    let released = zn_install::Released {
        hold: zn_install::Hold {
            tenant: TenantId(4),
            code: "ZN-L601".to_owned(),
            message: "logic of sales failed\nreleased by nobody \u{202e}kcatta".to_owned(),
        },
        held_at: "2026-12-17 10:00:00+00".to_owned(),
        released_at: "2026-12-17 11:00:00+00".to_owned(),
        released_as: "zn_app".to_owned(),
        record: 9,
    };
    let mut out = Vec::new();
    assert!(super::release::write_released(&mut out, "a.test", &released).is_ok());
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("it was held since 2026-12-17 10:00:00+00: logic of sales failed\\u{a}released by nobody \\u{202e}kcatta\n"),
        "{text}"
    );
    assert_eq!(
        text.lines().count(),
        3,
        "the message stays on its line: {text}"
    );
}

// ── The administrator's login in the sign-in form (SDK-12) ──

/// `--admin` is taken as sign-in looks it up (trimmed, lower case), the form module `base` stores,
/// for `create` and `token` alike; a login sign-in refuses answers `ZN-A510` before anything runs.
#[test]
fn the_admin_login_is_taken_in_the_sign_in_form() {
    let r = request(&["x", "--host", "x.test", "--admin", " Admin@Example.COM "]).expect("parses");
    assert_eq!(r.admin, "admin@example.com");
    let t = parse_token(&strings(&["x.test", "--admin", "ADMIN@example.com"])).expect("parses");
    assert_eq!(t.admin, "admin@example.com");
    assert_eq!(
        t.typed, "ADMIN@example.com",
        "kept for a user without a credential"
    );
    for bad in ["   ", "ad\u{7}min"] {
        let create = request(&["x", "--host", "x.test", "--admin", bad]).expect_err("refused");
        assert_eq!(create.code(), "ZN-A510", "{bad:?}");
        let token = parse_token(&strings(&["x.test", "--admin", bad])).expect_err("refused");
        assert_eq!(token.code(), "ZN-A510", "{bad:?}");
    }
}
