//! Bytecode trust (docs/sandbox-threats.md R14). The engine's loader trusts the bytes it is given, so a
//! [`zn_runtime::Bytecode`] may come only from the compile of this process. This reads the crate's own
//! sources as they are on disk, so a file added later is checked too.

use std::fs;
use std::path::{Path, PathBuf};

/// Adds every `.rs` file under `dir`, at any depth, to `found`.
fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

/// The code of a file that ships: without comment lines, and up to its inline test module (clippy's
/// `items_after_test_module` keeps that one last).
fn shipped(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let code = text
        .split_once("\nmod tests {")
        .map_or(text.as_str(), |(code, _)| code);
    code.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The body of the item in `code` that starts with `head`, up to its closing brace.
fn body<'a>(code: &'a str, head: &str) -> &'a str {
    code.split_once(head)
        .and_then(|(_, rest)| rest.split_once("\n}"))
        .map_or_else(|| panic!("no {head:?}"), |(body, _)| body)
}

/// One constructor, private to the crate, with one caller outside the tests: the compile. No derive, trait
/// or other function makes a `Bytecode` from bytes that were stored or received.
#[test]
fn bytecode_is_made_only_by_the_compile() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    rust_files(&src, &mut paths);
    let files: Vec<(String, String)> = paths
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| name != "tests.rs"))
        .map(|path| {
            let name = path.strip_prefix(&src).unwrap_or(path);
            (name.display().to_string(), shipped(path))
        })
        .collect();
    let code = |file: &str| {
        files
            .iter()
            .find(|(name, _)| name == file)
            .map_or_else(|| panic!("the walk found no {file}"), |(_, code)| code)
    };

    let callers: Vec<&str> = files
        .iter()
        .flat_map(|(name, code)| code.matches("Bytecode::new").map(move |_| name.as_str()))
        .collect();
    assert_eq!(callers, ["quickjs/mod.rs"], "who makes a Bytecode");
    let inside = code("quickjs/mod.rs")
        .split("Bytecode::new")
        .next()
        .and_then(|before| before.rsplit("fn ").next())
        .unwrap_or_default();
    assert!(
        inside.starts_with("compile_here("),
        "the one caller is the compile, not {inside:?}"
    );

    let engine = code("engine.rs");
    assert!(
        engine.contains("#[derive(Clone, PartialEq, Eq)]\npub struct Bytecode {"),
        "a derive more may make a Bytecode from bytes"
    );
    assert!(
        !body(engine, "pub struct Bytecode {").contains("pub"),
        "its fields stay private"
    );
    let constructors: Vec<&str> = body(engine, "\nimpl Bytecode {")
        .split("fn ")
        .skip(1)
        .filter(|function| {
            let signature = function.split('{').next().unwrap_or_default();
            !signature.contains("&self")
        })
        .map(|function| function.split('(').next().unwrap_or_default())
        .collect();
    assert_eq!(constructors, ["new"], "functions that take no Bytecode");
    assert!(
        engine.contains("    pub(crate) fn new(engine: &'static str"),
        "the constructor is private to the crate"
    );

    // The type's own block, its one `impl` and its `Debug`: a struct literal or a second `impl` is a
    // fourth, and both could make one without the constructor.
    let braces: Vec<&str> = files
        .iter()
        .flat_map(|(name, code)| code.matches("Bytecode {").map(move |_| name.as_str()))
        .collect();
    assert_eq!(
        braces, ["engine.rs"; 3],
        "a struct literal or another impl of Bytecode"
    );

    for (name, code) in &files {
        assert!(
            !code.contains("Deserialize"),
            "{name}: nothing here is read from storage or the network"
        );
        let traits: Vec<&str> = code
            .lines()
            .filter(|line| line.contains(" for Bytecode"))
            .collect();
        let expected: &[&str] = if name == "engine.rs" {
            &["impl std::fmt::Debug for Bytecode {"]
        } else {
            &[]
        };
        assert_eq!(traits, expected, "{name}: the traits of Bytecode");
    }
}
