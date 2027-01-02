//! Committing uploads against Postgres 18 as `zn_app` (row-level security forced): a new blob costs 2
//! round trips and the store write, a known one 1 and nothing stored (CLAUDE.md rule 17); the same
//! bytes in two tenants are two blobs and two objects (docs/decisions.md 7.8 "Content address, per
//! tenant"); rejected bytes write no file row; a blob another upload is storing is finished by
//! whichever upload comes second.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zn_files::{Files, FilesError, Meta, Settings, Spooled, StoreKind};
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::files::blobs::{self, FileRow};
use zn_sql::query::{Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{End, Ident, Item, Opening, Wave};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const T1: TenantId = TenantId(1);
const T2: TenantId = TenantId(2);

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn database() -> Result<TestDb> {
    let t = TestDb::new("files", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    for op in zn_sql::files::tables(&role)? {
        owner.script(&op.unit()).await?;
    }
    Ok(t)
}

fn files(name: &str) -> Result<(Temp, Files)> {
    let root = std::env::temp_dir().join(format!("zn-files-commit-{name}-{}", std::process::id()));
    let settings = Settings {
        store: Some(StoreKind::Local {
            dir: root.join("files"),
        }),
        spool_dir: root.join("spool"),
        ..Settings::default()
    };
    let files = Files::open(settings)?.ok_or("no store")?;
    Ok((Temp(root), files))
}

async fn spool(files: &Files, tenant: TenantId, bytes: &[u8]) -> Result<Spooled> {
    let now = Instant::now();
    let mut up = files.begin(files.admit(tenant, 5)?, 1 << 20, now).await?;
    for chunk in bytes.chunks(7) {
        up.push(chunk, now).await?;
    }
    Ok(up.finish().await?)
}

/// A hang guard for [`spool_empties`], never a bound on its time.
const HANG: Duration = Duration::from_secs(60);

/// Waits until no spool file is left: an upload's goes as a blocking step of its own, a little after
/// the upload's end.
async fn spool_empties(files: &Files) -> Result {
    let emptied = tokio::time::timeout(HANG, async {
        while std::fs::read_dir(files.spool_dir())?.next().is_some() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        std::io::Result::Ok(())
    })
    .await;
    emptied.map_err(|_| "a spool file outlived its upload")??;
    Ok(())
}

const META: Meta<'static> = Meta {
    name: "figures.csv",
    served: "text/csv",
    model: "contacts:contact",
    field: "contacts:9",
    created_by: 5,
};

fn object(root: &Path, tenant: TenantId, blob: i64) -> PathBuf {
    root.join("files/t")
        .join(tenant.0.to_string())
        .join(blob.to_string())
}

/// The `columns` of `table`'s rows of `tenant`, by id, as `zn_app`.
async fn rows(
    t: &TestDb,
    tenant: TenantId,
    table: &str,
    columns: &[&str],
) -> Result<Vec<Vec<Option<Value>>>> {
    let alias = Ident::new("t0")?;
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: alias.clone(),
            column: Ident::new(c)?,
        })
    };
    let rows = t
        .db()
        .select(&Select {
            tenant,
            from: TableRef {
                table: Ident::new(table)?,
                alias: alias.clone(),
            },
            columns: columns.iter().map(|c| col(c)).collect::<Result<_>>()?,
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("id")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(1000),
            offset: None,
        })
        .await?;
    Ok(rows)
}

async fn count(t: &TestDb, tenant: TenantId, table: &str) -> Result<usize> {
    Ok(rows(t, tenant, table, &["id"]).await?.len())
}

#[test]
fn a_new_blob_costs_two_round_trips_and_a_known_one_one() -> Result {
    zn_sql::block_on(async {
        let t = database().await?;
        let (tmp, files) = files("budget")?;
        let bytes = b"name,amount\nA,1\n";
        let first = spool(&files, T1, bytes).await?;
        let (stored, sent) = measure(files.commit(t.db(), &first, &META)).await;
        let stored = stored?;
        assert!(!stored.hit);
        assert_eq!(stored.state, "pending");
        Budget {
            statements: 8,
            round_trips: 2,
        }
        .check("a new blob", sent)?;
        assert_eq!(std::fs::read(object(&tmp.0, T1, stored.blob))?, bytes);
        drop(first);
        // The same bytes again, as another user and another name: one round trip, nothing stored.
        let again = spool(&files, T1, bytes).await?;
        let meta = Meta {
            name: "copy.txt",
            served: "text/plain",
            created_by: 6,
            ..META
        };
        let (hit, sent) = measure(files.commit(t.db(), &again, &meta)).await;
        let hit = hit?;
        assert!(hit.hit);
        assert_eq!(hit.blob, stored.blob);
        assert_ne!(hit.file, stored.file);
        Budget {
            statements: 4,
            round_trips: 1,
        }
        .check("a known blob", sent)?;
        let s = files.stats();
        assert_eq!((s.hits, s.misses, s.store_puts), (1, 1, 1));
        assert_eq!(count(&t, T1, "zn_blob").await?, 1);
        // Each upload's row keeps its own name and served type; the blob keeps the sniffed one.
        let names = rows(&t, T1, "zn_file", &["name", "type", "created_by"]).await?;
        assert_eq!(
            names,
            [
                vec![
                    Some(Value::Text("figures.csv".into())),
                    Some(Value::Text("text/csv".into())),
                    Some(Value::Int(5))
                ],
                vec![
                    Some(Value::Text("copy.txt".into())),
                    Some(Value::Text("text/plain".into())),
                    Some(Value::Int(6))
                ],
            ]
        );
        let blob = rows(&t, T1, "zn_blob", &["type", "size", "state"]).await?;
        assert_eq!(
            blob,
            [vec![
                Some(Value::Text("text/plain".into())),
                Some(Value::Int(16)),
                Some(Value::Text("pending".into()))
            ]]
        );
        assert_eq!(
            count(&t, T2, "zn_file").await?,
            0,
            "another tenant sees none of it"
        );
        again.remove().await;
        spool_empties(&files).await?;
        files.close();
        Ok(())
    })?
}

#[test]
fn the_same_bytes_in_two_tenants_are_two_blobs_and_two_objects() -> Result {
    zn_sql::block_on(async {
        let t = database().await?;
        let (tmp, files) = files("tenants")?;
        let bytes = b"the same bytes";
        let a = files
            .commit(t.db(), &spool(&files, T1, bytes).await?, &META)
            .await?;
        let b = files
            .commit(t.db(), &spool(&files, T2, bytes).await?, &META)
            .await?;
        assert!(!a.hit && !b.hit, "no deduplication across tenants");
        assert_ne!(a.blob, b.blob);
        assert_eq!(std::fs::read(object(&tmp.0, T1, a.blob))?, bytes);
        assert_eq!(std::fs::read(object(&tmp.0, T2, b.blob))?, bytes);
        assert!(!object(&tmp.0, T2, a.blob).exists());
        assert_eq!(
            (
                count(&t, T1, "zn_blob").await?,
                count(&t, T2, "zn_blob").await?
            ),
            (1, 1)
        );
        files.close();
        Ok(())
    })?
}

#[test]
fn rejected_bytes_write_no_file_row() -> Result {
    zn_sql::block_on(async {
        let t = database().await?;
        let owner = Admin::connect(t.owner_url()).await?;
        let (_tmp, files) = files("rejected")?;
        let bytes = b"judged and refused";
        let first = files
            .commit(t.db(), &spool(&files, T1, bytes).await?, &META)
            .await?;
        owner
            .script(&format!(
                "UPDATE zn_blob SET state = 'rejected', reason = 'infected' WHERE id = {}",
                first.blob
            ))
            .await?;
        let again = files
            .commit(t.db(), &spool(&files, T1, bytes).await?, &META)
            .await;
        assert!(
            matches!(&again, Err(FilesError::Rejected { reason }) if reason == "infected"),
            "{again:?}"
        );
        assert_eq!(count(&t, T1, "zn_file").await?, 1);
        files.close();
        Ok(())
    })?
}

#[test]
fn a_blob_another_upload_is_storing_is_finished_by_this_one() -> Result {
    zn_sql::block_on(async {
        let t = database().await?;
        let owner = Admin::connect(t.owner_url()).await?;
        let (tmp, files) = files("storing")?;
        let bytes = b"in flight elsewhere";
        let spooled = spool(&files, T1, bytes).await?;
        // Another instance reserved these bytes and has not stored them yet.
        let hex: String = spooled.sha256.iter().fold(String::new(), |mut out, b| {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
            out
        });
        owner
            .script(&format!(
                "INSERT INTO zn_blob (tenant_id, sha256, size, type, state) \
                 VALUES (1, '\\x{hex}', {}, 'text/plain', 'storing')",
                bytes.len()
            ))
            .await?;
        let (stored, sent) = measure(files.commit(t.db(), &spooled, &META)).await;
        let stored = stored?;
        assert!(!stored.hit);
        assert_eq!(stored.state, "pending");
        Budget {
            statements: 8,
            round_trips: 2,
        }
        .check("a blob in flight elsewhere", sent)?;
        assert_eq!(std::fs::read(object(&tmp.0, T1, stored.blob))?, bytes);
        files.close();
        Ok(())
    })?
}

#[test]
fn wave_two_writes_the_row_for_a_blob_finished_meanwhile_and_none_for_a_gone_one() -> Result {
    zn_sql::block_on(async {
        let t = database().await?;
        let owner = Admin::connect(t.owner_url()).await?;
        owner
            .script(
                "INSERT INTO zn_blob (tenant_id, sha256, size, type, state) VALUES \
                 (1, '\\x0101010101010101010101010101010101010101010101010101010101010101', 1, 'text/plain', 'pending'), \
                 (1, '\\x0202020202020202020202020202020202020202020202020202020202020202', 1, 'text/plain', 'rejected')",
            )
            .await?;
        let row = FileRow {
            tenant: T1,
            name: "a.txt",
            served: "text/plain",
            model: "contacts:contact",
            field: "contacts:9",
            created_by: 1,
        };
        let run = |blob: i64| {
            let db = t.db().clone();
            async move {
                let mut wave = Wave::new();
                wave.push(Item::Fixed(blobs::stored(blob, &row)));
                let answers = db.write(T1, Opening::default(), wave, End::Commit).await?;
                Ok::<_, Box<dyn Error>>(blobs::found(answers.get(0))?)
            }
        };
        let finished = run(1).await?.ok_or("blob 1")?;
        assert_eq!(finished.state, "pending");
        assert!(
            finished.file.is_some(),
            "the other upload finished it: this one's row is written"
        );
        let rejected = run(2).await?.ok_or("blob 2")?;
        assert_eq!((rejected.state.as_str(), rejected.file), ("rejected", None));
        assert_eq!(run(3).await?, None, "a collected blob gets no row");
        // Another tenant's blob is invisible to tenant 1's statement.
        owner
            .script(
                "INSERT INTO zn_blob (tenant_id, sha256, size, type, state) VALUES \
                 (2, '\\x0303030303030303030303030303030303030303030303030303030303030303', 1, 'text/plain', 'storing')",
            )
            .await?;
        assert_eq!(run(4).await?, None);
        let other = rows(&t, T2, "zn_blob", &["state"]).await?;
        assert_eq!(
            other,
            [vec![Some(Value::Text("storing".into()))]],
            "left as it was"
        );
        assert_eq!(count(&t, T1, "zn_file").await?, 1);
        Ok(())
    })?
}
