//! `zn new module <name> [--depends a,b] [--dir <parent>]` and `zn new model <module>:<entity>
//! [--dir <module folder>]`: the module anatomy of `docs/structure.md` section 3, never overwriting a
//! file. The files are a starting point the author edits; `zn build` then writes the lockfile and
//! `dist/`.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io};

const MODULE_OPTS: &[Opt] = &[Opt::value("depends"), Opt::value("dir")];
const MODEL_OPTS: &[Opt] = &[Opt::value("dir")];

/// `zn new`.
///
/// # Errors
/// `ZN-C701`, `ZN-C706`, `ZN-C710`.
pub fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let (what, rest) = rest.split_first().ok_or_else(|| {
        CliError::Usage("zn new needs module or model; see zn new --help".to_owned())
    })?;
    let written = match what.as_str() {
        "module" => {
            let a = args::parse(rest, MODULE_OPTS, "new module")?;
            a.at_most(1, "new module")?;
            let name = a
                .positional
                .first()
                .ok_or_else(|| CliError::Usage("zn new module needs a name".to_owned()))?;
            let depends: Vec<&str> = a
                .value("depends")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .collect();
            let parent = env.path(a.value("dir").unwrap_or("."));
            new_module(&parent, name, &depends)?
        }
        "model" => {
            let a = args::parse(rest, MODEL_OPTS, "new model")?;
            a.at_most(1, "new model")?;
            let id = a.positional.first().ok_or_else(|| {
                CliError::Usage("zn new model needs <module>:<entity>".to_owned())
            })?;
            let (module, entity) = id.split_once(':').ok_or_else(|| {
                CliError::Usage(format!(
                    "{id:?} is not <module>:<entity>, e.g. sales:order_line"
                ))
            })?;
            let dir = module_dir(env, module, a.value("dir"))?;
            new_model(&dir, module, entity)?
        }
        other => {
            return Err(CliError::Usage(format!(
                "zn new {other:?}: expected module or model"
            )));
        }
    };
    for path in written {
        let shown = path.strip_prefix(env.cwd()).unwrap_or(&path);
        writeln!(io.out, "wrote {}", shown.display())?;
    }
    Ok(0)
}

/// Whether `name` is `snake_case`: a lowercase letter, then lowercase letters and digits, words
/// joined by single underscores.
#[must_use]
pub fn is_snake(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.contains("__")
        && !name.ends_with('_')
}

fn check_name(kind: &str, name: &str) -> Result<(), CliError> {
    if !is_snake(name) {
        return Err(CliError::Scaffold(format!(
            "{kind} name {name:?} is not snake_case (a lowercase letter, then lowercase letters, \
             digits and single underscores)"
        )));
    }
    // The rule `zn check` applies (ZN-E340), so `zn new` never writes a module it would refuse.
    if kind == "module"
        && let Some(prefix) = zn_engine::physical::reserved_module(name)
    {
        return Err(CliError::Scaffold(format!(
            "the module name {name:?} is reserved: its tables would start with {prefix:?}; zn, pg \
             and every name starting with zn_ or pg_ belong to the framework's and Postgres' own \
             tables (ZN-E340)"
        )));
    }
    Ok(())
}

/// `sales_order` as `Sales order`.
fn label(name: &str) -> String {
    let words = name.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_ascii_uppercase().to_string() + chars.as_str()
    })
}

/// `sales_order` as `SalesOrder`.
fn pascal(name: &str) -> String {
    name.split('_')
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

/// Writes `text` to the new file `path`, refusing to replace anything there, a dangling symlink
/// included (the file is created with `create_new`, which never follows one).
fn create(path: &Path, text: &str) -> Result<PathBuf, CliError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CliError::io(parent, &e))?;
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(CliError::Scaffold(format!(
                "{} exists already; nothing was overwritten",
                path.display()
            )));
        }
        Err(e) => return Err(CliError::io(path, &e)),
    };
    file.write_all(text.as_bytes())
        .map_err(|e| CliError::io(path, &e))?;
    Ok(path.to_path_buf())
}

/// `<parent>/<name>/module.ts` and an empty `models/`.
///
/// # Errors
/// `ZN-C706` for a bad name or dependency name, or a folder that exists; `ZN-C710`.
pub fn new_module(parent: &Path, name: &str, depends: &[&str]) -> Result<Vec<PathBuf>, CliError> {
    check_name("module", name)?;
    for d in depends {
        check_name("module", d)?;
    }
    let dir = parent.join(name);
    // symlink_metadata: a dangling symlink is there too.
    if dir.symlink_metadata().is_ok() {
        return Err(CliError::Scaffold(format!(
            "{} exists already; nothing was overwritten",
            dir.display()
        )));
    }
    let depends_line = if depends.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = depends.iter().map(|d| format!("\"{d}\"")).collect();
        format!("  depends: [{}],\n", list.join(", "))
    };
    let title = label(name);
    let text = format!(
        "import {{ defineModule }} from \"@znova/sdk\";\n\n\
         // {title}: say in one line what this module adds and for whom.\n\
         export default defineModule({{\n\
         \x20 name: \"{name}\",\n\
         \x20 version: \"0.1.0\",\n\
         \x20 framework: \"^0.1\",\n\
         \x20 label: \"{title}\",\n\
         \x20 summary: \"{title}\",\n\
         {depends_line}}});\n"
    );
    let module = create(&dir.join("module.ts"), &text)?;
    let models = dir.join("models");
    std::fs::create_dir_all(&models).map_err(|e| CliError::io(&models, &e))?;
    Ok(vec![module, models])
}

/// The folder of module `module` for `zn new model`: `dir` when given, else `./<module>` when it
/// holds a module.ts, else the working folder when its module.ts declares `module`.
fn module_dir(env: &Env, module: &str, dir: Option<&str>) -> Result<PathBuf, CliError> {
    if let Some(d) = dir {
        return Ok(env.path(d));
    }
    let nested = env.path(module);
    if nested.join("module.ts").is_file() {
        return Ok(nested);
    }
    let here = env.cwd().join("module.ts");
    let declares =
        std::fs::read_to_string(&here).is_ok_and(|t| t.contains(&format!("name: \"{module}\"")));
    if declares {
        return Ok(env.cwd().to_path_buf());
    }
    Err(CliError::Scaffold(format!(
        "no module {module} here: neither ./{module}/module.ts nor a module.ts naming it in {}; \
         pass --dir <module folder>",
        env.cwd().display()
    )))
}

/// `models/<entity>.ts` (a `model()` file) and its test, `tests/models/<entity>.test.ts`, in the module folder `dir`.
///
/// # Errors
/// `ZN-C706` for a bad name, a folder without module.ts, or a file that exists; `ZN-C710`.
pub fn new_model(dir: &Path, module: &str, entity: &str) -> Result<Vec<PathBuf>, CliError> {
    check_name("module", module)?;
    check_name("entity", entity)?;
    if !dir.join("module.ts").is_file() {
        return Err(CliError::Scaffold(format!(
            "{} has no module.ts; create the module first (zn new module {module})",
            dir.display()
        )));
    }
    let title = label(entity);
    let model = format!(
        "import {{ f, model }} from \"@znova/sdk\";\n\n\
         export const {pascal} = model(\"{module}:{entity}\", {{\n\
         \x20 label: \"{title}\",\n\
         \x20 help: \"{title}: say in one sentence what one record is\",\n\
         \x20 display: \"name\",\n\
         \x20 order: \"name\",\n\n\
         \x20 fields: {{\n\
         \x20   name: f.string(\"Name\").help(\"Name of the {lower}\").pii(false).required().max(200),\n\
         \x20 }},\n\
         }});\n",
        pascal = pascal(entity),
        lower = title.to_lowercase(),
    );
    let test = format!(
        "import assert from \"node:assert/strict\";\n\
         import {{ test }} from \"node:test\";\n\n\
         // Tests of {module}:{entity}'s sections (computes, defaults, checks and actions), run inside the\n\
         // engine by `zn test` and under node:test by `pnpm test`. Once the model has one, import\n\
         // {{ {pascal} }} from \"../../models/{entity}.ts\" and reach it with checkOf, computeOf or defaultOf from\n\
         // \"@znova/sdk/testing\", and replace this placeholder.\n\
         test(\"{module}:{entity} has no behaviour yet\", () => {{\n\
         \x20 assert.equal(typeof \"{entity}\", \"string\");\n\
         }});\n",
        pascal = pascal(entity),
    );
    let model_path = dir.join("models").join(format!("{entity}.ts"));
    let test_path = dir.join("tests/models").join(format!("{entity}.test.ts"));
    // Both are checked before either is written, so a refusal leaves nothing half done.
    if let Some(taken) = [&model_path, &test_path]
        .into_iter()
        .find(|p| p.symlink_metadata().is_ok())
    {
        return Err(CliError::Scaffold(format!(
            "{} exists already; nothing was overwritten",
            taken.display()
        )));
    }
    Ok(vec![
        create(&model_path, &model)?,
        create(&test_path, &test)?,
    ])
}

#[cfg(test)]
mod tests;
