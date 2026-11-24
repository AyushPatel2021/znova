//! Where a finding points: from the JSON pointer into a module's manifest to a file and line, so an
//! author (or an agent) opens the right place.
//!
//! The source file follows the module anatomy (`docs/structure.md` section 3): `/module` is
//! `module.ts`; `/models/<i>` is `models/<entity>.ts`; `/extensions/<i>` is
//! `models/<owner>_<entity>.ts`; `/roles`, `/access` and `/rules` are `security.ts`; `/principal` is the
//! principal model's file; `/logic/exports/<i>` is the logic file declaring that function. In that
//! file the line is the one declaring the deepest named node on the pointer (a field, constraint,
//! action, role or rule: `name:` or its quoted name), then the key the pointer ends in when it follows
//! within a few lines. When the source or the line cannot be found, the finding points at the line of
//! the pointer in `dist/manifest.json` instead, which always exists.

use std::path::Path;

use serde_json::Value;

/// Lines after a named node searched for the key the pointer ends in.
const KEY_WINDOW: usize = 12;

/// A position: the path relative to the module folder and the line, from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub file: String,
    pub line: Option<u32>,
}

/// The place of `pointer` in the module in `dir` whose manifest is `manifest` (as written in
/// `dist/manifest.json`, `text`).
#[must_use]
pub fn place(dir: &Path, manifest: &Value, text: &str, pointer: &str) -> Place {
    let segments = split(pointer);
    if let Some(found) = source(dir, manifest, &segments) {
        return found;
    }
    Place {
        file: "dist/manifest.json".to_owned(),
        line: super::json_line::line_of(text, &segments).or(Some(1)),
    }
}

/// The segments of a JSON pointer, unescaped (`~1` is `/`, `~0` is `~`).
fn split(pointer: &str) -> Vec<String> {
    pointer
        .split('/')
        .skip(1)
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect()
}

fn source(dir: &Path, manifest: &Value, segments: &[String]) -> Option<Place> {
    let top = segments.first()?.as_str();
    let item = |key: &str| -> Option<&Value> {
        manifest.get(top)?.get(index(segments.get(1)?)?)?.get(key)
    };
    let file = match top {
        "module" => "module.ts".to_owned(),
        "models" => format!("models/{}.ts", entity(item("id")?.as_str()?)?),
        "extensions" => {
            let target = item("target")?.as_str()?;
            let (owner, _) = target.split_once(':')?;
            format!("models/{owner}_{}.ts", entity(target)?)
        }
        "roles" | "access" | "rules" => "security.ts".to_owned(),
        "principal" => {
            let model = manifest.get("principal")?.get("model")?.as_str()?;
            format!("models/{}.ts", entity(model)?)
        }
        "logic" => return logic(dir, manifest, segments),
        _ => return None,
    };
    let text = std::fs::read_to_string(dir.join(&file)).ok()?;
    let line = line_in(&text, manifest, segments)?;
    Some(Place {
        file,
        line: Some(line),
    })
}

fn index(segment: &str) -> Option<usize> {
    segment.parse().ok()
}

fn entity(model: &str) -> Option<&str> {
    model.split_once(':').map(|(_, e)| e)
}

/// The line in `text` (a source file) of the node `segments` points at.
fn line_in(text: &str, manifest: &Value, segments: &[String]) -> Option<u32> {
    let lines: Vec<&str> = text.lines().collect();
    // The deepest named node below the top-level item, and where the pointer goes after it.
    let mut node = manifest;
    let mut named: Option<(String, usize)> = None;
    for (depth, segment) in segments.iter().enumerate() {
        // A finding about a key the manifest lacks points past its last node: stop at that node.
        let Some(next) = (match index(segment) {
            Some(i) => node.get(i),
            None => node.get(segment.as_str()),
        }) else {
            break;
        };
        node = next;
        if depth >= 1
            && let Some(name) = node
                .get("name")
                .or_else(|| node.get("id"))
                .and_then(Value::as_str)
        {
            named = Some((name.to_owned(), depth + 1));
        }
    }
    let key_after = |from: usize| -> Option<&String> {
        segments
            .get(from..)?
            .iter()
            .rev()
            .find(|s| index(s).is_none())
    };
    let top = segments.first().map(String::as_str);
    // The principal is one nested node of its model file: its keys lie close to it.
    let near = top == Some("principal");
    let (start, rest_from) = match &named {
        Some((name, after)) => (find_name(&lines, name)?, *after),
        None if near => (find_key(&lines, "principal", 0, lines.len())?, 1),
        None => {
            let opener = [
                "defineModel(",
                "extendModel(",
                "defineModule(",
                "defineSecurity(",
            ]
            .iter()
            .find_map(|o| lines.iter().position(|l| l.contains(o)))
            .unwrap_or(0);
            (opener, if top == Some("module") { 1 } else { 2 })
        }
    };
    let line = match key_after(rest_from) {
        // A key of a whole model or file lies anywhere below it; a key of a nested node, close to it.
        Some(key) => {
            let window = if rest_from <= 2 && !near {
                lines.len()
            } else {
                KEY_WINDOW
            };
            find_key(&lines, key, start, window).unwrap_or(start)
        }
        None => start,
    };
    u32::try_from(line + 1).ok()
}

/// The first line declaring `name` as a key (`name:`), else quoting it (`"name"`).
fn find_name(lines: &[&str], name: &str) -> Option<usize> {
    lines
        .iter()
        .position(|l| is_key(l.trim_start(), name))
        .or_else(|| {
            let quoted = [format!("\"{name}\""), format!("'{name}'")];
            lines
                .iter()
                .position(|l| !is_comment(l) && quoted.iter().any(|q| l.contains(q.as_str())))
        })
}

/// The first line of the `window` lines from `from` holding `key:` as a key.
fn find_key(lines: &[&str], key: &str, from: usize, window: usize) -> Option<usize> {
    // An empty key is no key (and `find("")` would match forever).
    if key.is_empty() {
        return None;
    }
    let end = lines.len().min(from.saturating_add(window));
    (from..end).find(|&i| {
        lines.get(i).is_some_and(|l| {
            if is_comment(l) {
                return false;
            }
            let mut rest = *l;
            while let Some(at) = rest.find(key) {
                let before = rest[..at].chars().next_back();
                let after = rest[at + key.len()..].trim_start();
                if !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && after.starts_with(':')
                {
                    return true;
                }
                rest = &rest[at + key.len()..];
            }
            false
        })
    })
}

/// Whether `line` (indentation trimmed) starts with the key `name`.
fn is_key(line: &str, name: &str) -> bool {
    !name.is_empty()
        && line
            .strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
}

/// `/logic/exports/<i>`: the logic file that declares that function.
fn logic(dir: &Path, manifest: &Value, segments: &[String]) -> Option<Place> {
    let name = manifest
        .get("logic")?
        .get(segments.get(1)?.as_str())?
        .get(index(segments.get(2)?)?)?
        .as_str()?;
    let declaration = format!("function {name}(");
    let mut files: Vec<_> = std::fs::read_dir(dir.join("logic"))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| Path::new(n).extension().is_some_and(|e| e == "ts") && !n.contains(".test."))
        .collect();
    files.sort();
    files.into_iter().find_map(|file| {
        let text = std::fs::read_to_string(dir.join("logic").join(&file)).ok()?;
        let line = text.lines().position(|l| l.contains(&declaration))?;
        Some(Place {
            file: format!("logic/{file}"),
            line: u32::try_from(line + 1).ok(),
        })
    })
}

/// Whether `line` is a comment line (`//`, or a block comment's `/*` or `*` line).
fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with("/*") || t.starts_with('*')
}

#[cfg(test)]
mod tests;
