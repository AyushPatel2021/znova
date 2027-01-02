//! Checks shipped data files against the target registry before anything is applied, the way
//! zn-build's data check (`packages/sdk/src/data-check.ts`) checks them at build time: one own
//! model per file, named after it; never the principal or its role model; records
//! `{ "key", "values" }` with `snake_case` keys unique per model across `data/` and `demo/`; known
//! fields the module declares, never system, computed, secret, `children` or `file` fields, with
//! values in the record API's create encoding; required fields given unless they have a default;
//! `$key` references to this module or one in its `depends` that resolve to an earlier record of
//! the same file or to a file that loads first (`demo/` may also reference `demo/`); unique
//! constraints kept (defaults included); no cycle between files.
//!
//! Not checked here: the one-record-per-line layout (a build concern: `serde_json` keeps no key order
//! to compare against) and logic constraints, which run on the loaded rows through `zn-logic`.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value as Json;
use zn_engine::manifest::Constraint;
use zn_engine::registry::{Model, Registry, Storage};

use super::value::{self, KeyRef, Shipped};
use super::{File, Kind, RawFile, Record};
use crate::error::InstallError;

/// System columns: never shipped.
const SYSTEM: [&str; 7] = [
    "tenant_id",
    "id",
    "version",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
];

/// Checks the files of `raw` whose module `registry` has; the files in load order (modules in install order, each module's
/// `data/` files and then its `demo/` files, a file after those it references).
///
/// # Errors
/// `ZN-M088` with every finding.
pub fn check(raw: &[RawFile], registry: &Registry) -> Result<Vec<File>, InstallError> {
    let mut findings = Vec::new();
    let refused = refused(registry);
    // A bridge that waits ships nothing yet: its files name models that are not loaded. They are
    // checked and loaded when it is active.
    let active: BTreeSet<&str> = registry.modules().iter().map(|m| m.name.as_str()).collect();
    let files: Vec<File> = raw
        .iter()
        .filter(|r| active.contains(r.module.as_str()))
        .filter_map(|r| parse(r, registry, &refused, &mut findings))
        .collect();
    for file in &files {
        references(file, &files, registry, &mut findings);
    }
    let models: BTreeSet<&str> = files.iter().map(|f| f.model.as_str()).collect();
    for model in models {
        let group: Vec<&File> = files.iter().filter(|f| f.model == model).collect();
        unique(&group, registry, &mut findings);
    }
    let mut ordered = Vec::with_capacity(files.len());
    for module in registry.modules() {
        let of = |kind| -> Vec<&File> {
            files
                .iter()
                .filter(|f| f.module == module.name && f.kind == kind)
                .collect()
        };
        let (data, demo) = (of(Kind::Data), of(Kind::Demo));
        let data = order(&data, &[], registry, &mut findings);
        let demo = order(&demo, &data, registry, &mut findings);
        ordered.extend(data.into_iter().chain(demo).cloned());
    }
    if findings.is_empty() {
        Ok(ordered)
    } else {
        Err(InstallError::Data(findings))
    }
}

/// The principal model and its role model.
fn refused(registry: &Registry) -> Vec<String> {
    registry.principal().map_or_else(Vec::new, |p| {
        [p.model, p.role_model]
            .into_iter()
            .filter_map(|m| registry.get(m))
            .map(|m| m.id.clone())
            .collect()
    })
}

fn parse(
    raw: &RawFile,
    registry: &Registry,
    refused: &[String],
    findings: &mut Vec<String>,
) -> Option<File> {
    let path = raw.path();
    let mut fail = |message: String| {
        findings.push(format!("{path}: {message}"));
        None
    };
    let Some(entity) = raw.name.strip_suffix(".json").filter(|e| value::snake(e)) else {
        return fail("data files are <entity>.json".into());
    };
    let body: Json = match serde_json::from_str(&raw.text) {
        Ok(body) => body,
        Err(e) => return fail(format!("not JSON ({e})")),
    };
    let shape = body.as_object().filter(|o| {
        let keys: Vec<&str> = o.keys().map(String::as_str).collect();
        keys == ["format", "model", "records"]
            && o.get("format") == Some(&Json::from(1))
            && o.get("records").is_some_and(Json::is_array)
    });
    let Some(object) = shape else {
        return fail(
            r#"a data file is { "format": 1, "model": "<module>:<entity>", "records": [...] }"#
                .into(),
        );
    };
    let id = format!("{}:{entity}", raw.module);
    let held = object.get("model").and_then(Json::as_str);
    if held != Some(id.as_str()) {
        let held = held.map_or_else(|| "no model".to_owned(), str::to_owned);
        return fail(format!(
            "holds {held}; a module ships records of its own models only, {id} in {entity}.json"
        ));
    }
    let Some(model) = registry.model(&id).filter(|m| m.key.module == raw.module) else {
        return fail(format!("{} has no model {id}", raw.module));
    };
    if refused.contains(&id) {
        return fail(format!(
            "{id} is the principal or its role model: users come from tenant bootstrap and role \
             records from the install step"
        ));
    }
    let records = object.get("records").and_then(Json::as_array)?;
    let pairs: Option<Vec<(&str, &serde_json::Map<String, Json>)>> = records
        .iter()
        .map(|r| {
            let o = r.as_object().filter(|o| {
                o.keys().map(String::as_str).collect::<Vec<_>>() == ["key", "values"]
            })?;
            Some((o.get("key")?.as_str()?, o.get("values")?.as_object()?))
        })
        .collect();
    let Some(pairs) = pairs else {
        return fail(r#"every record is { "key": "<snake_case>", "values": {...} }"#.into());
    };
    let mut visible = vec![raw.module.as_str()];
    if let Some(m) = registry.module(&raw.module) {
        visible.extend(m.depends.iter().map(String::as_str));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(pairs.len());
    for (key, values) in pairs {
        if !value::snake(key) {
            findings.push(format!("{path}: key {key:?} is not snake_case"));
        }
        if !seen.insert(key) {
            findings.push(format!("{path}: key {key} appears twice"));
        }
        let at = format!("{path} {key}");
        out.push(Record {
            key: key.to_owned(),
            values: fields(&at, &raw.module, model, values, &visible, findings),
            raw: values.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        });
    }
    Some(File {
        module: raw.module.clone(),
        kind: raw.kind,
        model: id,
        path,
        records: out,
    })
}

/// The values of one record, every problem reported at `at`.
fn fields(
    at: &str,
    module: &str,
    model: &Model,
    values: &serde_json::Map<String, Json>,
    visible: &[&str],
    findings: &mut Vec<String>,
) -> std::collections::BTreeMap<String, Shipped> {
    let mut out = std::collections::BTreeMap::new();
    for (name, json) in values {
        if SYSTEM.contains(&name.as_str()) {
            findings.push(format!("{at}: {name} is a system column"));
            continue;
        }
        let Some(field) = model.field(name).filter(|f| f.origin.module == module) else {
            findings.push(format!("{at}: {} has no field {name}", model.id));
            continue;
        };
        if field.compute.is_some() || field.secret {
            findings.push(format!("{at}: {name} is computed or secret"));
            continue;
        }
        if json.is_null() && field.required {
            findings.push(format!("{at}: required {name} is null"));
            continue;
        }
        match value::shipped(&field.kind, json, visible) {
            Ok(v) => {
                out.insert(name.clone(), v);
            }
            Err(problem) => findings.push(format!("{at}: {name}: {problem}")),
        }
    }
    for field in model.fields() {
        let filled = field.default.is_some()
            || field.default_function.is_some()
            || field.compute.is_some()
            || matches!(field.storage, Storage::Virtual);
        if field.origin.module == module
            && field.required
            && !filled
            && !values.contains_key(&field.name)
        {
            findings.push(format!("{at}: required {} is missing", field.name));
        }
    }
    out
}

/// The references of `record` with the id of the model each points to.
fn refs<'a>(registry: &'a Registry, file: &File, record: &'a Record) -> Vec<(&'a str, &'a KeyRef)> {
    let Some(model) = registry.model(&file.model) else {
        return vec![];
    };
    let mut out = Vec::new();
    for (name, value) in &record.values {
        let target = model
            .field(name)
            .and_then(|f| f.target)
            .and_then(|t| registry.get(t))
            .map(|m| m.id.as_str());
        let Some(target) = target else { continue };
        match value {
            Shipped::Ref(Some(r)) => out.push((target, r)),
            Shipped::Links(rs) => out.extend(rs.iter().map(|r| (target, r))),
            Shipped::Ref(None) | Shipped::Column(_) => {}
        }
    }
    out
}

fn holds(file: &File, target: &str, r: &KeyRef) -> bool {
    file.module == r.module && file.model == target && file.records.iter().any(|x| x.key == r.key)
}

fn references(file: &File, files: &[File], registry: &Registry, findings: &mut Vec<String>) {
    let kinds: &[Kind] = match file.kind {
        Kind::Data => &[Kind::Data],
        Kind::Demo => &[Kind::Demo, Kind::Data],
    };
    let mut earlier: BTreeSet<&str> = BTreeSet::new();
    for record in &file.records {
        for (target, r) in refs(registry, file, record) {
            let found = files
                .iter()
                .find(|f| kinds.contains(&f.kind) && holds(f, target, r));
            match found {
                None => findings.push(format!(
                    "{} {}: {}.{} is no {target} record in {}/{}",
                    file.path,
                    record.key,
                    r.module,
                    r.key,
                    r.module,
                    if file.kind == Kind::Demo {
                        "data or demo"
                    } else {
                        "data"
                    }
                )),
                Some(f) if std::ptr::eq(f, file) && !earlier.contains(r.key.as_str()) => findings
                    .push(format!(
                        "{} {}: {} comes later in the same file",
                        file.path, record.key, r.key
                    )),
                Some(_) => {}
            }
        }
        earlier.insert(&record.key);
    }
}

/// Keys and unique constraints across every file of one model (a key repeated in one file is
/// reported there).
fn unique(group: &[&File], registry: &Registry, findings: &mut Vec<String>) {
    let mut keys: HashMap<&str, &File> = HashMap::new();
    for &file in group {
        for record in &file.records {
            if let Some(other) = keys.get(record.key.as_str())
                && !std::ptr::eq(*other, file)
            {
                findings.push(format!(
                    "{}: key {} is also in {}",
                    file.path, record.key, other.path
                ));
            }
            keys.insert(&record.key, file);
        }
    }
    let Some(model) = group.first().and_then(|f| registry.model(&f.model)) else {
        return;
    };
    for constraint in &model.constraints {
        let Constraint::Unique {
            name,
            fields,
            message,
        } = constraint
        else {
            continue;
        };
        let mut seen = BTreeSet::new();
        for &file in group {
            for record in &file.records {
                let tuple: Vec<Json> = fields
                    .iter()
                    .map(|f| {
                        record
                            .raw
                            .get(f)
                            .cloned()
                            .or_else(|| model.field(f).and_then(|x| x.default.clone()))
                            .unwrap_or(Json::Null)
                    })
                    .collect();
                if tuple.iter().any(Json::is_null) {
                    continue;
                }
                if !seen.insert(Json::Array(tuple).to_string()) {
                    findings.push(format!(
                        "{} {}: breaks {name} ({message})",
                        file.path, record.key
                    ));
                }
            }
        }
    }
}

/// `own` (the files of one module and kind) ordered so each loads after the files it references;
/// `before` are loaded already (the module's `data/` files, for its `demo/` files). A cycle is a
/// finding.
fn order<'a>(
    own: &[&'a File],
    before: &[&'a File],
    registry: &Registry,
    findings: &mut Vec<String>,
) -> Vec<&'a File> {
    let mut loaded: Vec<&'a File> = Vec::with_capacity(own.len());
    let ready = |loaded: &[&File], target: &str, r: &KeyRef| {
        before.iter().any(|o| holds(o, target, r))
            || loaded.iter().any(|o| holds(o, target, r))
            || !own.iter().any(|o| holds(o, target, r))
    };
    while loaded.len() < own.len() {
        let next = own.iter().find(|f| {
            !loaded.iter().any(|l| std::ptr::eq(*l, **f))
                && f.records.iter().all(|record| {
                    refs(registry, f, record).into_iter().all(|(target, r)| {
                        r.module != f.module || target == f.model || ready(&loaded, target, r)
                    })
                })
        });
        let Some(&next) = next else {
            let left: Vec<&str> = own
                .iter()
                .filter(|f| !loaded.iter().any(|l| std::ptr::eq(*l, **f)))
                .map(|f| f.path.as_str())
                .collect();
            findings.push(format!(
                "{}: the data files {} reference each other in a cycle",
                own.first().map_or("", |f| f.module.as_str()),
                left.join(", ")
            ));
            break;
        };
        loaded.push(next);
    }
    loaded
}

#[cfg(test)]
mod tests;
