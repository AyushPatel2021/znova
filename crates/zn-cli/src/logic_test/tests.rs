use super::*;

fn module(text: &str) -> TestModule {
    TestModule {
        text: text.to_owned(),
        files: vec![("logic/a.test.js".to_owned(), 1)],
        node: Vec::new(),
    }
}

const CASES: &str = r#"const cases = [
  { file: "logic/a.test.js", name: "passes" },
  { file: "logic/a.test.js", name: "skipped" },
  { file: "logic/b.test.js", name: "fails" },
  { file: "logic/b.test.js", name: "throws" },
  { file: "logic/b.test.js", name: "after" },
];
export function __znLoad() { return cases; }
export function __znCase(batch, params) {
  const i = params.index;
  if (i === 0) return { ok: true };
  if (i === 1) return { ok: true, skip: true };
  if (i === 2) {
    const e = new Error("expected 1, got 2");
    return { ok: false, message: e.message, stack: e.stack };
  }
  if (i === 3) throw new Error("not caught");
  return { ok: true };
}
"#;

#[test]
fn every_case_runs_and_reports_its_outcome() {
    let out = execute(&module(CASES)).expect("runs");
    assert_eq!(out.len(), 5);
    assert!(out[0].ok && !out[0].skip && out[0].message.is_none());
    assert_eq!(out[0].file, "logic/a.test.js");
    assert_eq!(out[0].name, "passes");
    assert!(out[1].skip);
    assert!(!out[2].ok);
    assert_eq!(out[2].message.as_deref(), Some("expected 1, got 2"));
    let at = out[2].at.as_deref().expect("a source frame");
    assert!(at.starts_with("logic/a.test.js:"), "{at}");
    assert!(!out[3].ok);
    let message = out[3].message.as_deref().expect("the engine's message");
    assert!(message.contains("not caught"), "{message}");
    // A case the engine stopped does not stop the ones after it.
    assert!(out[4].ok);
}

#[test]
fn a_poisoned_runtime_is_replaced_for_the_next_case() {
    let text = r#"export function __znLoad() {
  return [{ file: "logic/a.test.js", name: "deep" }, { file: "logic/a.test.js", name: "next" }];
}
function deep(n) { return deep(n + 1) + 1; }
export function __znCase(batch, params) {
  if (params.index === 0) return { ok: deep(0) > 0 };
  return { ok: true };
}
"#;
    let out = execute(&module(text)).expect("runs");
    assert_eq!(out.len(), 2);
    assert!(!out[0].ok);
    assert!(out[0].message.is_some());
    assert!(out[1].ok, "{:?}", out[1]);
}

#[test]
fn a_module_that_does_not_load_is_an_error() {
    let err = execute(&module("export function (")).expect_err("syntax error");
    assert_eq!(err.code(), "ZN-C709");
    assert!(err.to_string().contains("do not load"), "{err}");

    let err = execute(&module(
        "export function __znLoad() { throw new Error(\"bad\"); }\nexport function __znCase() {}\n",
    ))
    .expect_err("load throws");
    assert!(err.to_string().contains("bad"), "{err}");

    let err = execute(&module(
        "export function __znLoad() { return 1; }\nexport function __znCase() {}\n",
    ))
    .expect_err("not a list");
    assert!(err.to_string().contains("no list"), "{err}");
}

#[test]
fn listed_cases_without_names_get_empty_ones() {
    let text = "export function __znLoad() { return [{}]; }\n\
                export function __znCase() { return {}; }\n";
    let out = execute(&module(text)).expect("runs");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].file, "");
    assert_eq!(out[0].name, "");
    // A result without `ok` is a failure.
    assert!(!out[0].ok);
}

#[test]
fn the_sdk_module_json_is_parsed_or_refused() {
    let m = parse_module(br#"{"text":"x","files":[{"path":"logic/a.js","line":3}],"tests":1,"node":["tests/mail/a/a.test.ts"]}"#)
        .expect("parses");
    assert_eq!(m.text, "x");
    assert_eq!(m.files, [("logic/a.js".to_owned(), 3)]);
    assert_eq!(m.node, ["tests/mail/a/a.test.ts"]);

    for bad in [
        &b"not json"[..],
        br#"{"files":[]}"#,
        br#"{"text":"x"}"#,
        br#"{"text":"x","files":[]}"#,
        br#"{"text":"x","files":[],"node":[1]}"#,
        br#"{"text":"x","files":[{"line":1}]}"#,
        br#"{"text":"x","files":[{"path":"a","line":-1}]}"#,
        br#"{"text":"x","files":[{"path":"a","line":99999999999}]}"#,
    ] {
        let err = parse_module(bad).expect_err("malformed");
        assert_eq!(err.code(), "ZN-C709");
    }
}

fn outcome_of(file: &str, name: &str, ok: bool, skip: bool) -> Outcome {
    Outcome {
        file: file.to_owned(),
        name: name.to_owned(),
        ok,
        skip,
        message: None,
        at: None,
    }
}

#[test]
fn text_output_groups_by_file_and_marks_each_case() {
    let mut failed = outcome_of("logic/b.test.js", "fails", false, false);
    failed.message = Some("one\ntwo".to_owned());
    failed.at = Some("logic/b.test.js:4:7".to_owned());
    let outcomes = [
        outcome_of("logic/a.test.js", "passes", true, false),
        outcome_of("logic/a.test.js", "skipped", true, true),
        failed,
    ];
    let mut out = Vec::new();
    write_text(&mut out, &outcomes).expect("writes");
    let text = String::from_utf8(out).expect("utf-8");
    assert_eq!(
        text,
        "logic/a.test.js\n  ok   passes\n  skip skipped\nlogic/b.test.js\n  FAIL fails\n       one\n       two\n       at logic/b.test.js:4:7\n"
    );
}

/// `zn test` reads the compile settings like every other entry point: one out of its range is
/// refused before any module is read.
#[test]
fn a_compile_setting_out_of_range_is_refused() {
    let vars =
        std::collections::BTreeMap::from([("ZN_LOGIC_COMPILE_BYTES".to_owned(), "1".to_owned())]);
    let env = Env::new(std::env::temp_dir(), vars);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut io = Io {
        out: &mut out,
        err: &mut err,
    };
    let refused = run(&[], &env, &mut io).map_err(|e| e.code());
    assert_eq!(refused, Err("ZN-H430"));
}

/// A failure is placed in the test file itself, in `tests/` beside no model (#1033): the frame of the test
/// comes before the frame of the model file that called it.
#[test]
fn a_failure_in_a_tests_file_shows_its_own_line() {
    let text = "export function __znLoad() { return [{ file: \"tests/models/a.test.ts\", name: \"fails\" }]; }\n\
                function inTest() {\n  throw new Error(\"wrong\");\n}\n\
                export function __znCase() {\n  inTest();\n}\n";
    let out = execute(&TestModule {
        text: text.to_owned(),
        files: vec![
            ("@znova/sdk/test".to_owned(), 1),
            ("tests/models/a.test.ts".to_owned(), 2),
            ("models/a.ts".to_owned(), 5),
        ],
        node: Vec::new(),
    })
    .expect("runs");
    let at = out[0].at.as_deref().expect("a source frame");
    assert!(at.starts_with("tests/models/a.test.ts:2:"), "{at}");
}
