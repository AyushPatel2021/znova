//! A bridge that waits behind the server (docs/decisions.md 5 "A held bridge", #1083), started as a
//! deployment is: the modules installed through the executor, then served. While the bridge waits,
//! records of the model it extends are made without its required field, also where it refers to them,
//! and a large delete follows its references; after its return a record made without the field is
//! read and sorted page by page, and a new one needs it.

mod common;

use std::collections::HashMap;
use std::time::Duration;

use axum::http::StatusCode;
use axum::middleware::from_fn;
use common::jobs::{quick, worker_of};
use common::settle::holds;
use common::{
    ACME, BETA, Result, Server, app_role, control_role, control_url, err, relaxed_reading,
    test_principal,
};
use serde_json::{Value as Json, json};
use zn_server::cascade::start::Answer;
use zn_server::config::Config;
use zn_server::state::AppState;
use zn_sql::control::Control;
use zn_testkit::TestDb;

const ADA: &str = "7;contacts:user";
const TAG: &str = "contacts:tag";

/// A scratch module path, removed whatever the test's outcome.
struct ModulePath(std::path::PathBuf);

impl Drop for ModulePath {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn module_path(modules: &[Json]) -> Result<ModulePath> {
    let path = ModulePath(std::env::temp_dir().join(format!(
        "zn-server-bridge-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )));
    for module in modules {
        let name = module["module"]["name"].as_str().ok_or("no name")?;
        let dir = path.0.join(name);
        std::fs::create_dir_all(dir.join("dist"))?;
        std::fs::write(dir.join("dist/manifest.json"), module.to_string())?;
        std::fs::write(
            dir.join("schema.lock.json"),
            r#"{"format": 1, "models": {}, "retired_models": [], "extensions": []}"#,
        )?;
    }
    Ok(path)
}

fn text(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text", "pii": false,
           "type": {"kind": "string", "max": 40}, "required": true})
}

fn to(name: &str, id: u32, target: &str, on_delete: &str) -> Json {
    json!({"name": name, "stable_id": id, "label": "Link", "help": "A link",
           "type": {"kind": "ref", "target": target, "on_delete": on_delete}})
}

fn model(id: &str, stable_id: u32, fields: &Json) -> Json {
    json!({"id": id, "stable_id": stable_id, "label": "Record", "help": "A record",
           "fields": fields})
}

/// Module `name` with `models`, which `contacts:user` may do everything with.
fn module(name: &str, depends: &[&str], models: &[Json]) -> Json {
    let access: Vec<Json> = models
        .iter()
        .map(|m| {
            json!({"model": m["id"], "role": "contacts:user", "read": true, "create": true,
                   "update": true, "delete": true})
        })
        .collect();
    json!({"format": 1,
        "module": {"name": name, "version": "1.0.0", "framework": "^0.1", "label": name,
                   "summary": name, "bridge": name == "joined", "depends": depends},
        "models": models, "access": access})
}

fn contacts() -> Json {
    let models = [
        model("contacts:contact", 1, &json!([text("name", 1)])),
        model(TAG, 2, &json!([text("name", 1)])),
    ];
    let mut contacts = module("contacts", &[], &models);
    contacts["roles"] = json!([{"id": "contacts:user", "label": "User", "help": "Works here"}]);
    contacts
}

/// The bridge: a tag gets a required `code` and an `owner` (set null), and a contact has cards
/// (cascade), which have stamps (cascade), and locks (restrict).
fn joined() -> Json {
    let contact = "contacts:contact";
    let models = [
        model(
            "joined:card",
            1,
            &json!([to("contact", 1, contact, "cascade")]),
        ),
        model(
            "joined:stamp",
            2,
            &json!([to("card", 1, "joined:card", "cascade")]),
        ),
        model(
            "joined:lock",
            3,
            &json!([to("contact", 1, contact, "restrict")]),
        ),
    ];
    let mut joined = module("joined", &["contacts", "sales"], &models);
    joined["extensions"] = json!([{"target": TAG, "fields": [
        text("code", 1), to("owner", 2, contact, "set_null")]}]);
    joined
}

fn all() -> [Json; 3] {
    [contacts(), module("sales", &["contacts"], &[]), joined()]
}

fn without() -> [Json; 2] {
    [contacts(), joined()]
}

fn config(db: &TestDb, path: &ModulePath) -> Result<Config> {
    let vars: HashMap<&str, String> = HashMap::from([
        ("ZN_DATABASE_URL", db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", db.owner_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(db)?),
        ("ZN_MODULE_PATH", path.0.display().to_string()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
    ]);
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

/// A start over `modules` on `before`'s database (a fresh one without): migrated, installed for
/// both tenants, and served with what the installation says of the bridges that wait.
async fn start(before: Option<Server>, modules: &[Json]) -> Result<Server> {
    let fresh = before.is_none();
    let (db, known) = match before {
        Some(Server { db, acme, beta, .. }) => (db, Some((acme, beta))),
        None => (TestDb::new("server", "SELECT 1").await?, None),
    };
    let path = module_path(modules)?;
    let config = config(&db, &path)?;
    if fresh {
        let lists = zn_server::migrate::lists(&config)?;
        zn_server::migrate::run(db.owner_url(), &lists).await?;
    }
    let control = Control::connect(&config.control_database_url).await?;
    let (acme, beta) = match known {
        Some(known) => known,
        None => {
            let acme = control.create_tenant("Acme").await?;
            let beta = control.create_tenant("Beta").await?;
            control.add_host(ACME, acme).await?;
            control.add_host(BETA, beta).await?;
            (acme, beta)
        }
    };
    let owner = config.admin_database_url.clone().ok_or("no owner")?;
    // `sales` leaves the module path here, which an operator's run asks for; the start that follows
    // finds it installed.
    let options = zn_install::Options {
        downgrade: true,
        relax_wait: Duration::ZERO,
        ..config.install_options()
    };
    let modules = zn_install::load_path(&config.module_path)?;
    let ran = zn_server::startup::executor(&config, owner.as_str(), db.db().clone())?
        .run(&modules, &[acme, beta], &options)
        .await?;
    assert!(ran.held.is_empty(), "{:?}", ran.held);
    let installed = zn_server::startup::install(&config, &owner, &control, db.db()).await?;
    let state = AppState::with_logic(
        db.db().clone(),
        control,
        installed.registry,
        Duration::from_secs(30),
        std::sync::Arc::new(zn_logic::Runtime::empty()),
        installed.holds,
    );
    state.set_held_keys(installed.held_keys);
    state.set_cascade_schema("public".to_owned());
    zn_server::relaxed::start(&state, &relaxed_reading())
        .await
        .map_err(|e| format!("the relaxed columns: {e}"))?;
    let app = zn_server::app(state.clone(), Duration::from_secs(10), 64 * 1024, |r| {
        r.layer(from_fn(test_principal))
    });
    Ok(Server {
        db,
        app,
        state,
        acme,
        beta,
    })
}

async fn make(s: &Server, model: &str, values: &Json) -> Result<(StatusCode, Json)> {
    s.post(ACME, ADA, model, "records", &json!({ "values": values }))
        .await
}

/// The ids and codes of every tag by code, in pages of two.
async fn by_code(s: &Server, desc: bool) -> Result<Vec<(i64, Option<String>)>> {
    let mut body =
        json!({"order": [{"field": "code", "desc": desc}], "fields": ["code"], "limit": 2});
    let mut all = Vec::new();
    for _ in 0..10 {
        let (status, page) = s.post(ACME, ADA, TAG, "search", &body).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        for r in page["records"].as_array().ok_or("no records")? {
            let code = r["code"].as_str().map(str::to_owned);
            all.push((r["id"].as_i64().ok_or("no id")?, code));
        }
        match &page["next"] {
            Json::String(next) => body["after"] = json!(next),
            _ => return Ok(all),
        }
    }
    Err("the pages never end".into())
}

#[test]
fn a_held_bridge_never_stops_a_create() -> Result {
    zn_sql::block_on(async {
        let s = start(None, &all()).await?;
        let refused = make(&s, TAG, &json!({"name": "early"})).await?;
        let missing = (
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-H410",
            Some("/values/code"),
        );
        assert_eq!(err(&refused), missing, "{}", refused.1);
        let mut want = Vec::new();
        for code in ["b", "a"] {
            let values = json!({"name": "first", "code": code});
            let id = s.create(ACME, ADA, TAG, &values).await?;
            want.push((id, Some(code.to_owned())));
        }
        want.reverse();

        let s = start(Some(s), &without()).await?;
        for name in ["one", "two", "three"] {
            let id = s.create(ACME, ADA, TAG, &json!({ "name": name })).await?;
            want.push((id, None));
        }
        let unknown = make(&s, TAG, &json!({"name": "x", "code": "c"})).await?;
        assert_eq!(err(&unknown).1, "ZN-H407", "{}", unknown.1);

        let s = start(Some(s), &all()).await?;
        let refused = make(&s, TAG, &json!({"name": "late"})).await?;
        assert_eq!(err(&refused), missing, "{}", refused.1);
        // Each record once in the sorted pages, the ones without a code too.
        let up = by_code(&s, false).await?;
        let codes = |of: &[(i64, Option<String>)]| -> Vec<Option<String>> {
            of.iter().map(|(_, c)| c.clone()).collect()
        };
        let mut sorted = up.clone();
        sorted.sort();
        want.sort();
        assert_eq!(sorted, want);
        let held: Vec<Option<String>> = codes(&up).into_iter().flatten().map(Some).collect();
        assert_eq!(held, [Some("a".to_owned()), Some("b".to_owned())]);
        let mut down = by_code(&s, true).await?;
        down.sort();
        assert_eq!(down, want);
        // One of them is read and written as any record, and gets its code.
        let (id, _) = *want.iter().find(|(_, c)| c.is_none()).ok_or("one")?;
        let (_, read) = s.get(ACME, ADA, TAG, id).await?;
        assert_eq!(read["record"]["code"], Json::Null, "{read}");
        let body = json!({"version": 1, "values": {"code": "z"}});
        let (status, now) = s.patch(ACME, ADA, TAG, id, &body).await?;
        assert_eq!(
            (status, &now["record"]["code"]),
            (StatusCode::OK, &json!("z")),
            "{now}"
        );
        Ok(())
    })?
}

/// A contact with a tag it owns, a card with a stamp, and with a lock when `locked`, made while
/// the bridge is active; its id.
async fn referred(s: &Server, name: &str, locked: bool) -> Result<i64> {
    let values = json!({ "name": name });
    let contact = s.create(ACME, ADA, "contacts:contact", &values).await?;
    let tag = json!({"name": name, "code": name, "owner": contact});
    s.create(ACME, ADA, TAG, &tag).await?;
    let to = json!({ "contact": contact });
    let card = s.create(ACME, ADA, "joined:card", &to).await?;
    s.create(ACME, ADA, "joined:stamp", &json!({ "card": card }))
        .await?;
    if locked {
        s.create(ACME, ADA, "joined:lock", &to).await?;
    }
    Ok(contact)
}

#[test]
fn a_delete_follows_the_references_of_a_bridge_that_waits() -> Result {
    zn_sql::block_on(async {
        let s = start(None, &all()).await?;
        let free = referred(&s, "free", false).await?;
        let locked = referred(&s, "locked", true).await?;
        let large = referred(&s, "large", false).await?;
        let s = start(Some(s), &without()).await?;

        let refused = s.delete(ACME, ADA, "contacts:contact", locked).await?;
        assert_eq!(err(&refused).1, "ZN-H417", "{}", refused.1);
        let (status, said) = s.delete(ACME, ADA, "contacts:contact", free).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
        for cond in [
            "(SELECT count(*) = 1 FROM contacts_tag WHERE name = 'free' AND owner IS NULL)",
            "(SELECT count(*) = 2 FROM joined_card)",
            "(SELECT count(*) = 2 FROM joined_stamp)",
        ] {
            assert!(holds(&s, cond).await, "{cond}");
        }

        // A delete job expects the keys the database holds, and walks on through the held models.
        let worker = worker_of(&s, quick()).await?;
        let contact = s.state.registry().model("contacts:contact");
        let root = contact.ok_or("no contact")?.handle();
        let tx = s.db.db().begin(s.acme).await?;
        let answer = zn_server::cascade::start::start(&s.state, &tx, root, &[large], Some(7)).await;
        let id = match answer.map_err(|e| e.message)? {
            Answer::Started(id) => id,
            Answer::Refused(r) => {
                let e = r.settle(&s.state, tx).await;
                return Err(format!("refused: {} {}", e.code, e.message).into());
            }
        };
        tx.commit().await?;
        let checking = format!("(SELECT state = 'checking' FROM zn_cascade WHERE id = {id})");
        let mut passes = 0;
        while !holds(&s, &checking).await {
            passes += 1;
            assert!(passes < 100, "the job never reached its checks");
            s.owner("UPDATE zn_job SET run_at = now() WHERE state = 'ready'")
                .await?;
            worker.pass(s.acme).await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for (table, rows) in [
            ("contacts_contact", 1),
            ("joined_card", 1),
            ("joined_stamp", 1),
        ] {
            let cond = format!(
                "(SELECT count(*) = {rows} FROM zn_cascade_work WHERE job = {id} AND model = '{table}')"
            );
            assert!(holds(&s, &cond).await, "{cond}");
        }
        Ok(())
    })?
}
