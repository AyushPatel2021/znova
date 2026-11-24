//! `zn plan` and `zn migrate` against the dev Postgres: a fresh database shows its pending framework
//! migrations and nothing installed; `zn migrate` applies them and installs `modules/`; then nothing
//! is pending.

mod common;

use common::{Result, database, env, modules, zn};
use serde_json::Value;

#[test]
fn plan_then_migrate_then_nothing_is_pending() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;

        let (status, out, err) = zn(&["plan"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(out.starts_with("framework migrations: "), "{out}");
        assert!(out.contains(" pending ("), "a fresh database: {out}");
        assert!(out.contains("installed: nothing"), "{out}");

        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(out.starts_with("framework migrations applied: "), "{out}");

        let (status, out, err) = zn(&["plan", "--json"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let plan: Value = serde_json::from_str(&out)?;
        assert_eq!(plan["framework_pending"], serde_json::json!([]), "{out}");
        assert_eq!(plan["installed"], true, "{out}");
        assert_eq!(plan["steps"], serde_json::json!([]), "{out}");
        let (status, out, _) = zn(&["plan"], &env).await;
        assert_eq!(status, 0);
        assert!(
            out.starts_with("framework migrations: up to date\n"),
            "{out}"
        );
        assert!(out.contains("installed: base "), "{out}");
        Ok(())
    })?
}
