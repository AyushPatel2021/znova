//! `zn secret` against Postgres 18 (docs/decisions.md 7.6), on a database with the framework
//! migrations applied: `keygen` writes once; without `ZN_KEY_FILE` every database command is
//! `ZN-G840`; `set` reads the value from standard input and never prints it; `list` pages names
//! without values; `delete` removes one and then finds none; a suspended or unknown host is
//! `ZN-C707`; a held tenant is `ZN-H426`; another key file for the same version is `ZN-G846`; before
//! a server start stored the key check every command is `ZN-G864` and stores none; the canary value
//! is in no output and no error; the set and the delete each leave one audit record, the refusals
//! none (docs/decisions.md 7.7).
mod common;

use std::collections::BTreeMap;

use common::{Result, control, database, env, modules};
use zn_cli::{Env, Io};
use zn_sql::Ident;
use zn_sql::query::{Insert, TenantId, Value};

const HOST: &str = "acme.test";
const OLD: &str = "old.test";

/// `zn args` with `input` as standard input.
async fn zn(args: &[&str], env: &Env, input: &[u8]) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        let rest = args.get(1..).unwrap_or_default();
        match zn_cli::secret::run(rest, env, &mut io, &mut &input[..]).await {
            Ok(status) => status,
            Err(e) => {
                let _ = std::io::Write::write_all(&mut err, e.to_string().as_bytes());
                e.status()
            }
        }
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// `env` with `extra` variables.
fn with(env: &Env, extra: &[(&str, &str)]) -> Env {
    let mut vars: BTreeMap<String, String> =
        env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in extra {
        vars.insert((*k).to_owned(), (*v).to_owned());
    }
    Env::new(env.cwd().to_path_buf(), vars)
}

/// A canary drawn at run time: no real secret is ever written anywhere.
fn canary() -> String {
    format!("canary-{}-{}", std::process::id(), std::process::id() % 97)
}

#[test]
fn keygen_set_list_delete_and_the_refusals() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let base = env(&db, &modules())?;
        let config = zn_server::config::Config::from_vars(|k| base.var(k))?;
        zn_server::migrate::run(db.owner_url(), &zn_server::migrate::lists(&config)?).await?;
        let control = control(&base).await?;
        let acme = control.create_tenant_with_host("Acme", HOST).await?;
        control.create_tenant_with_host("Old", OLD).await?;
        // Its audit head, which `zn tenant create`'s install run makes (docs/decisions.md 7.7).
        zn_sql::control::Migrator::connect(db.owner_url(), 2000)
            .await?
            .audit_heads(&[acme])
            .await?;
        zn_sql::admin::Admin::connect(db.owner_url())
            .await?
            .script("UPDATE zn_tenant SET status = 'suspended' WHERE name = 'Old'")
            .await?;

        let dir = std::env::temp_dir().join(format!("zn-cli-secret-it-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let key = dir.join("znova.key");
        let other = dir.join("other.key");
        let key_text = key.display().to_string();
        let (status, out, err) = zn(&["secret", "keygen", &key_text], &base, b"").await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let (status, _, err) = zn(&["secret", "keygen", &key_text], &base, b"").await;
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-G857"), "{err}");
        zn_secret::keygen(&other)?;

        // Without ZN_KEY_FILE: refused with its code.
        let (status, _, err) = zn(&["secret", "list", HOST], &base, b"").await;
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-G840"), "{err}");

        let ops = with(&base, &[("ZN_KEY_FILE", &key_text), ("USER", "ops")]);
        let value = canary();
        let set = [
            "secret",
            "set",
            HOST,
            "billing-api",
            "--origins",
            "https://api.example.com",
            "--uses",
            "zn.call,contacts",
        ];

        let laptop = with(&ops, &[("ZN_KEY_FILE", &other.display().to_string())]);
        refused_until_a_start(&control, &key, &ops, &laptop, &set, &value).await?;
        let (status, out, err) = zn(&set, &ops, format!("{value}\n").as_bytes()).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            out,
            "secret billing-api set for acme.test (origins https://api.example.com; uses \
             zn.call, contacts)\n"
        );
        let (status, out, err) = zn(&["secret", "list", HOST, "--json"], &ops, b"").await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let page: serde_json::Value = serde_json::from_str(&out)?;
        assert_eq!(page["secrets"][0]["name"], "billing-api");
        assert_eq!(
            page["secrets"][0]["origins"][0],
            "https://api.example.com:443"
        );
        assert_eq!(page["secrets"][0]["uses"][1], "zn.call");
        assert!(
            page["secrets"][0]["set_by"]
                .as_str()
                .is_some_and(|b| b.starts_with("ops on ")),
            "{page}"
        );
        assert!(!out.contains(&value));
        // The value stored is the one read, without its newline.
        let pool = zn_sql::Db::connect(&zn_sql::DbConfig::requests(db.app_url())).await?;
        assert_eq!(stored(&pool, &config, &key, acme).await?, value.as_bytes());

        // Refusals: a value too large, a suspended or unknown host, another key file.
        let big = vec![b'a'; 8193];
        let (status, _, err) = zn(&set, &ops, &big).await;
        assert!(status == 1 && err.starts_with("ZN-G855"), "{err}");
        for host in [OLD, "nobody.test"] {
            let (status, _, err) = zn(&["secret", "list", host], &ops, b"").await;
            assert!(status == 1 && err.starts_with("ZN-C707"), "{host}: {err}");
        }
        let wrong = with(&ops, &[("ZN_KEY_FILE", &other.display().to_string())]);
        let (status, _, err) = zn(&["secret", "list", HOST], &wrong, b"").await;
        assert!(status == 1 && err.starts_with("ZN-G846"), "{err}");

        // Delete, then nothing to delete.
        let (status, out, err) = zn(&["secret", "delete", HOST, "billing-api"], &ops, b"").await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let (status, _, err) = zn(&["secret", "delete", HOST, "billing-api"], &ops, b"").await;
        assert!(status == 1 && err.starts_with("ZN-G859"), "{err}");
        let (_, out, _) = zn(&["secret", "list", HOST], &ops, b"").await;
        assert_eq!(out, "no secrets for acme.test\n");
        // One audit record for the set and one for the delete; the refusals wrote none.
        let (status, out, err) = common::zn(&["audit", "verify", "--tenant", HOST], &ops).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            out,
            format!("tenant {}: holds: 2 record(s), seq 1 to 2\n", acme.0)
        );

        // A held tenant is refused like on every channel.
        hold(&pool, acme).await?;
        let (status, out, err) = zn(&set, &ops, value.as_bytes()).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.starts_with("ZN-H426"), "{err}");
        assert!(!err.contains(&value), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    })?
}

/// Holds `tenant` as an install run that could not move its data would.
async fn hold(db: &zn_sql::Db, tenant: TenantId) -> Result {
    let tx = db.begin(tenant).await?;
    tx.insert(&Insert {
        tenant,
        table: Ident::new("zn_tenant_hold")?,
        alias: Ident::new("zn_tenant_hold")?,
        columns: vec![Ident::new("code")?, Ident::new("message")?],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Text("ZN-M090".into())),
            Some(Value::Text("refused".into())),
        ]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The value of `billing-api` as stored for `tenant`, opened with the key file at `key`.
async fn stored(
    pool: &zn_sql::Db,
    config: &zn_server::config::Config,
    key: &std::path::Path,
    tenant: TenantId,
) -> Result<Vec<u8>> {
    let mut wave = zn_sql::Wave::new();
    let at = wave.push(zn_sql::Item::Fixed(zn_sql::secret::fetch(
        tenant,
        &["billing-api".to_owned()],
    )));
    let answers = pool
        .write(
            tenant,
            zn_sql::Opening::default(),
            wave,
            zn_sql::End::Commit,
        )
        .await?;
    let rows = zn_sql::secret::fetched(answers.get(at))?;
    let control = zn_sql::control::Control::connect(&config.control_database_url).await?;
    let settings = zn_secret::Settings {
        key_file: Some(key.to_path_buf()),
        ..zn_secret::Settings::default()
    };
    let keys = zn_secret::Keys::start_verified(&settings, &control).await?;
    let row = rows.first().ok_or("no stored row")?;
    Ok(zn_secret::store::open(keys.master()?, tenant, row)?
        .expose()
        .to_vec())
}

// ── the key check is the server start's | review 2026-12-18b ──
/// Before any server start stored the key check, every command refuses (`ZN-G864`) and stores
/// none, whatever key file it runs with (`laptop`'s is not the deployment's); then the start's path
/// (`zn_server` loads the key, then `Keys::checked`) stores the check of `key`.
async fn refused_until_a_start(
    control: &zn_sql::control::Control,
    key: &std::path::Path,
    ops: &Env,
    laptop: &Env,
    set: &[&str],
    value: &str,
) -> Result {
    for (args, env) in [
        (set, laptop),
        (&["secret", "list", HOST][..], laptop),
        (&["secret", "delete", HOST, "billing-api"][..], ops),
        (set, ops),
    ] {
        let (status, out, err) = zn(args, env, value.as_bytes()).await;
        assert_eq!((status, out.as_str()), (1, ""), "{args:?}");
        assert!(err.starts_with("ZN-G864"), "{args:?}: {err}");
        assert!(err.contains("start the server once"), "{err}");
        assert!(!err.contains(value), "{err}");
    }
    assert_eq!(
        control.stored_secret_check().await?,
        None,
        "no check stored"
    );
    // The server's start stores it (`zn_server` loads, then `Keys::checked`).
    let settings = zn_secret::Settings {
        key_file: Some(key.to_path_buf()),
        ..zn_secret::Settings::default()
    };
    let started = zn_secret::Keys::checked(zn_secret::Keys::load(&settings)?, control).await?;
    assert_eq!(started.state(), "ready");
    assert!(control.stored_secret_check().await?.is_some());
    Ok(())
}
