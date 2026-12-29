//! `zn build [dir...] [zn-build options]`: the SDK's compiler, `zn-build`, on the pinned Node.js
//! ([`crate::node`]). Every argument after the first module folder goes to zn-build unchanged, more
//! folders included, which zn-build builds in dependency order (relative to the working folder, which
//! Node.js runs in); its options and help text live in `packages/sdk/src/cli/build.ts`; its output and
//! exit status are passed on.

use crate::error::CliError;
use crate::{Env, Io, node};

/// `zn build`.
///
/// # Errors
/// `ZN-C704` (no Node.js or SDK), `ZN-C705` (it could not start or was killed), `ZN-C710`.
pub fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let (dir, pass) = match rest.split_first() {
        Some((first, pass)) if !first.starts_with('-') => (first.clone(), pass),
        _ => (".".to_owned(), rest),
    };
    let folder = env.path(&dir);
    let script = node::sdk_script("zn-build.ts")?;
    let binary = node::binary(env, &script)?;
    let mut args = vec![folder.display().to_string()];
    args.extend(pass.iter().cloned());
    let out = node::run(env, &binary, &script, &args)?;
    io.out.write_all(&out.stdout)?;
    io.err.write_all(&out.stderr)?;
    node::status("zn-build", &out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::tests::{Scratch, zn};

    fn repo() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The variables Node.js needs, with the build cache off: a test never writes into the real
    /// `~/.cache`.
    fn vars() -> Vec<(&'static str, String)> {
        let mut vars: Vec<(&'static str, String)> = ["PATH", "HOME", "NVM_DIR"]
            .into_iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k, v)))
            .collect();
        vars.push(("ZN_BUILD_CACHE", "off".to_owned()));
        vars
    }

    #[test]
    fn builds_a_module_and_passes_options_and_failures_through() {
        let vars = vars();
        let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        // A copy of the repository's base module, built frozen: its lockfile must not change.
        let s = Scratch::new("build");
        let root = repo();
        let dir = s.path().join("modules/base");
        if let Err(e) = std::fs::create_dir_all(s.path().join("modules")) {
            panic!("{e}");
        }
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg(root.join("modules/base"))
            .arg(&dir)
            .status();
        assert!(copied.is_ok_and(|s| s.success()));
        // The SDK is found from the module upwards: link the repository's packages next to it.
        let linked = std::os::unix::fs::symlink(root.join("packages"), s.path().join("packages"));
        assert!(linked.is_ok());
        assert!(std::fs::copy(root.join(".nvmrc"), s.path().join(".nvmrc")).is_ok());
        let linked =
            std::os::unix::fs::symlink(root.join("node_modules"), s.path().join("node_modules"));
        assert!(linked.is_ok());
        let (status, out, err) = zn(&["build", "modules/base", "--frozen"], s.path(), &vars);
        assert_eq!(status, 0, "{out}{err}");
        assert!(out.contains("wrote"), "{out}");
        let (status, _, err) = zn(
            &["build", "modules/base", "--no-such-option"],
            s.path(),
            &vars,
        );
        assert_ne!(status, 0);
        assert_ne!(err, "");
        let (status, _, err) = zn(&["build"], &dir, &[]);
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-C704"), "{err}");
        // zn-build's limits on each definition reach the sandbox through zn: base holds more than
        // 5 values in a definition, and a depth above the stack-safe maximum is refused.
        let mut limited = vars.clone();
        limited.push(("ZN_BUILD_DEFINITION_NODES", "5"));
        let (status, out, err) = zn(&["build", "modules/base", "--frozen"], s.path(), &limited);
        assert_ne!(status, 0, "{out}");
        assert!(
            err.contains("ZN-M036") && err.contains("holds more than 5 values"),
            "{err}"
        );
        let mut limited = vars.clone();
        limited.push(("ZN_BUILD_DEFINITION_DEPTH", "1001"));
        let (status, out, err) = zn(&["build", "modules/base", "--frozen"], s.path(), &limited);
        assert_ne!(status, 0, "{out}");
        assert!(
            err.contains("ZN-M036: ZN_BUILD_DEFINITION_DEPTH is \"1001\""),
            "{err}"
        );
        // zn-build's own settings reach it too: a cache folder in the scratch folder makes the
        // second build reuse the module, and a setting out of range is refused (ZN-M122).
        let cache = s.path().join("cache").display().to_string();
        let mut cached: Vec<(&str, &str)> = vars
            .iter()
            .copied()
            .filter(|&(k, _)| k != "ZN_BUILD_CACHE")
            .collect();
        cached.push(("ZN_BUILD_CACHE", cache.as_str()));
        for expected in ["wrote", "unchanged"] {
            let (status, out, err) = zn(&["build", "modules/base", "--frozen"], s.path(), &cached);
            assert_eq!(status, 0, "{out}{err}");
            assert!(out.starts_with(expected), "{out}");
        }
        for (name, value) in [
            ("ZN_BUILD_SANDBOXES", "0"),
            ("ZN_BUILD_CHECK_BATCH_FOLDERS", "65"),
            ("ZN_BUILD_CHECK_BATCH_BYTES", "0"),
            ("ZN_BUILD_COPY_BYTES", "0"),
            ("ZN_BUILD_SANDBOX_MS", "999"),
            ("ZN_BUILD_SANDBOX_HEAP_MB", "63"),
            ("ZN_BUILD_RESULT_BYTES", "1"),
            ("ZN_BUILD_CACHE", "relative"),
            ("ZN_BUILD_CHECK_MS", "999"),
            ("ZN_BUILD_CHECK_REQUEST_MS", "99"),
            ("ZN_BUILD_VIEW_MS", "99"),
            ("ZN_BUILD_VIEW_HEAP_MB", "63"),
            ("ZN_BUILD_DATA_ROWS", "0"),
            ("ZN_BUILD_DATA_BYTES", "0"),
            ("ZN_BUILD_CHECK_MEMORY_MB", "1023"),
            ("ZN_BUILD_CHECK_FILE_MS", "60001"),
            ("ZN_BUILD_CHECK_MB_MS", "3600001"),
            ("ZN_BUILD_CHECK_ANSWER_BYTES", "1073741825"),
        ] {
            let mut refused: Vec<(&str, &str)> =
                vars.iter().copied().filter(|&(k, _)| k != name).collect();
            refused.push((name, value));
            let (status, out, err) = zn(&["build", "modules/base", "--frozen"], s.path(), &refused);
            assert_ne!(status, 0, "{out}");
            assert!(
                err.contains(&format!("ZN-M122: {name} is \"{value}\"")),
                "{err}"
            );
        }
    }
}
