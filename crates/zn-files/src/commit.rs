//! Committing a spooled upload (docs/decisions.md 7.8 "The upload path", steps 3 to 5; rule 17): wave 1
//! reserves or finds the blob and, when it is stored already, writes the file row (1 round trip, the
//! store untouched); a miss stores the spool file under the blob's key, then wave 2 marks the blob
//! `pending` and writes the file row (1 more round trip). A blob that left between the two waves (the
//! collector took a stalled `storing` row) is tried once more from wave 1.

use std::time::Instant;

use zn_sql::files::blobs::{self, Content, FileRow, Found};
use zn_sql::query::TenantId;
use zn_sql::{Db, End, Item, Opening, Wave};

use crate::error::FilesError;
use crate::store::{BlobId, Key, Source};
use crate::upload::Spooled;
use crate::{Counters, Files};

/// A committed upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The upload's `zn_file` id.
    pub file: i64,
    pub blob: i64,
    /// The blob's state (`pending` for new bytes).
    pub state: String,
    /// The tenant held these bytes already: nothing was stored.
    pub hit: bool,
}

/// What the caller tells about the upload beside its bytes: the `zn_file` row's values.
#[derive(Debug, Clone, Copy)]
pub struct Meta<'a> {
    pub name: &'a str,
    pub served: &'a str,
    pub model: &'a str,
    pub field: &'a str,
    pub created_by: i64,
}

async fn one(db: &Db, tenant: TenantId, item: zn_sql::Fixed) -> Result<Option<Found>, FilesError> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(item));
    let answers = db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
        .map_err(|e| FilesError::Db(e.error))?;
    Ok(blobs::found(answers.get(at))?)
}

fn rejected(found: &Found) -> FilesError {
    FilesError::Rejected {
        reason: found.reason.clone().unwrap_or_else(|| "unknown".to_owned()),
    }
}

impl Files {
    /// Commits `spooled` with `meta` on `db`.
    ///
    /// # Errors
    /// `ZN-F241` when these bytes were rejected before, `ZN-F244` or `ZN-F248` from the store, the
    /// database's own error, or [`FilesError::Raced`] when the blob left twice in a row.
    pub async fn commit(
        &self,
        db: &Db,
        spooled: &Spooled,
        meta: &Meta<'_>,
    ) -> Result<Stored, FilesError> {
        let tenant = spooled.tenant();
        let content = Content {
            sha256: &spooled.sha256,
            size: spooled.len,
            sniffed: spooled.sniffed.mime(),
        };
        let row = FileRow {
            tenant,
            name: meta.name,
            served: meta.served,
            model: meta.model,
            field: meta.field,
            created_by: meta.created_by,
        };
        for _ in 0..2 {
            let Some(found) = one(db, tenant, blobs::reserve(&content, &row)?).await? else {
                return Err(FilesError::Raced);
            };
            if let Some(file) = found.file {
                Counters::add(&self.counters.hits, 1);
                return Ok(Stored {
                    file,
                    blob: found.blob,
                    state: found.state,
                    hit: true,
                });
            }
            if found.state == "rejected" {
                return Err(rejected(&found));
            }
            if found.state != "storing" {
                // Stored, yet no file row: never expected (the insert is unconditional there).
                return Err(FilesError::Raced);
            }
            let started = Instant::now();
            let source = Source {
                path: spooled.held.path(),
                len: spooled.len,
                sha256: &spooled.sha256,
                turns: spooled.held.turns(),
            };
            self.store
                .put(
                    Key::new(tenant, BlobId(found.blob)),
                    source,
                    self.settings.store_timeout,
                )
                .await?;
            Counters::add(&self.counters.store_puts, 1);
            Counters::add(
                &self.counters.store_micros,
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            );
            match one(db, tenant, blobs::stored(found.blob, &row)).await? {
                Some(Found {
                    file: Some(file),
                    blob,
                    state,
                    ..
                }) => {
                    Counters::add(&self.counters.misses, 1);
                    return Ok(Stored {
                        file,
                        blob,
                        state,
                        hit: false,
                    });
                }
                Some(f) if f.state == "rejected" => return Err(rejected(&f)),
                // Gone, or still another upload's `storing` row: once more from wave 1.
                _ => {}
            }
        }
        Err(FilesError::Raced)
    }
}
