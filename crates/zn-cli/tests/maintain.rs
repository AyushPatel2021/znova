//! `zn maintain` against the dev Postgres (docs/decisions.md 7.7 slice 1), over a test-only
//! partitioned table (`zn_t_log`; the audit log's anchors are tested in `audit.rs`, after `zn
//! migrate`): it makes the current month
//! and `ZN_PARTITIONS_AHEAD` months, reports on stderr only, a second run is up to date, partitions
//! past the retention setting are detached and dropped oldest first, a failed step is reported on
//! stderr and exits 1 with `ZN-C721`, and it needs the owner (`ZN-C720`) and refuses a bad retention
//! or statement setting before connecting (`ZN-M152`, `ZN-M156`).

mod common;

use std::collections::BTreeMap;

use common::{Result, database, env, modules, role, zn};
use zn_cli::{CliError, Env, Io};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::ddl::{AppRole, Column, ColumnType, TableColumn};
use zn_sql::partition::{Keep, Month, Table};

const LOG: Table = Table {
    name: "zn_t_log",
    key: "at",
    primary_key: "zn_t_log__pk",
    key_columns: &["tenant_id", "at"],
    indexes: &[],
    keep: Some(Keep {
        var: "ZN_T_LOG_KEEP_MONTHS",
        default: 120,
        min: 1,
        max: 1200,
    }),
};

fn with(env: &Env, extra: &[(&str, &str)]) -> Env {
    let mut vars: BTreeMap<String, String> =
        env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in extra {
        vars.insert((*k).to_owned(), (*v).to_owned());
    }
    Env::new(env.cwd().to_path_buf(), vars)
}

/// `zn maintain` over [`LOG`]: the exit status, stdout and stderr, as `zn` writes them.
async fn maintain(env: &Env) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        match zn_cli::maintain::run_with(&[LOG], &[], env, &mut io).await {
            Ok(status) => status,
            Err(e) => {
                let _ = std::io::Write::write_fmt(io.err, format_args!("{e}\n"));
                CliError::status(&e)
            }
        }
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

fn column(name: &str, ty: ColumnType) -> Result<TableColumn> {
    Ok(TableColumn::Plain(Column {
        name: Ident::new(name)?,
        ty,
        not_null: true,
        default: None,
    }))
}

#[test]
fn maintain_makes_ahead_reports_on_stderr_and_drops_past_retention() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let app = AppRole::new(Ident::new(&role("ZN_TEST_PG_APP", "zn_app"))?)?;
        let owner = Admin::connect(db.owner_url()).await?;
        let parent = LOG.create(
            vec![
                column("tenant_id", ColumnType::Bigint)?,
                column("at", ColumnType::Timestamptz)?,
            ],
            vec![],
            &app,
        )?;
        owner.script(&parent.unit()).await?;
        let now = Month::now();
        // Two old months, as if made long ago.
        for back in [3, 2] {
            owner
                .script(&LOG.partition(now.minus(back), &app)?.unit())
                .await?;
        }

        let (status, out, err) = maintain(&env).await;
        assert_eq!((status, out.as_str()), (0, ""), "{err}");
        let made: String = (0..=3).map(|i| LOG.partition_name(now.plus(i))).fold(
            String::new(),
            |mut out, name| {
                out.push_str("made partition ");
                out.push_str(&name);
                out.push('\n');
                out
            },
        );
        assert_eq!(err, made, "the default retention keeps the old months");

        let (status, out, err) = maintain(&env).await;
        assert_eq!(
            (status, out.as_str(), err.as_str()),
            (0, "", "partitions: up to date\n")
        );

        // A retention of one month: the two old months go, oldest first, and two more are made.
        let short = with(
            &env,
            &[("ZN_T_LOG_KEEP_MONTHS", "1"), ("ZN_PARTITIONS_AHEAD", "5")],
        );
        let (status, out, err) = maintain(&short).await;
        assert_eq!((status, out.as_str()), (0, ""), "{err}");
        let (old, older) = (
            LOG.partition_name(now.minus(2)),
            LOG.partition_name(now.minus(3)),
        );
        assert_eq!(
            err,
            format!(
                "made partition {}\nmade partition {}\ndetached partition {older}\ndetached \
                 partition {old}\ndropped {older}\ndropped {old}\n",
                LOG.partition_name(now.plus(4)),
                LOG.partition_name(now.plus(5)),
            )
        );

        // A DEFAULT partition holds the table back: the step is reported, then exit 1 with
        // ZN-C721 naming it.
        owner
            .script("CREATE TABLE zn_t_log_default PARTITION OF zn_t_log DEFAULT")
            .await?;
        let (status, out, err) = maintain(&env).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(
            err.starts_with(
                "failed: ZN-M153: partitioned table zn_t_log: zn_t_log_default is a \
                 DEFAULT partition"
            ),
            "{err}"
        );
        assert!(
            err.contains("short: zn_t_log has no partition for the current or the next month\n"),
            "{err}"
        );
        assert!(
            err.contains(
                "ZN-C721: zn maintain: 1 partition step(s) failed, each reported above \
                 (the first: ZN-M153"
            ),
            "{err}"
        );

        refusals(&env).await?;
        owner.script("DROP TABLE zn_t_log").await?;
        before_migrate(&env).await
    })?
}

/// Settings are refused before anything connects; the owner is required.
async fn refusals(env: &Env) -> Result {
    let bad = with(env, &[("ZN_T_LOG_KEEP_MONTHS", "0")]);
    let (status, _, err) = maintain(&bad).await;
    assert_eq!(status, 1);
    assert!(err.starts_with("ZN-M152: ZN_T_LOG_KEEP_MONTHS"), "{err}");
    let statement = with(env, &[("ZN_PARTITION_STATEMENT_MS", "999")]);
    let (status, _, err) = zn(&["maintain"], &statement).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-H430: ZN_PARTITION_STATEMENT_MS: ZN-M156"),
        "{err}"
    );
    let ahead = with(env, &[("ZN_PARTITIONS_AHEAD", "25")]);
    let (status, _, err) = zn(&["maintain"], &ahead).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-H430: ZN_PARTITIONS_AHEAD: ZN-M150"),
        "{err}"
    );
    let vars: BTreeMap<String, String> = env
        .vars()
        .filter(|(k, _)| k.as_str() != "ZN_ADMIN_DATABASE_URL")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let no_owner = Env::new(env.cwd().to_path_buf(), vars);
    let (status, _, err) = zn(&["maintain"], &no_owner).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C720: zn maintain needs ZN_ADMIN_DATABASE_URL"),
        "{err}"
    );
    Ok(())
}

/// The command itself works on the framework's tables: before zn migrate the audit log is missing,
/// which it reports (ZN-M153, a table short of months), and it writes no anchor (ZN-C723).
async fn before_migrate(env: &Env) -> Result {
    let (status, out, err) = zn(&["maintain"], env).await;
    assert_eq!((status, out.as_str()), (1, ""), "{err}");
    assert!(
        err.starts_with(
            "failed: ZN-M153: partitioned table zn_audit: it does not exist (its framework \
                 migration has not run)\nshort: zn_audit has no partition"
        ),
        "{err}"
    );
    assert!(
        err.contains("ZN-C721: zn maintain: 1 partition step(s) failed"),
        "{err}"
    );
    assert!(
        err.contains("ZN-C723: zn maintain wrote 0 audit anchor(s), then stopped: "),
        "{err}"
    );
    assert!(!err.contains("anchors: "), "{err}");
    Ok(())
}
