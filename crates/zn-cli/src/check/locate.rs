//! Where a finding points: from the JSON pointer into a module's manifest to a file and line, so an
//! author (or an agent) opens the right place.
//!
//! The source file follows the module anatomy (`docs/structure.md` section 3): `/module` is
//! `module.ts`; `/models/<i>` is `models/<entity>.ts`; `/extensions/<i>` is
//! `models/<owner>_<entity>.ts`; `/roles` is `roles.ts` (else `security.ts`); `/access/<i>` and
//! `/rules/<i>` are the `access` section of their model's file (else `security.ts`); `/principal` is the
//! principal model's file; `/views/<i>` is `views/<name>.vue`, at the root attribute the pointer
//! names as written (`group_by` is `group-by`, `lane_page` is `lane-page`), else the root's line;
//! `/views/<i>/template/...` and `/view_patches/<i>/...` are `views/<name>.vue` at the deepest line
//! the manifest records along the pointer (an element's, a directive's or an op's), or the line of
//! the attribute the pointer ends in when it follows that element within a few lines;
//! `/logic/exports/<i>` is the section entry a generated name
//! (`<module>$<entity>$<section>$<name>`) stands for, or the file declaring that function. In that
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
        "roles" if dir.join("roles.ts").is_file() => {
            return roles(dir, item("id")?.as_str()?);
        }
        "access" | "rules" => {
            let model = item("model")?.as_str()?;
            let module = manifest.get("module")?.get("name")?.as_str()?;
            match model_file(dir, module, model) {
                Some(file) => {
                    return section(dir, &file, top, item("name").and_then(Value::as_str));
                }
                None => "security.ts".to_owned(),
            }
        }
        "roles" => "security.ts".to_owned(),
        "principal" => {
            let model = manifest.get("principal")?.get("model")?.as_str()?;
            format!("models/{}.ts", entity(model)?)
        }
        "logic" => return logic(dir, manifest, segments),
        "views" if segments.get(2).is_some_and(|s| s == "template") => {
            return tree(dir, manifest, item("id")?.as_str()?, segments);
        }
        "views" => return view(dir, item("id")?.as_str()?, segments),
        "view_patches" => return tree(dir, manifest, item("id")?.as_str()?, segments),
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
                "model(",
                "extend(",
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
    if let Some(found) = generated(dir, manifest, name) {
        return Some(found);
    }
    let declaration = format!("function {name}(");
    ["lib", "models", "logic"].into_iter().find_map(|folder| {
        let mut files: Vec<_> = std::fs::read_dir(dir.join(folder))
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| {
                Path::new(n).extension().is_some_and(|e| e == "ts") && !n.contains(".test.")
            })
            .collect();
        files.sort();
        files.into_iter().find_map(|file| {
            let text = std::fs::read_to_string(dir.join(folder).join(&file)).ok()?;
            let line = text.lines().position(|l| l.contains(&declaration))?;
            Some(Place {
                file: format!("{folder}/{file}"),
                line: u32::try_from(line + 1).ok(),
            })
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

// ── Model files with sections (decisions 4 "Module authoring") ──

/// The file of model `model` in the module `module`: `models/<entity>.ts` for its own model, else the
/// extension file `models/<owner>_<entity>.ts`; `None` when it is not there.
fn model_file(dir: &Path, module: &str, model: &str) -> Option<String> {
    let (owner, entity) = model.split_once(':')?;
    let file = if owner == module {
        format!("models/{entity}.ts")
    } else {
        format!("models/{owner}_{entity}.ts")
    };
    dir.join(&file).is_file().then_some(file)
}

/// A role of `roles.ts`, declared by its name without the module (`admin:` for `base:admin`).
fn roles(dir: &Path, id: &str) -> Option<Place> {
    let text = std::fs::read_to_string(dir.join("roles.ts")).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let short = id.split_once(':').map_or(id, |(_, n)| n);
    let line = find_name(&lines, short)?;
    Some(Place {
        file: "roles.ts".to_owned(),
        line: u32::try_from(line + 1).ok(),
    })
}

/// A rule (`name`) or the access grants of the `access` section of model file `file`.
fn section(dir: &Path, file: &str, top: &str, name: Option<&str>) -> Option<Place> {
    let text = std::fs::read_to_string(dir.join(file)).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let access = find_key(&lines, "access", 0, lines.len())?;
    let line = match (top, name) {
        ("rules", Some(rule)) => find_key(&lines, rule, access, lines.len()).unwrap_or(access),
        _ => find_key(&lines, "can", access, KEY_WINDOW).unwrap_or(access),
    };
    Some(Place {
        file: file.to_owned(),
        line: u32::try_from(line + 1).ok(),
    })
}

/// The section entry a generated function name stands for: `sales$order$check$within_credit` is
/// `within_credit:` under `checks:` in the file of `sales:order`.
fn generated(dir: &Path, manifest: &Value, name: &str) -> Option<Place> {
    let mut parts = name.split('$');
    let (owner, entity, kind, entry) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let key = match kind {
        "compute" => "computes",
        "check" => "checks",
        "action" => "actions",
        "default" => "defaults",
        "suggest" => "suggest",
        _ => return None,
    };
    let module = manifest.get("module")?.get("name")?.as_str()?;
    let file = model_file(dir, module, &format!("{owner}:{entity}"))?;
    let text = std::fs::read_to_string(dir.join(&file)).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let start = find_key(&lines, key, 0, lines.len())?;
    let line = find_key(&lines, entry, start, lines.len()).unwrap_or(start);
    Some(Place {
        file,
        line: u32::try_from(line + 1).ok(),
    })
}

// ── Views (docs/decisions.md 4.2 part 11.5) ──

/// `/views/<i>/...`: `views/<name>.vue`, at the line of the root attribute the pointer names, as
/// written (`group-by`, `lane-page`), else at the root's line. The id and the kind are no attribute
/// (the file names one, the tag the other), so they point at the root.
fn view(dir: &Path, id: &str, segments: &[String]) -> Option<Place> {
    // Only a view's file name reaches the folder: a malformed id never names a path.
    let name = entity(id).filter(|n| crate::scaffold::is_snake(n))?;
    let file = format!("views/{name}.vue");
    let text = std::fs::read_to_string(dir.join(&file)).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let template = template_line(&lines)?;
    let root = (template..lines.len()).find(|&i| {
        lines
            .get(i)
            .is_some_and(|l| opens_view(if i == template { after_template(l) } else { l }))
    })?;
    let key = segments
        .get(2..)
        .and_then(|rest| rest.iter().rev().find(|s| index(s).is_none()))
        .filter(|k| !matches!(k.as_str(), "id" | "kind"));
    let line = key
        .and_then(|k| find_attribute(&lines, &k.replace('_', "-"), root, KEY_WINDOW))
        .unwrap_or(root);
    Some(Place {
        file,
        line: u32::try_from(line + 1).ok(),
    })
}

/// What follows `<template>` on its line (a root written on the same line).
fn after_template(line: &str) -> &str {
    line.find('>').map_or("", |at| &line[at + 1..])
}

/// Whether `line` opens a view's root: a tag whose name ends in `-view` (`<board-view`,
/// `<mail-timeline-view`).
fn opens_view(line: &str) -> bool {
    line.trim_start().strip_prefix('<').is_some_and(|rest| {
        let tag: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        tag.ends_with("-view")
    })
}

/// The first line of the `window` lines from `from` holding the attribute `name="` or `name='`,
/// after a space, a tab or the line's start.
fn find_attribute(lines: &[&str], name: &str, from: usize, window: usize) -> Option<usize> {
    let written = format!("{name}=");
    let end = lines.len().min(from.saturating_add(window));
    (from..end).find(|&i| {
        lines.get(i).is_some_and(|l| {
            l.match_indices(&written).any(|(at, _)| {
                let quoted = l[at + written.len()..].starts_with(['"', '\'']);
                let alone = l[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| c == ' ' || c == '\t');
                quoted && alone
            })
        })
    })
}

/// The line opening the file's `<template>` block: the first line starting with that tag outside a
/// `<script>` or `<style>` block, whose text may hold the same characters.
fn template_line(lines: &[&str]) -> Option<usize> {
    let mut inside: Option<&str> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if let Some(block) = inside {
            if line.contains(&format!("</{block}")) {
                inside = None;
            }
            continue;
        }
        if opens_tag(t, "template") {
            return Some(i);
        }
        if let Some(block) = ["script", "style"].into_iter().find(|b| opens_tag(t, b))
            && !t.contains(&format!("</{block}"))
        {
            inside = Some(block);
        }
    }
    None
}

/// Whether `line` (indentation trimmed) starts with the tag `name`: `<name` then a space, a tab,
/// `>`, `/` or the line's end.
fn opens_tag(line: &str, name: &str) -> bool {
    line.strip_prefix('<')
        .and_then(|rest| rest.strip_prefix(name))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '>', '/']))
}

// ── View trees and view patches (docs/decisions.md 4.4) ──

/// `/views/<i>/template/...` or `/view_patches/<i>/...` of the view or patch `id`: its file
/// `views/<name>.vue`, at the deepest `line` the manifest records along the pointer, then the line
/// of the attribute the pointer ends in (`.../attributes/<name>`) when it is written within
/// [`KEY_WINDOW`] lines of that element. `None` when the file is not there or no line is recorded.
fn tree(dir: &Path, manifest: &Value, id: &str, segments: &[String]) -> Option<Place> {
    // Only a file name reaches the folder: a malformed id never names a path.
    let name = entity(id).filter(|n| crate::scaffold::is_snake(n))?;
    let file = format!("views/{name}.vue");
    let text = std::fs::read_to_string(dir.join(&file)).ok()?;
    let mut node = manifest;
    let mut deepest: Option<u64> = None;
    for segment in segments {
        let Some(next) = (match index(segment) {
            Some(i) => node.get(i),
            None => node.get(segment.as_str()),
        }) else {
            break;
        };
        node = next;
        if let Some(line) = node.get("line").and_then(Value::as_u64) {
            deepest = Some(line);
        }
    }
    let at = usize::try_from(deepest?).ok()?.checked_sub(1)?;
    let lines: Vec<&str> = text.lines().collect();
    let attribute = match segments {
        [.., parent, key] if parent == "attributes" => Some(key.as_str()),
        _ => None,
    };
    let line = attribute
        .and_then(|key| find_attribute(&lines, key, at, KEY_WINDOW))
        .unwrap_or(at);
    Some(Place {
        file,
        line: u32::try_from(line + 1).ok(),
    })
}
