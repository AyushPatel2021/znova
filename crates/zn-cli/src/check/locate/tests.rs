use std::path::PathBuf;

use super::*;
use crate::tests::Scratch;

fn base() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules/base")
}

fn manifest(dir: &Path) -> (Value, String) {
    let text = std::fs::read_to_string(dir.join("dist/manifest.json")).unwrap_or_default();
    (serde_json::from_str(&text).unwrap_or(Value::Null), text)
}

/// The line in `file` of the base module holding `needle` (the expectation, found independently).
fn line_with(file: &str, needle: &str) -> Option<u32> {
    let text = std::fs::read_to_string(base().join(file)).unwrap_or_default();
    let line = text.lines().position(|l| l.contains(needle))?;
    u32::try_from(line + 1).ok()
}

fn at(pointer: &str) -> Place {
    let dir = base();
    let (value, text) = manifest(&dir);
    place(&dir, &value, &text, pointer)
}

fn index_of(list: &str, key: &str, name: &str) -> usize {
    let (value, _) = manifest(&base());
    value[list]
        .as_array()
        .and_then(|a| a.iter().position(|m| m[key] == name))
        .unwrap_or(usize::MAX)
}

#[test]
fn pointers_into_models_find_their_source_lines() {
    let user = index_of("models", "id", "base:user");
    let company = index_of("models", "id", "base:company");
    let (value, _) = manifest(&base());
    let login = value["models"][user]["fields"]
        .as_array()
        .and_then(|f| f.iter().position(|f| f["name"] == "login"))
        .unwrap_or(usize::MAX);
    let constraint = value["models"][user]["constraints"]
        .as_array()
        .and_then(|c| c.iter().position(|c| c["name"] == "company_allowed"))
        .unwrap_or(usize::MAX);
    let cases = [
        (
            format!("/models/{user}/fields/{login}/pii"),
            "models/user.ts",
            line_with("models/user.ts", "login: f.string("),
        ),
        (
            format!("/models/{user}/fields/{login}"),
            "models/user.ts",
            line_with("models/user.ts", "login: f.string("),
        ),
        (
            format!("/models/{user}/constraints/{constraint}"),
            "models/user.ts",
            line_with("models/user.ts", "company_allowed: {"),
        ),
        (
            format!("/models/{company}/display"),
            "models/company.ts",
            line_with("models/company.ts", "display:"),
        ),
        (
            format!("/models/{company}"),
            "models/company.ts",
            line_with("models/company.ts", "\"base:company\""),
        ),
    ];
    for (pointer, file, line) in cases {
        assert_eq!(
            at(&pointer),
            Place {
                file: file.to_owned(),
                line
            },
            "{pointer}"
        );
    }
}

#[test]
fn security_principal_module_and_logic_pointers() {
    let admin = index_of("roles", "id", "base:admin");
    let colleagues = index_of("rules", "name", "colleagues");
    let (value, _) = manifest(&base());
    let access = value["access"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .position(|e| e["model"] == "base:role" && e["role"] == "base:admin")
        })
        .unwrap_or(usize::MAX);
    let export = |name: &str| {
        value["logic"]["exports"]
            .as_array()
            .and_then(|a| a.iter().position(|e| e == name))
            .unwrap_or(usize::MAX)
    };
    let cases = [
        (
            format!("/roles/{admin}"),
            "roles.ts",
            line_with("roles.ts", "admin: {"),
        ),
        (
            format!("/rules/{colleagues}/filter"),
            "models/user.ts",
            line_with("models/user.ts", "colleagues: {"),
        ),
        (
            format!("/access/{access}/update"),
            "models/role.ts",
            line_with("models/role.ts", "can: {"),
        ),
        (
            format!(
                "/logic/exports/{}",
                export("base$user$check$company_allowed")
            ),
            "models/user.ts",
            line_with("models/user.ts", "company_allowed: {"),
        ),
        (
            format!(
                "/logic/exports/{}",
                export("base$user_preference$default$user")
            ),
            "models/user_preference.ts",
            line_with("models/user_preference.ts", "    user: {"),
        ),
        (
            format!("/logic/exports/{}", export("decimalsInRange")),
            "lib/checks.ts",
            line_with("lib/checks.ts", "function decimalsInRange("),
        ),
        (
            "/principal/login".to_owned(),
            "models/user.ts",
            line_with("models/user.ts", "login: \"login\""),
        ),
        (
            "/module/summary".to_owned(),
            "module.ts",
            line_with("module.ts", "summary:"),
        ),
        (
            "/module".to_owned(),
            "module.ts",
            line_with("module.ts", "defineModule("),
        ),
    ];
    for (pointer, file, line) in cases {
        assert_eq!(
            at(&pointer),
            Place {
                file: file.to_owned(),
                line
            },
            "{pointer}"
        );
    }
}

#[test]
fn without_sources_the_manifest_line_is_used() {
    let s = Scratch::new("locate");
    let dir = s.path();
    if let Err(e) = std::fs::create_dir_all(dir.join("dist")) {
        panic!("{e}");
    }
    let text = "{\n  \"format\": 1,\n  \"models\": [\n    {\"id\": \"m:a\",\n     \"fields\": [{\"name\": \"x\"}]}\n  ],\n  \"extensions\": [{\"target\": \"o:b\", \"fields\": []}],\n  \"weird\": 1\n}\n";
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let json = |line| Place {
        file: "dist/manifest.json".to_owned(),
        line: Some(line),
    };
    assert_eq!(place(dir, &value, text, "/models/0/fields/0"), json(5));
    assert_eq!(place(dir, &value, text, "/extensions/0"), json(7));
    assert_eq!(place(dir, &value, text, "/weird"), json(8));
    assert_eq!(place(dir, &value, text, "/logic/exports/0"), json(1));
    assert_eq!(place(dir, &value, text, ""), json(1));
    assert_eq!(place(dir, &value, text, "/models/9"), json(1));
    // An extension file is models/<owner>_<entity>.ts.
    let ext = dir.join("models");
    if let Err(e) = std::fs::create_dir_all(&ext)
        .and_then(|()| std::fs::write(ext.join("o_b.ts"), "x\nextend(\"o:b\", {\n})\n"))
    {
        panic!("{e}");
    }
    assert_eq!(
        place(dir, &value, text, "/extensions/0"),
        Place {
            file: "models/o_b.ts".to_owned(),
            line: Some(2)
        }
    );
}

#[test]
fn pointer_segments_are_unescaped_and_keys_matched_whole() {
    assert_eq!(split("/a~1b/c~0d/0"), ["a/b", "c~d", "0"]);
    assert_eq!(split(""), Vec::<String>::new());
    let lines = [
        "  name: 1",
        "  rename: 2",
        "  x_name: 3",
        "  y: { name : 4 }",
    ];
    assert_eq!(find_key(&lines, "name", 1, 10), Some(3));
    assert_eq!(find_key(&lines, "name", 0, 1), Some(0));
    assert_eq!(find_key(&lines, "nothing", 0, 10), None);
    assert!(is_key("name: x", "name"));
    assert!(is_comment("  // name: x"));
    assert!(is_comment(" * name: x"));
    assert!(!is_comment("  name: x"));
    assert_eq!(find_key(&["// name: 1", "name: 2"], "name", 0, 2), Some(1));
    assert_eq!(find_name(&["// \"q\"", "a(\"q\")"], "q"), Some(1));
    assert!(!is_key("names: x", "name"));
    assert!(!is_key(": x", ""));
    assert_eq!(find_key(&["a: 1", ": 2"], "", 0, 2), None);
    assert_eq!(find_name(&lines, "y"), Some(3));
    assert_eq!(find_name(&["a(\"q\")"], "q"), Some(0));
    assert_eq!(find_name(&["a('q')"], "q"), Some(0));
    assert_eq!(find_name(&["a"], "q"), None);
    assert_eq!(entity("m:e"), Some("e"));
    assert_eq!(entity("me"), None);
}

#[test]
fn view_pointers_find_the_root_attribute_as_written() {
    let s = Scratch::new("locate-views");
    let dir = s.path();
    let board = "<template>\n  <board-view\n    model=\"sales:order\"\n    label=\"Pipeline\"\n    group-by=\"state, salesperson\"\n    lane-page=\"5\"\n    page=\"10\"\n  >\n    <field name=\"page\" />\n  </board-view>\n</template>\n";
    let list = "<!-- the orders -->\n<template><list-view model=\"sales:order\" group-by=\"state\"><field name=\"number\" /></list-view></template>\n";
    let views = dir.join("views");
    if let Err(e) = std::fs::create_dir_all(&views)
        .and_then(|()| std::fs::write(views.join("order_board.vue"), board))
        .and_then(|()| std::fs::write(views.join("order_list.vue"), list))
    {
        panic!("{e}");
    }
    let text = "{\"views\": [{\"id\": \"sales:order_board\"}, {\"id\": \"sales:order_list\"}, {\"id\": \"sales:order_gone\"}, {\"id\": \"sales:../views/order_board\"}]}";
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let board_at = |line| Place {
        file: "views/order_board.vue".to_owned(),
        line: Some(line),
    };
    let list_at = |line| Place {
        file: "views/order_list.vue".to_owned(),
        line: Some(line),
    };
    assert_eq!(place(dir, &value, text, "/views/0/group_by/1"), board_at(5));
    assert_eq!(place(dir, &value, text, "/views/0/group_by"), board_at(5));
    assert_eq!(place(dir, &value, text, "/views/0/lane_page"), board_at(6));
    assert_eq!(place(dir, &value, text, "/views/0/page"), board_at(7));
    assert_eq!(place(dir, &value, text, "/views/0/model"), board_at(3));
    // No attribute, the id, the kind, or the view itself: the root's line.
    for pointer in ["/views/0/start", "/views/0/id", "/views/0/kind", "/views/0"] {
        assert_eq!(place(dir, &value, text, pointer), board_at(2), "{pointer}");
    }
    // A root on the `<template>` line.
    assert_eq!(place(dir, &value, text, "/views/1/group_by/0"), list_at(2));
    assert_eq!(place(dir, &value, text, "/views/1/kind"), list_at(2));
    // A view whose file is not there: the manifest's line.
    assert_eq!(
        place(dir, &value, text, "/views/2/kind"),
        Place {
            file: "dist/manifest.json".to_owned(),
            line: Some(1)
        }
    );
    // A malformed id never names a path, even one that would reach a real view file.
    assert_eq!(
        place(dir, &value, text, "/views/3/kind"),
        Place {
            file: "dist/manifest.json".to_owned(),
            line: Some(1)
        }
    );
    assert!(opens_view("  <mail-timeline-view model=\"x:y\">"));
    assert!(!opens_view("  <view-box>"));
    assert!(!opens_view("  board-view"));
    assert_eq!(
        find_attribute(&["  data-page=\"1\" page=\"2\""], "page", 0, 1),
        Some(0)
    );
    assert_eq!(find_attribute(&["  data-page=\"1\""], "page", 0, 1), None);
    assert_eq!(find_attribute(&["page=\"1\""], "page", 0, 1), Some(0));
}

#[test]
fn an_options_pointer_leads_to_the_options_attribute() {
    let s = Scratch::new("locate-view-options");
    let list = "<template>\n  <list-view\n    model=\"sales:order\"\n    sticky-columns=\"1, phone: 2\"\n    page=\"0\"\n    phone=\"x\"\n  >\n    <field name=\"number\" />\n  </list-view>\n</template>\n";
    let views = s.path().join("views");
    if let Err(e) = std::fs::create_dir_all(&views)
        .and_then(|()| std::fs::write(views.join("order_list.vue"), list))
    {
        panic!("{e}");
    }
    let text = "{\"views\": [{\"id\": \"sales:order_list\"}]}";
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    for (pointer, line) in [
        ("/views/0/options/sticky_columns", 4),
        // A device class is never taken for the attribute, even where one has its name.
        ("/views/0/options/sticky_columns/phone", 4),
        ("/views/0/options/page", 5),
        // An option the file does not write, and the options as a whole: the root's line.
        ("/views/0/options/group_page", 2),
        ("/views/0/options/group_page/phone", 2),
        ("/views/0/options", 2),
    ] {
        assert_eq!(
            place(s.path(), &value, text, pointer),
            Place {
                file: "views/order_list.vue".to_owned(),
                line: Some(line)
            },
            "{pointer}"
        );
    }
}

#[test]
fn the_template_is_found_outside_script_and_style_and_single_quotes_count() {
    // A script block above the template whose text starts a line with `<template`, and a style
    // block likewise: neither is the template.
    let lines = [
        "<script setup lang=\"ts\">",
        "const shown = `",
        "<template><list-view model=\"x:y\" /></template>",
        "`;",
        "</script>",
        "<style scoped>",
        "<template-like {}",
        "</style>",
        "<template>",
        "  <list-view model='sales:order'",
        "    group-by='state'",
        "  />",
        "</template>",
    ];
    assert_eq!(template_line(&lines), Some(8));
    // A block opened and closed on one line, then the template.
    assert_eq!(
        template_line(&["<style scoped>.a {}</style>", "<template>"]),
        Some(1)
    );
    // A tag that only starts with the name is no template; none at all gives none.
    assert_eq!(template_line(&["<templates>", "<template >"]), Some(1));
    assert_eq!(template_line(&["<script>", "<template>"]), None);
    assert!(opens_tag("<template", "template"));
    assert!(opens_tag("<template/>", "template"));
    assert!(opens_tag("<script\tsetup>", "script"));
    assert!(!opens_tag("template", "template"));
    // Single-quoted attributes, and no quote at all, which is not an attribute value.
    assert_eq!(find_attribute(&lines, "group-by", 9, 4), Some(10));
    assert_eq!(find_attribute(&["  page='2'"], "page", 0, 1), Some(0));
    assert_eq!(find_attribute(&["  page=2"], "page", 0, 1), None);

    let s = Scratch::new("locate-view-script");
    let views = s.path().join("views");
    if let Err(e) = std::fs::create_dir_all(&views)
        .and_then(|()| std::fs::write(views.join("order_list.vue"), lines.join("\n")))
    {
        panic!("{e}");
    }
    let text = "{\"views\": [{\"id\": \"sales:order_list\"}]}";
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let at = |line| Place {
        file: "views/order_list.vue".to_owned(),
        line: Some(line),
    };
    assert_eq!(place(s.path(), &value, text, "/views/0/group_by/0"), at(11));
    assert_eq!(place(s.path(), &value, text, "/views/0/kind"), at(10));
}

#[test]
fn template_and_patch_pointers_find_the_recorded_line() {
    let s = Scratch::new("locate-trees");
    let dir = s.path();
    let form = "<template>\n  <form-view model=\"sales:order\">\n    <group id=\"main\">\n      <field\n        name=\"customer\"\n        label=\"Who\"\n      />\n    </group>\n  </form-view>\n</template>\n";
    let patch = "<template>\n  <patch view=\"sales:order_form\">\n    <add target=\"customer\" place=\"below\">\n      <field name=\"note\" v-if=\"shown\" />\n    </add>\n  </patch>\n</template>\n";
    let views = dir.join("views");
    if let Err(e) = std::fs::create_dir_all(&views)
        .and_then(|()| std::fs::write(views.join("order_form.vue"), form))
        .and_then(|()| std::fs::write(views.join("order_form_extra.vue"), patch))
    {
        panic!("{e}");
    }
    let text = r#"{"views": [{"id": "sales:order_form", "kind": "form", "template": [
        {"tag": "group", "line": 3, "attributes": {"id": "main"}, "children": [
          {"tag": "field", "line": 4, "attributes": {"name": "customer", "label": "Who"}}]}]},
        {"id": "sales:gone", "template": [{"tag": "div", "line": 3}]},
        {"id": "sales:../views/order_form", "template": [{"tag": "div", "line": 3}]}],
      "view_patches": [{"id": "extra:order_form_extra", "view": "sales:order_form", "line": 2, "ops": [
        {"op": "add", "target": "customer", "place": "below", "line": 3, "content": [
          {"tag": "field", "line": 4, "attributes": {"name": "note"},
           "directives": [{"name": "if", "expression": "shown", "line": 4}]}]}]}]}"#;
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let form_at = |line| Place {
        file: "views/order_form.vue".to_owned(),
        line: Some(line),
    };
    let patch_at = |line| Place {
        file: "views/order_form_extra.vue".to_owned(),
        line: Some(line),
    };
    let tree = |pointer: &str| place(dir, &value, text, pointer);
    // The deepest element, then its attribute when written below it.
    assert_eq!(tree("/views/0/template/0"), form_at(3));
    assert_eq!(tree("/views/0/template/0/children/0"), form_at(4));
    assert_eq!(
        tree("/views/0/template/0/children/0/attributes/label"),
        form_at(6)
    );
    assert_eq!(
        tree("/views/0/template/0/children/0/attributes/name"),
        form_at(5)
    );
    // An attribute not written near it, or a key the manifest lacks: the element's line.
    assert_eq!(
        tree("/views/0/template/0/children/0/attributes/help"),
        form_at(4)
    );
    assert_eq!(tree("/views/0/template/0/children/7"), form_at(3));
    // The patch file: its root, an op, its content, a directive.
    assert_eq!(tree("/view_patches/0"), patch_at(2));
    assert_eq!(tree("/view_patches/0/id"), patch_at(2));
    assert_eq!(tree("/view_patches/0/ops/0/target"), patch_at(3));
    assert_eq!(
        tree("/view_patches/0/ops/0/content/0/directives/0"),
        patch_at(4)
    );
    // No file, a malformed id, or no line recorded: the manifest's line.
    for pointer in [
        "/views/1/template/0",
        "/views/2/template/0",
        "/views/0/template",
    ] {
        assert_eq!(tree(pointer).file, "dist/manifest.json", "{pointer}");
    }
}
