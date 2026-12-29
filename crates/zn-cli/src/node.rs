//! Node.js and the SDK for the commands that run TypeScript (`zn build`, `zn test`).
//!
//! The SDK's scripts are found from `zn` itself, never from the module folder (a module must not
//! choose the code `zn` runs outside the build's sandbox): upwards from the folder of the `zn` binary,
//! then from the repository `zn` was built in, as `packages/sdk/src/cli/<script>` (this repository)
//! or `node_modules/@znova/sdk/src/cli/<script>` (an installed SDK). The Node.js version is the one
//! pinned in the nearest `.nvmrc` above that script; the binary is `ZN_NODE` when set, else `node` on
//! `PATH` when it is that version, else nvm's copy of it (`$NVM_DIR`, else `~/.nvm`, then
//! `versions/node/v<version>/bin/node`). A `ZN_NODE` of another version is refused: the build's
//! output must not depend on whoever runs it. Without a `.nvmrc`, `node` on `PATH` is used as it is.
//! Node.js gets only the variables in [`NODE_VARS`], so database URLs never reach it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::Env;
use crate::error::CliError;

/// The variables Node.js sees: where it and nvm are, the log level, the module path (zn-build
/// reads extended models' owners from it), zn-build's limits on each definition, its own bounds
/// (sandboxes at once, parser batches, the copy limit, the sandbox's time, heap and result, the
/// parser's time per folder and per compiler request, a view parse's time and heap) and its build cache folder (`ZN_BUILD_CACHE`,
/// by default under `XDG_CACHE_HOME`, else `HOME`).
pub const NODE_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "NVM_DIR",
    "ZN_NODE",
    "ZN_LOG",
    "ZN_MODULE_PATH",
    "TMPDIR",
    "ZN_BUILD_DEFINITION_DEPTH",
    "ZN_BUILD_DEFINITION_NODES",
    "ZN_BUILD_SANDBOXES",
    "ZN_BUILD_CHECK_BATCH_FOLDERS",
    "ZN_BUILD_CHECK_BATCH_BYTES",
    "ZN_BUILD_COPY_BYTES",
    "ZN_BUILD_SANDBOX_MS",
    "ZN_BUILD_SANDBOX_HEAP_MB",
    "ZN_BUILD_RESULT_BYTES",
    "ZN_BUILD_CACHE",
    "XDG_CACHE_HOME",
    "ZN_BUILD_CHECK_MS",
    "ZN_BUILD_CHECK_REQUEST_MS",
    "ZN_BUILD_VIEW_MS",
    "ZN_BUILD_VIEW_HEAP_MB",
    "ZN_BUILD_DATA_ROWS",
    "ZN_BUILD_DATA_BYTES",
    "ZN_BUILD_CHECK_MEMORY_MB",
    "ZN_BUILD_CHECK_FILE_MS",
    "ZN_BUILD_CHECK_MB_MS",
    "ZN_BUILD_CHECK_ANSWER_BYTES",
];

/// Where the SDK is looked for: the folder of the running `zn`, then, in a debug build only, the
/// repository it was built in.
#[must_use]
pub fn roots() -> Vec<PathBuf> {
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut roots: Vec<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .into_iter()
        .collect();
    #[cfg(debug_assertions)]
    roots.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    roots
}

/// The folders searched above `start`: up to and including the first that holds `.nvmrc` or
/// `package.json` (a project root), never the file system root or the temporary folder.
fn search_from(start: &Path) -> Vec<&Path> {
    let temp = std::env::temp_dir();
    let mut out = Vec::new();
    for dir in start.ancestors() {
        if dir.parent().is_none() || dir == temp {
            break;
        }
        out.push(dir);
        if dir.join(".nvmrc").is_file() || dir.join("package.json").is_file() {
            break;
        }
    }
    out
}

/// The SDK script `script` (`zn-build.ts`) of this `zn` ([`roots`]).
///
/// # Errors
/// `ZN-C704` when no root has the SDK.
pub fn sdk_script(script: &str) -> Result<PathBuf, CliError> {
    sdk_script_from(&roots(), script)
}

/// The SDK script `script` in or above the first of `starts` that has it.
///
/// # Errors
/// `ZN-C704` when none has.
pub fn sdk_script_from(starts: &[PathBuf], script: &str) -> Result<PathBuf, CliError> {
    for start in starts {
        for dir in search_from(start) {
            for candidate in [
                dir.join("packages/sdk/src/cli").join(script),
                dir.join("node_modules/@znova/sdk/src/cli").join(script),
            ] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    let starts: Vec<String> = starts.iter().map(|s| s.display().to_string()).collect();
    Err(CliError::Node(format!(
        "no SDK above {}: expected packages/sdk/src/cli/{script} or \
         node_modules/@znova/sdk/src/cli/{script}; install @znova/sdk (pnpm install) next to zn",
        starts.join(" or ")
    )))
}

/// The Node.js version pinned in the nearest `.nvmrc` above `start` (without a leading `v`).
#[must_use]
pub fn pinned(start: &Path) -> Option<String> {
    start.ancestors().find_map(|dir| {
        let text = std::fs::read_to_string(dir.join(".nvmrc")).ok()?;
        let v = text.trim().trim_start_matches('v').to_owned();
        (!v.is_empty()).then_some(v)
    })
}

/// The Node.js binary to run the SDK script `sdk` with (the version pinned above it).
///
/// # Errors
/// `ZN-C704` when no binary of the pinned version is found, or `ZN_NODE` is another version.
pub fn binary(env: &Env, sdk: &Path) -> Result<PathBuf, CliError> {
    let version = pinned(sdk);
    if let Some(chosen) = env.var("ZN_NODE") {
        let chosen = env.path(&chosen);
        return match (&version, version_of(&chosen)) {
            (_, None) => Err(CliError::Node(format!(
                "ZN_NODE {} does not run (node --version failed)",
                chosen.display()
            ))),
            (Some(want), Some(found)) if &found != want => Err(CliError::Node(format!(
                "ZN_NODE {} is Node.js {found}; this repository pins {want} (.nvmrc)",
                chosen.display()
            ))),
            _ => Ok(chosen),
        };
    }
    let on_path: Vec<PathBuf> = env
        .var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|p| !p.is_empty())
        .map(|p| Path::new(p).join("node"))
        .filter(|p| p.is_file())
        .collect();
    let Some(want) = version else {
        return on_path.into_iter().next().ok_or_else(|| {
            CliError::Node("no node on PATH; install Node.js or set ZN_NODE".to_owned())
        });
    };
    let nvm = env
        .var("NVM_DIR")
        .map(PathBuf::from)
        .or_else(|| env.var("HOME").map(|h| Path::new(&h).join(".nvm")))
        .map(|d| d.join(format!("versions/node/v{want}/bin/node")));
    on_path
        .into_iter()
        .chain(nvm.filter(|p| p.is_file()))
        .find(|p| version_of(p).as_deref() == Some(want.as_str()))
        .ok_or_else(|| {
            CliError::Node(format!(
                "no Node.js {want} (pinned in .nvmrc) on PATH or in nvm; run nvm install {want}, \
                 or set ZN_NODE to its binary"
            ))
        })
}

/// `node --version` of `binary`, without the leading `v`.
fn version_of(binary: &Path) -> Option<String> {
    let out = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(text.trim().trim_start_matches('v').to_owned())
}

/// Runs `node script args...` in the working folder with only `env`'s [`NODE_VARS`], collecting its
/// output.
///
/// # Errors
/// `ZN-C705` when it cannot start.
pub fn run(env: &Env, node: &Path, script: &Path, args: &[String]) -> Result<Output, CliError> {
    Command::new(node)
        .arg(script)
        .args(args)
        .current_dir(env.cwd())
        .env_clear()
        .envs(env.vars().filter(|(k, _)| NODE_VARS.contains(&k.as_str())))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| CliError::Spawn(format!("{}: {e}", node.display())))
}

/// The exit status of a finished child as ours.
///
/// # Errors
/// `ZN-C705` when a signal ended it.
pub fn status(what: &str, out: &Output) -> Result<u8, CliError> {
    match out.status.code() {
        Some(0) => Ok(0),
        Some(c) => Ok(u8::try_from(c).unwrap_or(1).max(1)),
        None => Err(CliError::Spawn(format!("{what} was ended by a signal"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Scratch;

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn the_sdk_and_the_pin_are_found_upwards() -> Result<(), CliError> {
        let script = sdk_script("zn-build.ts")?;
        assert!(script.ends_with("packages/sdk/src/cli/zn-build.ts"));
        assert!(pinned(&script).is_some_and(|v| v.split('.').count() == 3));
        assert_eq!(
            std::fs::canonicalize(&script)?,
            std::fs::canonicalize(repo().join("packages/sdk/src/cli/zn-build.ts"))?
        );
        let s = Scratch::new("nosdk");
        let e = sdk_script_from(&[s.path().to_path_buf()], "zn-build.ts")
            .err()
            .map(|e| e.code());
        assert_eq!(e, Some("ZN-C704"));
        Ok(())
    }

    #[test]
    fn node_modules_hold_an_installed_sdk_and_nvmrc_may_start_with_v() -> Result<(), CliError> {
        let s = Scratch::new("nm");
        let cli = s.path().join("node_modules/@znova/sdk/src/cli");
        std::fs::create_dir_all(&cli)?;
        std::fs::write(cli.join("zn-build.ts"), "")?;
        std::fs::write(s.path().join(".nvmrc"), "v1.2.3\n")?;
        let module = s.path().join("mods/x");
        std::fs::create_dir_all(&module)?;
        assert_eq!(
            sdk_script_from(&[s.path().join("missing"), module.clone()], "zn-build.ts")?,
            cli.join("zn-build.ts")
        );
        assert_eq!(pinned(&module).as_deref(), Some("1.2.3"));
        Ok(())
    }

    #[test]
    fn a_node_of_another_version_is_refused() {
        let s = Scratch::new("pin");
        if let Err(e) = std::fs::write(s.path().join(".nvmrc"), "0.0.1\n") {
            panic!("{e}");
        }
        let env = |vars: &[(&str, &str)]| {
            Env::new(
                s.path().to_path_buf(),
                vars.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            )
        };
        let path = std::env::var("PATH").unwrap_or_default();
        let e = binary(&env(&[("PATH", &path), ("HOME", "/nonexistent")]), s.path());
        let e = e.err().map_or_else(String::new, |e| e.to_string());
        assert!(e.starts_with("ZN-C704: no Node.js 0.0.1"), "{e}");
        let e = binary(&env(&[("ZN_NODE", "/nonexistent/node")]), s.path());
        let e = e.err().map_or_else(String::new, |e| e.to_string());
        assert!(e.contains("does not run"), "{e}");
        if let Some(node) = path
            .split(':')
            .map(|p| Path::new(p).join("node"))
            .find(|p| p.is_file())
        {
            let node = node.display().to_string();
            let e = binary(&env(&[("ZN_NODE", &node)]), s.path());
            let e = e.err().map_or_else(String::new, |e| e.to_string());
            assert!(e.contains("this repository pins 0.0.1"), "{e}");
        }
        let none = Scratch::new("nopin");
        let e = binary(
            &Env::new(none.path().to_path_buf(), std::collections::BTreeMap::new()),
            none.path(),
        );
        assert_eq!(e.err().map(|e| e.code()), Some("ZN-C704"));
    }

    #[test]
    fn statuses_pass_through() -> Result<(), CliError> {
        let s = Scratch::new("status");
        let env = Env::new(s.path().to_path_buf(), std::collections::BTreeMap::new());
        let sh = Path::new("/bin/sh");
        let out = run(&env, sh, Path::new("-c"), &["exit 3".to_owned()])?;
        assert_eq!(status("sh", &out)?, 3);
        let out = run(&env, sh, Path::new("-c"), &["exit 0".to_owned()])?;
        assert_eq!(status("sh", &out)?, 0);
        let out = run(&env, sh, Path::new("-c"), &["kill -9 $$".to_owned()])?;
        assert_eq!(status("sh", &out).err().map(|e| e.code()), Some("ZN-C705"));
        let e = run(&env, Path::new("/nonexistent/node"), sh, &[]).err();
        assert_eq!(e.map(|e| e.code()), Some("ZN-C705"));
        Ok(())
    }

    #[test]
    fn node_sees_only_the_allowed_variables() -> Result<(), CliError> {
        let s = Scratch::new("vars");
        let vars = [
            ("PATH", "/usr/bin:/bin"),
            ("ZN_LOG", "warn"),
            ("ZN_DATABASE_URL", "host=h user=zn_app"),
            ("ZN_ADMIN_DATABASE_URL", "host=h user=owner"),
        ];
        let env = Env::new(
            s.path().to_path_buf(),
            vars.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        );
        let out = run(
            &env,
            Path::new("/bin/sh"),
            Path::new("-c"),
            &["env".to_owned()],
        )?;
        let seen = String::from_utf8_lossy(&out.stdout);
        assert!(seen.contains("ZN_LOG=warn"), "{seen}");
        assert!(!seen.contains("DATABASE_URL"), "{seen}");
        Ok(())
    }

    #[test]
    fn the_search_stops_at_a_project_root_and_never_reaches_tmp_or_root() -> Result<(), CliError> {
        let s = Scratch::new("stop");
        // An SDK above the project root is not used.
        let cli = s.path().join("packages/sdk/src/cli");
        std::fs::create_dir_all(&cli)?;
        std::fs::write(cli.join("zn-build.ts"), "")?;
        let project = s.path().join("project");
        std::fs::create_dir_all(project.join("sub"))?;
        std::fs::write(project.join("package.json"), "{}")?;
        let sub = project.join("sub");
        let found = search_from(&sub);
        assert_eq!(found, [project.join("sub").as_path(), project.as_path()]);
        let e = sdk_script_from(&[project.join("sub")], "zn-build.ts").err();
        assert_eq!(e.map(|e| e.code()), Some("ZN-C704"));
        assert_eq!(search_from(Path::new("/")), Vec::<&Path>::new());
        let temp = std::env::temp_dir();
        assert_eq!(search_from(&temp), Vec::<&Path>::new());
        Ok(())
    }
}
