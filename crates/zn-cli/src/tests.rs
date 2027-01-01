//! Shared helpers of the unit tests (scratch folders, built fixture modules) and the dispatch tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

use crate::{Env, Io};

/// A scratch folder, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zn-cli-unit-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            panic!("{}: {e}", dir.display());
        }
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The manifest of a module without models.
pub fn manifest(name: &str, depends: &[&str]) -> Value {
    json!({"format": 1, "module": {"name": name, "version": "1.0.0", "framework": "^0.1",
        "label": "Fixture", "summary": "A fixture module", "depends": depends}})
}

/// Writes `manifest` as the built module `<root>/<folder>` (and `logic` as its bundle).
pub fn write_module(root: &Path, folder: &str, manifest: &Value, logic: Option<&str>) -> PathBuf {
    let dir = root.join(folder);
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join("dist"))?;
        std::fs::write(dir.join("module.ts"), "")?;
        std::fs::write(dir.join("dist/manifest.json"), format!("{manifest:#}\n"))?;
        if let Some(text) = logic {
            std::fs::write(dir.join("dist/logic.js"), text)?;
        }
        Ok(())
    };
    if let Err(e) = write() {
        panic!("{}: {e}", dir.display());
    }
    dir
}

/// Runs `zn args` in `cwd` with `vars`; returns the status, stdout and stderr.
pub fn zn(args: &[&str], cwd: &Path, vars: &[(&str, &str)]) -> (u8, String, String) {
    let env = Env::new(
        cwd.to_path_buf(),
        vars.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    );
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = match zn_sql::block_on(async {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        crate::run(&args, &env, &mut io).await
    }) {
        Ok(s) => s,
        Err(e) => panic!("{e}"),
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

#[test]
fn help_for_every_command() {
    let dir = Scratch::new("help");
    let (status, out, _) = zn(&[], dir.path(), &[]);
    assert_eq!((status, out.as_str()), (0, crate::help::MAIN));
    for (args, text) in [
        (&["help"][..], crate::help::MAIN),
        (&["--help"], crate::help::MAIN),
        (&["help", "check"], crate::help::CHECK),
        (&["new", "--help"], crate::help::NEW),
        (&["build", "-h"], crate::help::BUILD),
        (&["check", "--help"], crate::help::CHECK),
        (&["test", "--help"], crate::help::TEST),
        (&["plan", "--help"], crate::help::PLAN),
        (&["migrate", "--help"], crate::help::MIGRATE),
        (&["serve", "--help"], crate::help::SERVE),
        (&["tenant", "create", "--help"], crate::help::TENANT),
        (&["help", "help"], crate::help::MAIN),
        (&["jobs", "requeue", "--help"], crate::help::JOBS),
        (&["help", "jobs"], crate::help::JOBS),
    ] {
        let (status, out, err) = zn(args, dir.path(), &[]);
        assert_eq!(
            (status, out.as_str(), err.as_str()),
            (0, text, ""),
            "{args:?}"
        );
    }
}

#[test]
fn unknown_commands_are_usage_errors() {
    let dir = Scratch::new("unknown");
    for args in [
        &["frobnicate"][..],
        &["help", "frobnicate"],
        &["frobnicate", "--help"],
    ] {
        let (status, out, err) = zn(args, dir.path(), &[]);
        assert_eq!(status, 2, "{args:?}");
        assert_eq!(out, "");
        assert!(
            err.starts_with("ZN-C701: unknown command \"frobnicate\""),
            "{err}"
        );
    }
}

#[test]
fn module_path_resolves_against_the_working_folder() {
    let env = Env::new(
        PathBuf::from("/w"),
        [("ZN_MODULE_PATH".to_owned(), "a::/b".to_owned())]
            .into_iter()
            .collect(),
    );
    assert_eq!(
        env.module_path(),
        [PathBuf::from("/w/a"), PathBuf::from("/b")]
    );
    assert_eq!(env.cwd(), Path::new("/w"));
    assert_eq!(Env::default().module_path(), Vec::<PathBuf>::new());
    assert!(Env::from_process().is_ok());
}

#[test]
fn migrate_refuses_page_rows_out_of_range_before_connecting() {
    let dir = Scratch::new("pagerows");
    // Nothing listens on these: a run that got past the refusal would fail to connect instead.
    let unreachable = "host=/nonexistent-zn-socket user=zn_app dbname=none";
    let mut vars = vec![
        ("ZN_DATABASE_URL", unreachable),
        ("ZN_ADMIN_DATABASE_URL", unreachable),
        ("ZN_CONTROL_DATABASE_URL", unreachable),
        ("ZN_MODULE_PATH", "modules"),
    ];
    for bad in ["0", "10001", "many"] {
        let (status, out, err) = zn(&["migrate", "--page-rows", bad], dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{bad}: {err}");
        assert!(err.starts_with("ZN-M110: "), "{bad}: {err}");
    }
    vars.push(("ZN_INSTALL_PAGE_ROWS", "10001"));
    let (status, _, err) = zn(&["migrate"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        err.starts_with("ZN-H430: ZN_INSTALL_PAGE_ROWS: ZN-M110: "),
        "{err}"
    );
}

#[test]
fn migrate_refuses_a_compute_deadline_out_of_range_before_connecting() {
    let dir = Scratch::new("computems");
    // Nothing listens on these: a run that got past the refusal would fail to connect instead.
    let unreachable = "host=/nonexistent-zn-socket user=zn_app dbname=none";
    let mut vars = vec![
        ("ZN_DATABASE_URL", unreachable),
        ("ZN_ADMIN_DATABASE_URL", unreachable),
        ("ZN_CONTROL_DATABASE_URL", unreachable),
        ("ZN_MODULE_PATH", "modules"),
    ];
    for bad in ["0", "30001", "slow"] {
        let (status, out, err) = zn(&["migrate", "--compute-ms", bad], dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{bad}: {err}");
        assert!(err.starts_with("ZN-M131: "), "{bad}: {err}");
    }
    for bad in ["86400001", "-1", "soon"] {
        let (status, out, err) = zn(&["migrate", "--cascade-wait-ms", bad], dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{bad}: {err}");
        assert!(err.starts_with("ZN-M102: "), "{bad}: {err}");
    }
    let (status, _, err) = zn(&["migrate", "--cascade-wait-ms", "0"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        !err.starts_with("ZN-M102: ") && !err.starts_with("ZN-H430"),
        "{err}"
    );
    for bad in ["0", "86400001", "soon"] {
        let (status, out, err) = zn(&["migrate", "--lock-wait-ms", bad], dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{bad}: {err}");
        assert!(err.starts_with("ZN-S396: "), "{bad}: {err}");
    }
    // A good flag is accepted: the run gets past every refusal and fails only at the connection.
    let (status, _, err) = zn(&["migrate", "--lock-wait-ms", "1000"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        !err.starts_with("ZN-S396: ") && !err.starts_with("ZN-H430"),
        "{err}"
    );
    // The flag overrides a good variable, and a bad variable is refused even with a good flag.
    vars.push(("ZN_MIGRATION_LOCK_WAIT_MS", "5000"));
    let (status, _, err) = zn(&["migrate", "--lock-wait-ms", "1000"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        !err.starts_with("ZN-S396: ") && !err.starts_with("ZN-H430"),
        "{err}"
    );
    vars.pop();
    vars.push(("ZN_MIGRATION_LOCK_WAIT_MS", "0"));
    let (status, _, err) = zn(&["migrate", "--lock-wait-ms", "1000"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        err.starts_with("ZN-H430: ZN_MIGRATION_LOCK_WAIT_MS: ZN-S396: "),
        "{err}"
    );
    vars.pop();
    vars.push(("ZN_INSTALL_COMPUTE_MS", "0"));
    let (status, _, err) = zn(&["migrate"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        err.starts_with("ZN-H430: ZN_INSTALL_COMPUTE_MS: ZN-M131: "),
        "{err}"
    );
}

#[test]
fn migrate_refuses_a_page_budget_out_of_range_before_connecting() {
    let dir = Scratch::new("pagebudget");
    // Nothing listens on these: a run that got past the refusal would fail to connect instead.
    let unreachable = "host=/nonexistent-zn-socket user=zn_app dbname=none";
    let mut vars = vec![
        ("ZN_DATABASE_URL", unreachable),
        ("ZN_ADMIN_DATABASE_URL", unreachable),
        ("ZN_CONTROL_DATABASE_URL", unreachable),
        ("ZN_MODULE_PATH", "modules"),
    ];
    for bad in ["0", "60001", "slow"] {
        let (status, out, err) = zn(&["migrate", "--page-budget-ms", bad], dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{bad}: {err}");
        assert!(err.starts_with("ZN-M145: "), "{bad}: {err}");
    }
    vars.push(("ZN_INSTALL_PAGE_BUDGET_MS", "60001"));
    let (status, _, err) = zn(&["migrate"], dir.path(), &vars);
    assert_eq!(status, 1, "{err}");
    assert!(
        err.starts_with("ZN-H430: ZN_INSTALL_PAGE_BUDGET_MS: ZN-M145: "),
        "{err}"
    );
}

#[test]
fn commands_that_change_the_schema_need_the_owner_before_connecting() {
    let dir = Scratch::new("noowner");
    // Nothing listens on these, and the owner is not set: refused before any connection.
    let unreachable = "host=/nonexistent-zn-socket user=zn_app dbname=none";
    let vars = vec![
        ("ZN_DATABASE_URL", unreachable),
        ("ZN_CONTROL_DATABASE_URL", unreachable),
        ("ZN_MODULE_PATH", "modules"),
        ("USER", "operator"),
    ];
    for (args, command) in [
        (&["migrate"][..], "zn migrate"),
        (&["plan"], "zn plan"),
        (
            &["tenant", "release", "acme.test", "--reason", "fixed"],
            "zn tenant release",
        ),
    ] {
        let (status, out, err) = zn(args, dir.path(), &vars);
        assert_eq!((status, out.as_str()), (1, ""), "{args:?}: {err}");
        assert!(
            err.starts_with(&format!("ZN-C720: {command} needs ZN_ADMIN_DATABASE_URL")),
            "{args:?}: {err}"
        );
    }
}

/// The binary ends the async runtime by what a run of the server left: a refused `zn serve` waits for
/// nothing, and every other command keeps the runtime's own end.
#[test]
fn only_serve_says_how_the_server_ended() -> Result<(), Box<dyn std::error::Error>> {
    let dir = Scratch::new("ended");
    let env = Env::new(dir.path().to_path_buf(), std::collections::BTreeMap::new());
    let run = |command: &str| {
        let args = vec![command.to_owned()];
        zn_sql::block_on(async {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut io = Io {
                out: &mut out,
                err: &mut err,
            };
            crate::run_to_end(&args, &env, &mut io).await
        })
    };
    assert_eq!(run("serve")?, (1, Some(zn_server::stop::Ended::Starting)));
    assert_eq!(run("help")?, (0, None));
    Ok(())
}
