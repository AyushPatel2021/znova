//! Built modules for the module commands: the folders named on the command line, plus every module
//! they depend on, looked up by name in each named folder's parent folder (where `zn-build` finds an
//! owner's lockfile too) and then in the folders of `ZN_MODULE_PATH`; ordered so every module comes
//! after the modules it depends on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zn_install::Module;

use crate::error::CliError;

/// The built module in `dir`.
///
/// # Errors
/// `ZN-C702` when `dir` holds no module or it is not built; the executor's `ZN-M076`/`ZN-M072`/
/// `ZN-M082` when its manifest, bundle or lockfile cannot be read.
pub fn load(dir: &Path) -> Result<Module, CliError> {
    if !dir.is_dir() {
        return Err(CliError::Module(format!(
            "{} is not a folder",
            dir.display()
        )));
    }
    zn_install::load_module(dir)?.ok_or_else(|| {
        CliError::Module(format!(
            "{} holds no module: no module.ts and no dist/manifest.json",
            dir.display()
        ))
    })
}

/// `roots` with every module they depend on, directly or not, in dependency order (ties by name).
/// A dependency is looked up as a folder named after it in each root's parent folder, then in each
/// folder of `module_path`, the first built module of that name winning.
///
/// # Errors
/// `ZN-C703` when a dependency is found nowhere or the modules depend on each other in a cycle;
/// `ZN-C702` when two roots are the same module; errors of [`load`].
pub fn with_depends(roots: Vec<Module>, module_path: &[PathBuf]) -> Result<Vec<Module>, CliError> {
    let mut search: Vec<PathBuf> = Vec::new();
    for root in &roots {
        if let Some(parent) = root.dir.parent()
            && !search.iter().any(|p| p == parent)
        {
            search.push(parent.to_path_buf());
        }
    }
    search.extend(module_path.iter().cloned());
    let mut found: BTreeMap<String, Module> = BTreeMap::new();
    for root in roots {
        if let Some(first) = found.get(root.name()) {
            return Err(CliError::Module(format!(
                "module {} is named twice: {} and {}",
                root.name(),
                first.dir.display(),
                root.dir.display()
            )));
        }
        found.insert(root.name().to_owned(), root);
    }
    let mut wanted: Vec<(String, String)> = found
        .values()
        .flat_map(|m| deps(m).map(|d| (d.clone(), m.name().to_owned())))
        .collect();
    while let Some((name, by)) = wanted.pop() {
        if found.contains_key(&name) {
            continue;
        }
        let module = find(&name, &search)?.ok_or_else(|| {
            let folders: Vec<String> = search.iter().map(|p| p.display().to_string()).collect();
            CliError::Depends(format!(
                "{by} depends on {name}, which is not built in any of: {}; build it, or add its \
                 parent folder to ZN_MODULE_PATH",
                folders.join(", ")
            ))
        })?;
        wanted.extend(deps(&module).map(|d| (d.clone(), name.clone())));
        found.insert(name, module);
    }
    order(found)
}

fn deps(module: &Module) -> impl Iterator<Item = &String> {
    module.manifest.module.depends.iter()
}

/// The built module `name` in the first of `search` that has it.
fn find(name: &str, search: &[PathBuf]) -> Result<Option<Module>, CliError> {
    for folder in search {
        let dir = folder.join(name);
        if !dir.is_dir() {
            continue;
        }
        if let Some(module) = zn_install::load_module(&dir)?
            && module.name() == name
        {
            return Ok(Some(module));
        }
    }
    Ok(None)
}

/// Every module after the modules it depends on; ties by name.
fn order(mut left: BTreeMap<String, Module>) -> Result<Vec<Module>, CliError> {
    let mut out: Vec<Module> = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left
            .iter()
            .find(|(_, m)| deps(m).all(|d| out.iter().any(|done| done.name() == d)))
            .map(|(name, _)| name.clone());
        let Some(name) = ready else {
            let names: Vec<&String> = left.keys().collect();
            return Err(CliError::Depends(format!(
                "these modules depend on each other in a cycle: {}",
                names
                    .iter()
                    .map(|n| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        if let Some(module) = left.remove(&name) {
            out.push(module);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
