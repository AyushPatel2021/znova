//! Built modules on the module path: `ZN_MODULE_PATH` lists folders (`:`-separated) that hold module
//! folders, the layout `zn-build` reads too. A module folder holds `dist/manifest.json`, its logic
//! bundle `dist/logic.js` when the manifest declares logic, and `schema.lock.json`, from which the
//! retired stable ids are read (the planner needs them to tell a retirement from an unrecorded rename).
//!
//! A folder with `module.ts` but no `dist/manifest.json` has not been built and is refused; a folder
//! with neither is not a module and is skipped. A module with models or extensions must have its
//! `schema.lock.json`. A module name found twice is refused, never resolved
//! by order.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zn_engine::manifest::{LOGIC_FILE, Manifest};
use zn_engine::physical::{FieldKey, ModelKey};
use zn_schema::Retired;

use crate::error::InstallError;

const MANIFEST_FILE: &str = "dist/manifest.json";
const LOCK_FILE: &str = "schema.lock.json";
const DEFINITION_FILE: &str = "module.ts";

/// One built module.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// The text of `dist/logic.js` when the manifest declares logic.
    pub bundle: Option<String>,
    /// Stable ids this module's lockfile marks retired.
    pub retired: Retired,
}

impl Module {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.manifest.module.name
    }
}

/// Every module in the folders of `path`, sorted by name.
///
/// # Errors
/// `ZN-M076` for an unreadable folder or manifest, an unbuilt module or a repeated name; `ZN-M072` for
/// a declared bundle that cannot be read; `ZN-M082` for an unreadable lockfile.
pub fn load_path(path: &[PathBuf]) -> Result<Vec<Module>, InstallError> {
    let mut found: BTreeMap<String, Module> = BTreeMap::new();
    for folder in path {
        let entries = std::fs::read_dir(folder).map_err(|e| source_error(folder, &e))?;
        let mut dirs = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| source_error(folder, &e))?;
            if entry.path().is_dir() {
                dirs.push(entry.path());
            }
        }
        dirs.sort();
        for dir in dirs {
            let Some(module) = load_module(&dir)? else {
                continue;
            };
            if let Some(first) = found.get(module.name()) {
                return Err(InstallError::Source {
                    path: dir.display().to_string(),
                    message: format!(
                        "module {} is also at {}; keep one copy on the module path",
                        module.name(),
                        first.dir.display()
                    ),
                });
            }
            found.insert(module.name().to_owned(), module);
        }
    }
    Ok(found.into_values().collect())
}

/// The module in folder `dir`; `None` when the folder is not a module.
///
/// # Errors
/// As [`load_path`].
pub fn load_module(dir: &Path) -> Result<Option<Module>, InstallError> {
    let manifest_path = dir.join(MANIFEST_FILE);
    if !manifest_path.is_file() {
        if dir.join(DEFINITION_FILE).is_file() {
            return Err(InstallError::Source {
                path: dir.display().to_string(),
                message: format!("{MANIFEST_FILE} is missing; build the module first"),
            });
        }
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&manifest_path).map_err(|e| source_error(&manifest_path, &e))?;
    let manifest: Manifest = serde_json::from_str(&text).map_err(|e| InstallError::Source {
        path: manifest_path.display().to_string(),
        message: e.to_string(),
    })?;
    let name = manifest.module.name.clone();
    let bundle = match manifest.logic {
        Some(_) => {
            let file = dir.join(LOGIC_FILE);
            Some(
                std::fs::read_to_string(&file).map_err(|e| InstallError::BundleMissing {
                    module: name.clone(),
                    message: format!("{}: {e}", file.display()),
                })?,
            )
        }
        None => None,
    };
    let lock_path = dir.join(LOCK_FILE);
    let retired = if lock_path.is_file() {
        let text = std::fs::read_to_string(&lock_path).map_err(|e| InstallError::Lockfile {
            module: name.clone(),
            message: e.to_string(),
        })?;
        retired_ids(&name, &text)?
    } else if manifest.models.is_empty() && manifest.extensions.is_empty() {
        Retired::default()
    } else {
        // Without it a retirement would read as an unrecorded rename, or the reverse.
        return Err(InstallError::Lockfile {
            module: name,
            message: format!("{LOCK_FILE} is missing; commit the lockfile the build writes"),
        });
    };
    Ok(Some(Module {
        dir: dir.to_path_buf(),
        manifest,
        bundle,
        retired,
    }))
}

/// The union of every module's retired ids.
#[must_use]
pub fn retired(modules: &[Module]) -> Retired {
    let mut all = Retired::default();
    for m in modules {
        all.models.extend(m.retired.models.iter().cloned());
        all.fields.extend(m.retired.fields.iter().cloned());
    }
    all
}

fn source_error(path: &Path, e: &std::io::Error) -> InstallError {
    InstallError::Source {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

#[derive(Deserialize)]
struct Lock {
    models: BTreeMap<String, LockScope>,
    retired_models: Vec<LockRetired>,
    extensions: Vec<LockExtension>,
}

#[derive(Deserialize)]
struct LockScope {
    id: u32,
    retired_fields: Vec<LockRetired>,
}

#[derive(Deserialize)]
struct LockExtension {
    module: String,
    model: u32,
    retired_fields: Vec<LockRetired>,
}

#[derive(Deserialize)]
struct LockRetired {
    id: u32,
}

/// The retired stable ids of module `module`'s lockfile text, keyed as `zn_engine::physical` keys them:
/// its models and their fields under its own name, the fields it added to another module's model under
/// that owner and the owner's stable id.
///
/// # Errors
/// `ZN-M082` when the text is not a lockfile.
pub fn retired_ids(module: &str, text: &str) -> Result<Retired, InstallError> {
    let lock: Lock = serde_json::from_str(text).map_err(|e| InstallError::Lockfile {
        module: module.to_owned(),
        message: e.to_string(),
    })?;
    let key = |owner: &str, stable_id| ModelKey {
        module: owner.to_owned(),
        stable_id,
    };
    let mut retired = Retired::default();
    for r in &lock.retired_models {
        retired.models.insert(key(module, r.id));
    }
    let scopes = lock
        .models
        .values()
        .map(|m| (key(module, m.id), &m.retired_fields))
        .chain(
            lock.extensions
                .iter()
                .map(|e| (key(&e.module, e.model), &e.retired_fields)),
        );
    for (model, fields) in scopes {
        for r in fields {
            retired.fields.insert(FieldKey {
                model: model.clone(),
                declared_by: module.to_owned(),
                stable_id: r.id,
            });
        }
    }
    Ok(retired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_ids_follow_the_physical_scopes() {
        let text = r#"{"format": 1,
            "models": {"sales:order": {"id": 1, "fields": {"number": 1}, "retired_fields": [{"name": "old", "id": 2}]}},
            "retired_models": [{"name": "sales:quote", "id": 3}],
            "extensions": [{"module": "contacts", "model": 1, "target": "contacts:contact",
                            "fields": {}, "retired_fields": [{"name": "gone", "id": 4}]}]}"#;
        let retired = retired_ids("sales", text).map_err(|e| e.to_string());
        let Ok(retired) = retired else {
            panic!("{retired:?}");
        };
        let model = |m: &str, id| ModelKey {
            module: m.into(),
            stable_id: id,
        };
        assert!(retired.models.contains(&model("sales", 3)));
        assert_eq!(retired.models.len(), 1);
        let field = |m: &str, mid, id| FieldKey {
            model: model(m, mid),
            declared_by: "sales".into(),
            stable_id: id,
        };
        assert!(retired.fields.contains(&field("sales", 1, 2)));
        assert!(retired.fields.contains(&field("contacts", 1, 4)));
        assert_eq!(retired.fields.len(), 2);
    }

    #[test]
    fn a_malformed_lockfile_is_named() {
        let err = retired_ids("sales", "{}").err().map(|e| e.code());
        assert_eq!(err, Some("ZN-M082"));
    }
}
