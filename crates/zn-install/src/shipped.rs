//! Shipped data (`docs/decisions.md` 5 "Shipped data", format in `docs/structure.md` section 3): the
//! records a module ships in `data/*.json` (always) and `demo/*.json` (with [`crate::Options::demo`]),
//! loaded per tenant after the role records and before recomputes.
//!
//! - [`read`] reads the files of a module folder; [`check::check`] checks them against the target
//!   registry before anything is applied, as zn-build's data check
//!   (`packages/sdk/src/data-check.ts`) does (own models only, never the principal or its role
//!   model; known, writable fields with values in the record API's create encoding; required
//!   fields; stable keys; `$key` references that resolve to earlier records or to files that load
//!   first; unique constraints), and orders them for loading.
//! - [`load::run`] loads them per tenant as a trusted framework write through the write path of
//!   `zn-logic` (static and function defaults, stored computes, logic constraints), recording each key
//!   in `zn_module_data` ([`store`]) with the values last shipped per field. Install creates every
//!   record. Upgrade creates new keys and updates a field only when the shipment changed it and the
//!   tenant has not (its value still is the one last shipped); a key that leaves the files is retired
//!   in `zn_module_data`, its record never deleted; a record the tenant deleted is not created again.
//! - [`record_id`] finds the record a shipped key loaded for a tenant (the `zn` CLI resolves `$key`
//!   values with it).

pub mod check;
pub mod load;
pub mod store;
pub mod value;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value as Json;
use zn_engine::registry::Registry;
use zn_sql::Db;
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Value};

use crate::error::InstallError;
use crate::source::Module;
pub use value::{KeyRef, Shipped};

/// Where a file comes from: `data/` loads always, `demo/` only with the demo flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Data,
    Demo,
}

impl Kind {
    /// The folder name, also stored in `zn_module_data.kind`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Demo => "demo",
        }
    }

    /// The kind a folder or stored name stands for.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "data" => Some(Self::Data),
            "demo" => Some(Self::Demo),
            _ => None,
        }
    }
}

/// A data file as read from a module folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFile {
    pub module: String,
    pub kind: Kind,
    /// The file name, `<entity>.json`.
    pub name: String,
    pub text: String,
}

impl RawFile {
    /// `<module>/<kind>/<name>`, as findings name it.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{}/{}/{}", self.module, self.kind.as_str(), self.name)
    }
}

/// One shipped record: its key, its values, and the JSON they were shipped as (by field name).
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub key: String,
    pub values: BTreeMap<String, Shipped>,
    pub raw: BTreeMap<String, Json>,
}

/// A checked file, ready to load.
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub module: String,
    pub kind: Kind,
    /// The model id, `<module>:<entity>`.
    pub model: String,
    /// `<module>/<kind>/<entity>.json`.
    pub path: String,
    pub records: Vec<Record>,
}

/// What loading shipped data did for one tenant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Loaded {
    pub created: u64,
    /// Records with at least one field written from a changed shipment.
    pub updated: u64,
    /// Fields whose shipment changed but which the tenant had changed, so kept.
    pub kept: u64,
    /// Records not created or not updated: the tenant deleted the record, or a required reference
    /// names a record the tenant deleted.
    pub skipped: u64,
    /// Keys that left the files (their records stay).
    pub retired: u64,
    /// Shipments left unrecorded because a delete job holds a record they change or name (a
    /// record's own change, or a reference field): the tenant is not recorded as up to date, so the
    /// next run ships them again (docs/decisions.md 2.2 "Deletes too big for one request").
    pub waiting: u64,
    /// Settle pages of the load's computes and constraints tried again at half their ids
    /// (docs/decisions.md 2.2 "Settle pages"): many mean `ZN_INSTALL_PAGE_ROWS` is too large.
    pub halvings: u64,
}

impl Loaded {
    pub(crate) fn add(&mut self, other: Self) {
        self.created += other.created;
        self.updated += other.updated;
        self.kept += other.kept;
        self.skipped += other.skipped;
        self.retired += other.retired;
        self.waiting += other.waiting;
        self.halvings += other.halvings;
    }
}

/// The data files of `module`: `data/*.json` and `demo/*.json`, by kind and then name. Other entries
/// of those folders are returned too, so the check names them. Nothing is followed out of the module:
/// the build no longer copies these folders into its sandbox, so this is where a link is caught.
///
/// # Errors
/// `ZN-M076` for a folder or file that cannot be read, and for a `data/` or `demo/` folder, or an
/// entry in one, that is a symbolic link or anything but a regular file or folder (the path only,
/// never what it points to).
pub fn read(module: &Module) -> Result<Vec<RawFile>, InstallError> {
    let mut out = Vec::new();
    for kind in [Kind::Data, Kind::Demo] {
        let dir = module.dir.join(kind.as_str());
        let meta = match std::fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(unreadable(&dir, &e)),
        };
        if meta.file_type().is_symlink() {
            return Err(not_regular(&dir));
        }
        if !meta.is_dir() {
            continue;
        }
        let entries = std::fs::read_dir(&dir).map_err(|e| unreadable(&dir, &e))?;
        let mut files = Vec::new();
        for entry in entries {
            let path = entry.map_err(|e| unreadable(&dir, &e))?.path();
            files.push(path);
        }
        files.sort();
        for path in files {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let meta = std::fs::symlink_metadata(&path).map_err(|e| unreadable(&path, &e))?;
            if !regular(&meta) {
                return Err(not_regular(&path));
            }
            let text = if meta.is_file() {
                std::fs::read_to_string(&path).map_err(|e| unreadable(&path, &e))?
            } else {
                String::new()
            };
            out.push(RawFile {
                module: module.name().to_owned(),
                kind,
                name,
                text,
            });
        }
    }
    Ok(out)
}

fn unreadable(path: &Path, e: &std::io::Error) -> InstallError {
    InstallError::Source {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

/// The record shipped key `key` of `model` (a model id, `base:currency`) loaded for `tenant`; `None`
/// when the tenant has no such key or deleted its record. Runs on `db`, the application role's pool,
/// so row-level security scopes it to the tenant.
///
/// # Errors
/// `ZN-M079` for a model the registry does not know, `ZN-M080` for a database error.
pub async fn record_id(
    db: &Db,
    registry: &Registry,
    tenant: TenantId,
    model: &str,
    key: &str,
) -> Result<Option<i64>, InstallError> {
    let Some(m) = registry.model(model) else {
        return Err(InstallError::Record(format!("no model {model}")));
    };
    let Some(record) = store::find(db, tenant, &m.key.module, m.key.stable_id, key).await? else {
        return Ok(None);
    };
    let id = zn_sql::Ident::new("id").map_err(|e| InstallError::Record(e.to_string()))?;
    let alias = zn_sql::Ident::new("r").map_err(|e| InstallError::Record(e.to_string()))?;
    let col = Col {
        alias: alias.clone(),
        column: id,
    };
    let found = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: m.table.clone(),
                alias,
            },
            columns: vec![col.clone()],
            filter: Cond::Cmp {
                col,
                op: CmpOp::Eq,
                value: Value::Int(record),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await
        .map_err(InstallError::db(format!("reading {model}")))?;
    Ok((!found.is_empty()).then_some(record))
}

// ── Shipped data stays inside the module (review of 2026-12-18) ──

/// A regular folder or file: never a symbolic link, a device, a socket or a pipe. A second hard link
/// is allowed: it cannot reach a file its owner could not copy in, and snapshot tools (`cp -al`,
/// `rsync --link-dest`, a deduplicated store) make them. Left open: the entry swapped for a link
/// between this check and the read, which needs write access to the module folder, and so control of
/// what installs anyway.
fn regular(meta: &std::fs::Metadata) -> bool {
    let kind = meta.file_type();
    !kind.is_symlink() && (kind.is_dir() || kind.is_file())
}

fn not_regular(path: &Path) -> InstallError {
    InstallError::Source {
        path: path.display().to_string(),
        message: "shipped data must be regular files inside the module: a link or a special file is refused"
            .into(),
    }
}
