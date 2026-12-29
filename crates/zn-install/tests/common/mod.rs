//! Shared setup for the executor's database tests: a fresh database with the install framework
//! migrations applied as the owner, built modules written to a scratch module path, and helpers that
//! read and write module rows as `zn_app` (row-level security on).
//!
//! The fixture: module `people` declares the principal (users, roles, companies); module `shop` has
//! items whose stored `total` a logic function computes from `price` and `qty`, and orders whose
//! stored `total` sums their lines (a path through `children`).
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value as Json, json};
use zn_install::bundle::sha256_hex;
use zn_install::{Executor, Module, Options, Outcome};
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{Col, Cond, Dir, Insert, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub const T1: TenantId = TenantId(1);
pub const T2: TenantId = TenantId(2);

/// The logic bundle of `shop`: exact decimals with two digits as `BigInt` cents.
pub const LOGIC: &str = r#"function cents(s) {
  if (s === null) return null;
  const negative = s.startsWith("-");
  const body = negative ? s.slice(1) : s;
  const [whole, fraction = ""] = body.split(".");
  const v = BigInt(whole + (fraction + "00").slice(0, 2));
  return negative ? -v : v;
}
function text(v) {
  const negative = v < 0n;
  const digits = (negative ? -v : v).toString().padStart(3, "0");
  return (negative ? "-" : "") + digits.slice(0, -2) + "." + digits.slice(-2);
}
function present(valid, i) {
  return valid === undefined || ((valid[i >> 3] >> (i & 7)) & 1) === 1;
}
function hog() {
  const kept = [];
  for (;;) kept.push(new Array(1 << 17).fill(kept.length)); // runs into the memory limit
}
function times(batch, factor) {
  const price = batch.cols["price"];
  const qty = batch.cols["qty"];
  const valid = (batch.valid || {})["qty"];
  const total = [];
  for (let i = 0; i < batch.length; i += 1) {
    const p = cents(price[i]);
    if (p === null || !present(valid, i)) { total.push(null); continue; }
    if (price[i] === "13.00") throw new Error("unlucky price");
    if (price[i] === "99.99") for (;;) {} // runs into the call's deadline
    if (price[i] === "77.77" && batch.length > 2) for (;;) {} // only on a page of over 2 rows
    if (price[i] === "66.66" && batch.length > 2) hog(); // out of memory on a page of over 2 rows
    if (price[i] === "55.55") hog(); // out of memory on any page
    total.push(text(p * qty[i] * factor));
  }
  return { cols: { total } };
}
export function itemTotal(batch) { return times(batch, 1n); }
export function itemDouble(batch) { return times(batch, 2n); }
export function orderTotal(batch) {
  const lines = batch.cols["lines"];
  const amounts = lines.cols["amount"];
  const total = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = 0n;
    for (let j = lines.offsets[i]; j < lines.offsets[i + 1]; j += 1) {
      const a = cents(amounts[j]);
      if (a !== null) sum += a;
    }
    total.push(text(sum));
  }
  return { cols: { total } };
}
"#;

pub const EXPORTS: [&str; 3] = ["itemDouble", "itemTotal", "orderTotal"];

fn text(name: &str, id: u32, required: bool) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
           "type": {"kind": "string", "max": 200}, "required": required, "pii": false})
}

fn decimal(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Amount", "help": "Amount",
           "type": {"kind": "decimal", "precision": 12, "scale": 2}})
}

fn computed(name: &str, id: u32, function: &str, depends: &[&str]) -> Json {
    let mut f = decimal(name, id);
    f["compute"] = json!({"function": function, "depends": depends, "store": true});
    f
}

/// Module `people`: companies, roles keyed by role id, users (the principal).
pub fn people() -> Json {
    let mut key = text("key", 1, true);
    key["readonly"] = json!(true);
    json!({"format": 1,
        "module": {"name": "people", "version": "1.0.0", "framework": "^0.1", "label": "People",
                   "summary": "Users and roles"},
        "models": [
            {"id": "people:company", "stable_id": 1, "label": "Company", "help": "A company",
             "display": "name", "fields": [text("name", 1, true)]},
            {"id": "people:role", "stable_id": 2, "label": "Role", "help": "A role users hold",
             "display": "label", "fields": [key, text("label", 2, false)],
             "constraints": [{"kind": "unique", "name": "key_unique", "fields": ["key"],
                              "message": "Each role once"}]},
            {"id": "people:user", "stable_id": 3, "label": "User", "help": "A person who signs in",
             "fields": [
                {"name": "login", "stable_id": 1, "label": "Login", "help": "Sign-in name",
                 "type": {"kind": "email"}, "required": true, "pii": true},
                {"name": "active", "stable_id": 2, "label": "Active", "help": "Can sign in",
                 "type": {"kind": "bool"}, "default": true},
                {"name": "roles", "stable_id": 3, "label": "Roles", "help": "Roles held",
                 "type": {"kind": "ref_many", "target": "people:role"}},
                {"name": "company", "stable_id": 4, "label": "Company", "help": "Current company",
                 "type": {"kind": "ref", "target": "people:company"}},
                {"name": "companies", "stable_id": 5, "label": "Companies", "help": "Companies the user works in",
                 "type": {"kind": "ref_many", "target": "people:company"}}],
             "constraints": [{"kind": "unique", "name": "login_unique", "fields": ["login"],
                              "message": "Each login once"}]}],
        "roles": [{"id": "people:admin", "label": "Administrator", "help": "Manages users"}],
        "principal": {"model": "people:user", "login": "login", "active": "active",
                      "roles": "roles.key", "company": "company", "companies": "companies"}})
}

/// The versions of module `shop` the tests move through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shop {
    /// Items (total = price x qty), orders (total = sum of line amounts), lines; role `shop:user`.
    V1,
    /// Adds the indexed field `item.note` and the model `shop:tag`, relabels `shop:user`, and computes
    /// item totals with `itemDouble` (same bundle).
    V2,
    /// Retires `item.note` and the role `shop:clerk` V2 had.
    V3,
}

/// Module `shop` at `version`.
pub fn shop(version: Shop) -> Json {
    let total_fn = if version == Shop::V1 {
        "itemTotal"
    } else {
        "itemDouble"
    };
    let mut item_fields = vec![
        text("name", 1, true),
        decimal("price", 2),
        json!({"name": "qty", "stable_id": 3, "label": "Quantity", "help": "How many",
               "type": {"kind": "int"}}),
        computed("total", 4, total_fn, &["price", "qty"]),
    ];
    let mut models = vec![];
    let mut roles = vec![json!({"id": "shop:user", "label": "Shop user", "help": "Uses the shop"})];
    if version == Shop::V2 {
        item_fields.push(
            json!({"name": "note", "stable_id": 5, "label": "Note", "help": "A note",
               "type": {"kind": "text"}, "index": true, "pii": false}),
        );
        models.push(
            json!({"id": "shop:tag", "stable_id": 4, "label": "Tag", "help": "A tag",
                           "fields": [text("label", 1, true)]}),
        );
        roles[0]["label"] = json!("Shop staff");
        roles.push(json!({"id": "shop:clerk", "label": "Clerk", "help": "Serves customers"}));
    }
    if version == Shop::V3 {
        roles[0]["label"] = json!("Shop staff");
        models.push(
            json!({"id": "shop:tag", "stable_id": 4, "label": "Tag", "help": "A tag",
                           "fields": [text("label", 1, true)]}),
        );
    }
    let mut all = vec![
        json!({"id": "shop:item", "stable_id": 1, "label": "Item", "help": "Something sold",
               "display": "name", "fields": item_fields}),
        json!({"id": "shop:order", "stable_id": 2, "label": "Order", "help": "An order",
               "display": "number", "fields": [
                   text("number", 1, true),
                   {"name": "lines", "stable_id": 2, "label": "Lines", "help": "Order lines",
                    "type": {"kind": "children", "target": "shop:line", "inverse": "order"}},
                   computed("total", 3, "orderTotal", &["lines.amount"])]}),
        json!({"id": "shop:line", "stable_id": 3, "label": "Line", "help": "An order line",
               "fields": [
                   {"name": "order", "stable_id": 1, "label": "Order", "help": "Its order",
                    "type": {"kind": "ref", "target": "shop:order", "on_delete": "cascade"},
                    "required": true},
                   decimal("amount", 2)]}),
    ];
    all.extend(models);
    let version_text = match version {
        Shop::V1 => "1.0.0",
        Shop::V2 => "1.1.0",
        Shop::V3 => "1.2.0",
    };
    json!({"format": 1,
        "module": {"name": "shop", "version": version_text, "framework": "^0.1", "label": "Shop",
                   "summary": "Items and orders", "depends": ["people"]},
        "models": all,
        "roles": roles,
        "logic": {"file": "dist/logic.js", "sha256": sha256_hex(LOGIC.as_bytes()),
                  "exports": EXPORTS, "files": [{"path": "logic/item.ts", "line": 1}]}})
}

/// The lockfile of `shop` at `version`: V3 records `item.note` as retired.
pub fn shop_lock(version: Shop) -> Json {
    let retired = if version == Shop::V3 {
        json!([{"name": "note", "id": 5}])
    } else {
        json!([])
    };
    json!({"format": 1,
        "models": {"shop:item": {"id": 1, "fields": {}, "retired_fields": retired}},
        "retired_models": [], "extensions": []})
}

/// A lockfile with nothing retired.
pub fn empty_lock() -> Json {
    json!({"format": 1, "models": {}, "retired_models": [], "extensions": []})
}

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A scratch module path, removed on drop.
pub struct ModulePath {
    pub dir: PathBuf,
}

impl ModulePath {
    pub fn new() -> Result<Self> {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-install-test-{}-{n}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// Writes module `manifest` (its `dist/manifest.json`, `dist/logic.js` when `bundle` is given, and
    /// `schema.lock.json` when `lock` is).
    pub fn write(
        &self,
        manifest: &Json,
        bundle: Option<&str>,
        lock: Option<&Json>,
    ) -> Result<PathBuf> {
        let name = manifest["module"]["name"]
            .as_str()
            .ok_or("no module name")?;
        let dir = self.dir.join(name);
        std::fs::create_dir_all(dir.join("dist"))?;
        std::fs::write(
            dir.join("dist/manifest.json"),
            serde_json::to_string_pretty(manifest)?,
        )?;
        if let Some(text) = bundle {
            std::fs::write(dir.join("dist/logic.js"), text)?;
        }
        if let Some(lock) = lock {
            std::fs::write(dir.join("schema.lock.json"), serde_json::to_string(lock)?)?;
        }
        Ok(dir)
    }

    /// Writes `people` and `shop` at `version`, and loads them.
    pub fn shop(&self, version: Shop) -> Result<Vec<Module>> {
        self.write(&people(), None, Some(&empty_lock()))?;
        self.write(&shop(version), Some(LOGIC), Some(&shop_lock(version)))?;
        self.load()
    }

    pub fn load(&self) -> Result<Vec<Module>> {
        Ok(zn_install::load_path(std::slice::from_ref(&self.dir))?)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for ModulePath {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn app_role() -> Result<AppRole> {
    let name = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// A fresh database with the install framework tables, and an executor on it.
pub async fn database() -> Result<(TestDb, Executor)> {
    let t = TestDb::new("install", "SELECT 1").await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in zn_install::framework_migrations(&app_role()?)? {
        m.apply(&migration).await?;
    }
    // The executor writes each tenant's schedule states into the queue's tables, and lists the
    // held tenants through the cross-tenant listing.
    for migration in listings()? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    // T1 and T2 are registered, as a deployment's tenants are: an unregistered tenant is never
    // listed behind a release, so a test of the contract's wait would pass without its rule.
    register(
        &zn_sql::admin::Admin::connect(t.owner_url()).await?,
        &[T1, T2],
    )
    .await?;
    let executor = Executor::new(t.owner_url(), app_role()?, t.db().clone());
    Ok((t, executor))
}

/// Runs the executor for both tenants with default options.
pub async fn run(
    executor: &Executor,
    modules: &[Module],
) -> std::result::Result<Outcome, zn_install::InstallError> {
    executor.run(modules, &[T1, T2], &Options::default()).await
}

fn ident(s: &str) -> Result<Ident> {
    Ok(Ident::new(s)?)
}

/// Inserts rows into `table` for `tenant` as `zn_app`; returns their ids.
pub async fn insert(
    db: &Db,
    tenant: TenantId,
    table: &str,
    columns: &[&str],
    rows: Vec<Vec<Option<Value>>>,
) -> Result<Vec<i64>> {
    let tx = db.begin(tenant).await?;
    let returned = tx
        .insert(&Insert {
            tenant,
            table: ident(table)?,
            alias: ident(table)?,
            columns: columns.iter().map(|c| ident(c)).collect::<Result<_>>()?,
            computed: Vec::new(),
            rows,
            returning: vec![ident("id")?],
            money: Vec::new(),
        })
        .await?;
    tx.commit().await?;
    Ok(returned
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect())
}

/// `columns` of every row of `table` for `tenant`, in id order, as `zn_app`.
pub async fn rows(
    db: &Db,
    tenant: TenantId,
    table: &str,
    columns: &[&str],
) -> Result<Vec<Vec<Option<Value>>>> {
    let alias = ident("t")?;
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: alias.clone(),
            column: ident(c)?,
        })
    };
    Ok(db
        .select(&Select {
            tenant,
            from: TableRef {
                table: ident(table)?,
                alias: alias.clone(),
            },
            columns: columns.iter().map(|c| col(c)).collect::<Result<_>>()?,
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("id")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?)
}

pub fn dec(s: &str) -> Value {
    Value::Decimal(s.to_owned())
}

pub fn txt(s: &str) -> Value {
    Value::Text(s.to_owned())
}

pub fn int(i: i64) -> Value {
    Value::Int(i)
}

/// The lists an install run needs after its own, in the server's order: the queue's tables, the
/// cross-tenant listings that read them, the held tenants' listing (`zn_held_tenants`, read by
/// every run; `sql-0004-held-tenants`), and the audit log (every run makes its partitions and each
/// tenant's head; `sql-0008-audit-log`), the counter table, the delete jobs' listing
/// (`sql-0012-cascade-tenants`), the tenant table with the listing of the tenants behind a
/// release (`sql-0020-behind-tenants`), and the money functions (`sql-0018-money`).
pub fn listings() -> Result<Vec<zn_sql::ddl::FrameworkMigration>> {
    let app = app_role()?;
    let across = std::env::var("ZN_TEST_PG_ACROSS")
        .unwrap_or_else(|_| zn_sql::across::DEFAULT_ACROSS_ROLE.to_owned());
    let across = AppRole::new(Ident::new(&across)?)?;
    let mut out = zn_jobs::framework_migrations(&app)?;
    out.extend(zn_sql::across::framework_migrations(&app, &across)?);
    out.extend(zn_sql::across::held_migrations(&app, &across)?);
    out.extend(zn_sql::audit::framework_migrations(
        &app,
        &audit_role()?,
        zn_sql::partition::Month::now(),
    )?);
    // Shipped data numbers its records (docs/decisions.md 7.17): the counter table.
    out.extend(zn_sql::sequence::framework_migrations(&app)?);
    // Every run that adds a reference into an existing table lists the live delete jobs
    // (docs/decisions.md 5 "The install waits for delete jobs"): `zn_cascade_tenants`.
    out.extend(zn_sql::cascade::tenant_migrations(&app, &across)?);
    // Every run that contracts lists the tenants behind the pending release across the database
    // (docs/decisions.md 5 "A contract waits for every tenant of its release", #849): the server's
    // tenant table, empty unless a test registers its tenants ([`register`]), and the listing.
    out.push(zn_sql::ddl::FrameworkMigration {
        id: TENANT_MIGRATION,
        ops: zn_sql::control::tenant_tables(None)?,
    });
    out.extend(zn_sql::across::behind_migrations(&app, &across)?);
    // The money functions every write of a money field calls (docs/decisions.md 7.20 part 4).
    out.extend(zn_sql::money::framework_migrations(&app)?);
    Ok(out)
}

/// The id the tests give the server's tenant table ([`listings`] and the tests that make it
/// first), so a list applied after another skips it.
pub const TENANT_MIGRATION: &str = "test-0001-tenants";

/// The audit role (`ZN_TEST_PG_AUDIT`, `zn_audit` by default), which owns the audit log's writer.
pub fn audit_role() -> Result<AppRole> {
    let name = std::env::var("ZN_TEST_PG_AUDIT")
        .unwrap_or_else(|_| zn_sql::audit_role::DEFAULT_AUDIT_ROLE.to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// Registers `tenants` in the server's tenant table, which a fresh database leaves empty: only a
/// registered tenant is listed behind a release across the database (#849). Ids are given, so a
/// test's fixed tenant ids are the ones listed. A tenant registered already is kept, and the id
/// sequence moves past the highest id, so a tenant created by name afterwards takes the next one.
pub async fn register(owner: &zn_sql::admin::Admin, tenants: &[TenantId]) -> Result {
    let values: Vec<String> = tenants
        .iter()
        .map(|t| format!("({}, 'tenant {}')", t.0, t.0))
        .collect();
    owner
        .script(&format!(
            "INSERT INTO zn_tenant (id, name) OVERRIDING SYSTEM VALUE VALUES {} ON CONFLICT (id) DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('zn_tenant', 'id'), \
             (SELECT max(id) FROM zn_tenant))",
            values.join(", ")
        ))
        .await?;
    Ok(())
}
