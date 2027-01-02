//! `POST /api/v1/files` against Postgres 18 as `zn_app` (docs/decisions.md 7.8 "The upload path",
//! CLAUDE.md rules 9, 17, 18 and 19), on the demo fixture's `demo:item.attachment` and the shop's
//! `contacts:contact.photo` (`maxBytes` 5,000,000, `image/png` and `image/jpeg` only):
//!
//! 1. an upload answers `201` with the file as a record read shows it; the same bytes again share
//!    the blob and its object, in another tenant they are a blob and an object of their own;
//! 2. a large upload streams: its bytes reach the spool while the body still arrives, never more
//!    than a few chunks behind, so memory stays flat whatever the size;
//! 3. every limit refuses with its code at the limit and admits one under it: the size (declared
//!    and counted), the image sides, the slots per tenant and per user, the uploads and bytes per
//!    minute;
//! 4. the type, the name, an encoding and a malformed query are refused before anything is stored;
//! 5. a model or field that does not exist, is not a writable file field or that the caller cannot
//!    write answers one identical `404 ZN-F246`; uploads without a store answer `503 ZN-F230`;
//! 6. a held or a suspended tenant is refused like on every route, nothing written;
//! 7. a stalled body, a client gone mid-body and a store failure leave nothing behind but the
//!    failed blob's `storing` row, which the same bytes heal; two uploads of one new body at once
//!    make one blob, one object and two files.
mod common;

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::shop::{ALICE, BOB, RICH, attachable, order, shop};
use common::{ACME, BETA, OTHER, Result, Server, USER, app_role};
use serde_json::{Value as Json, json};
use zn_files::{Files, Settings, StoreKind};
use zn_sql::ddl::{AppRole, FrameworkMigration};

const DEADLINE: Duration = Duration::from_secs(10);

/// A directory removed when the test ends.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The settings of a local store under a fresh directory named for `test`, tuned by `tune`.
fn settings(test: &str, tune: impl FnOnce(&mut Settings)) -> (Temp, Settings) {
    let root = std::env::temp_dir().join(format!("zn-server-files-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut settings = Settings {
        store: Some(StoreKind::Local {
            dir: root.join("files"),
        }),
        spool_dir: root.join("spool"),
        ..Settings::default()
    };
    tune(&mut settings);
    (Temp(root), settings)
}

/// Gives `s` a filestore with `settings`, before its first upload.
fn with_files(s: &Server, settings: Settings) -> Result {
    let files = Files::open(settings)?.ok_or("no store")?;
    s.state.set_files(files);
    if s.state.files().is_none() {
        return Err("the filestore did not take".into());
    }
    Ok(())
}

/// A PNG header of `w` by `h` pixels padded with zeros to `len` bytes (at least 33).
fn png(w: u32, h: u32, len: usize) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend(w.to_be_bytes());
    b.extend(h.to_be_bytes());
    b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b.resize(len.max(b.len()), 0);
    b
}

/// One upload: `query` after `?`, `body` with `headers` (a `Content-Length` only when given), as
/// `user` on `host`. Returns the status, the headers and the JSON body.
async fn upload_with(
    s: &Server,
    host: &str,
    user: &str,
    query: &str,
    headers: &[(&str, String)],
    body: Body,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/files?{query}"))
        .header(header::HOST, host)
        .header("x-test-user", user);
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    s.send(req.body(body)?).await
}

/// `bytes` named `name` to `demo:item.attachment` on acme as the demo user.
async fn attach(s: &Server, name: &str, bytes: Vec<u8>) -> Result<(StatusCode, Json)> {
    let (status, _, body) = upload_with(
        s,
        ACME,
        USER,
        &format!("model=demo:item&field=attachment&name={name}"),
        &[],
        Body::from(bytes),
    )
    .await?;
    Ok((status, body))
}

/// The status and code of an answer.
fn code(answer: &(StatusCode, Json)) -> (StatusCode, &str) {
    (answer.0, answer.1["code"].as_str().unwrap_or("<no code>"))
}

/// An error answer without its request id (a fresh one each time).
fn without_request(mut answer: (StatusCode, Json)) -> (StatusCode, Json) {
    if let Some(o) = answer.1.as_object_mut() {
        o.remove("request");
    }
    answer
}

/// Checks, as the owner, that `sql` (a count) gives `want`.
async fn expect(s: &Server, sql: &str, want: i64) -> Result {
    s.owner(&format!(
        "DO $zn$ DECLARE n int8 := ({sql}); BEGIN IF n <> {want} THEN \
         RAISE EXCEPTION 'counted %', n; END IF; END $zn$"
    ))
    .await
    .map_err(|e| format!("{sql}: want {want}: {e}").into())
}

/// The objects under the store's directory, by tenant.
fn objects(root: &Path, tenant: i64) -> usize {
    std::fs::read_dir(root.join("files/t").join(tenant.to_string()))
        .map_or(0, |d| d.flatten().count())
}

/// A hang guard for [`spool_empties`], never a bound on its time.
const HANG: Duration = Duration::from_secs(60);

/// Waits until no spool file is left: an upload's goes as a blocking step of its own, and after a
/// refusal or a cut that step ends a little later than the answer.
async fn spool_empties(s: &Server) -> Result {
    let files = s.state.files().ok_or("no files")?;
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

#[test]
fn an_upload_answers_its_file_and_the_same_bytes_share_one_blob_per_tenant() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (tmp, settings) = settings("answer", |_| {});
        with_files(&s, settings)?;
        let bytes = png(2, 3, 100);
        let first = attach(&s, "my+photo.png", bytes.clone()).await?;
        assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
        let id = first.1["id"].as_i64().ok_or("no id")?;
        assert_eq!(
            first.1,
            json!({
                "id": id,
                "name": "my photo.png",
                "previews": [],
                "size": 100,
                "state": "pending",
                "type": "image/png",
            })
        );
        let again = attach(&s, "copy.png", bytes.clone()).await?;
        assert_eq!(again.0, StatusCode::CREATED, "{}", again.1);
        assert_ne!(again.1["id"], first.1["id"], "a file row per upload");
        let acme = s.acme.0;
        expect(
            &s,
            &format!("SELECT count(*) FROM zn_blob WHERE tenant_id = {acme}"),
            1,
        )
        .await?;
        expect(
            &s,
            &format!("SELECT count(*) FROM zn_file WHERE tenant_id = {acme}"),
            2,
        )
        .await?;
        assert_eq!(objects(&tmp.0, acme), 1, "one object for the same bytes");
        // The file rows name the field by its stable key and the uploader.
        expect(
            &s,
            &format!(
                "SELECT count(*) FROM zn_file WHERE tenant_id = {acme} AND model = 'demo:item' \
                     AND field = 'demo:13' AND created_by = 7"
            ),
            2,
        )
        .await?;
        // The same bytes in another tenant: a blob and an object of its own.
        let (status, _, body) = upload_with(
            &s,
            BETA,
            USER,
            "model=demo:item&field=attachment&name=b.png",
            &[],
            Body::from(bytes),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(objects(&tmp.0, s.beta.0), 1);
        expect(&s, "SELECT count(*) FROM zn_blob", 2).await?;
        spool_empties(&s).await?;
        Ok(())
    })?
}

/// A body of `chunks` chunks of `CHUNK` bytes, produced one at a time; before each it records how
/// far the spool lags behind what was sent.
struct Streamed {
    spool: PathBuf,
    chunks: u32,
    sent: u32,
    chunk: Bytes,
    /// The most bytes sent but not yet in the spool, seen before any chunk.
    lag: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

const CHUNK: usize = 64 * 1024;

impl hyper::body::Body for Streamed {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        if self.sent == self.chunks {
            return Poll::Ready(None);
        }
        let on_disk: u64 = std::fs::read_dir(&self.spool).map_or(0, |d| {
            d.filter_map(|e| e.ok()?.metadata().ok())
                .map(|m| m.len())
                .sum()
        });
        let sent = u64::from(self.sent) * CHUNK as u64;
        self.lag.fetch_max(
            sent.saturating_sub(on_disk),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.sent += 1;
        Poll::Ready(Some(Ok(hyper::body::Frame::data(self.chunk.clone()))))
    }
}

#[test]
fn a_large_upload_streams_into_the_spool_with_flat_memory() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("stream", |_| {});
        with_files(&s, settings)?;
        let spool = s.state.files().ok_or("no files")?.spool_dir().to_path_buf();
        // 32 MiB in 512 chunks of 64 KiB, a byte pattern that is no known type.
        let chunks = 512;
        let lag = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let body = Streamed {
            spool,
            chunks,
            sent: 0,
            chunk: Bytes::from(vec![0xA5_u8; CHUNK]),
            lag: lag.clone(),
        };
        let (status, _, answer) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=big.bin",
            &[],
            Body::new(body),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        assert_eq!(answer["size"], u64::from(chunks) * CHUNK as u64);
        assert_eq!(answer["type"], "application/octet-stream");
        let lag = lag.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            lag <= 4 * CHUNK as u64,
            "the spool fell {lag} bytes behind the body: it is buffered, not streamed"
        );
        spool_empties(&s).await?;
        Ok(())
    })?
}

#[test]
fn the_size_limit_admits_its_edge_and_refuses_one_byte_more_declared_or_counted() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (tmp, settings) = settings("size", |c| c.max_bytes = 2048);
        with_files(&s, settings)?;
        let query = "model=demo:item&field=attachment&name=a.png";
        let at = upload_with(
            &s,
            ACME,
            USER,
            query,
            &[("content-length", "2048".to_owned())],
            Body::from(png(1, 1, 2048)),
        )
        .await?;
        assert_eq!(at.0, StatusCode::CREATED, "{}", at.2);
        let declared = upload_with(
            &s,
            ACME,
            USER,
            query,
            &[("content-length", "2049".to_owned())],
            Body::from(png(1, 1, 2049)),
        )
        .await?;
        assert_eq!(
            code(&(declared.0, declared.2.clone())),
            (StatusCode::PAYLOAD_TOO_LARGE, "ZN-F231")
        );
        assert!(
            declared.2["message"]
                .as_str()
                .is_some_and(|m| m.contains("2048")),
            "{}",
            declared.2
        );
        let counted = attach(&s, "b.png", png(1, 2, 2049)).await?;
        assert_eq!(code(&counted), (StatusCode::PAYLOAD_TOO_LARGE, "ZN-F231"));
        assert_eq!(
            objects(&tmp.0, s.acme.0),
            1,
            "nothing stored past the limit"
        );
        spool_empties(&s).await?;
        Ok(())
    })?
}

#[test]
fn the_fields_max_bytes_and_type_list_hold_on_the_shop() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let (_tmp, settings) = settings("shop", |_| {});
        with_files(&s, settings)?;
        let photo = |name: &str| format!("model=contacts:contact&field=photo&name={name}");
        let send = |name: String, bytes: Vec<u8>, length: Option<u64>| {
            let headers: Vec<(&str, String)> =
                length.map_or_default(|n| vec![("content-length", n.to_string())]);
            let s = &s;
            async move {
                let (status, _, body) =
                    upload_with(s, ACME, ALICE, &name, &headers, Body::from(bytes)).await?;
                Result::Ok((status, body))
            }
        };
        let ok = send(photo("me.png"), png(4, 4, 64), None).await?;
        assert_eq!(ok.0, StatusCode::CREATED, "{}", ok.1);
        // The field's 5,000,000 bytes, below the server's limit, by declaration.
        let big = send(photo("me.png"), png(4, 4, 64), Some(5_000_001)).await?;
        assert_eq!(code(&big), (StatusCode::PAYLOAD_TOO_LARGE, "ZN-F231"));
        // Text is no image: refused by the field's list, naming what was found.
        let text = send(photo("notes.txt"), b"plain words".to_vec(), None).await?;
        assert_eq!(code(&text), (StatusCode::UNSUPPORTED_MEDIA_TYPE, "ZN-F232"));
        assert!(
            text.1["message"]
                .as_str()
                .is_some_and(|m| m.contains("text/plain")),
            "{}",
            text.1
        );
        Ok(())
    })?
}

#[test]
fn the_type_name_encoding_and_query_are_refused_before_anything_is_stored() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (tmp, settings) = settings("refusals", |_| {});
        with_files(&s, settings)?;
        // An image named as a PDF.
        let named = attach(&s, "scan.pdf", png(1, 1, 64)).await?;
        assert_eq!(
            code(&named),
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, "ZN-F234")
        );
        // Names the rules refuse, each with ZN-F233.
        for name in [
            "a%2Fb.png",
            "..",
            "CON.txt",
            "a%00b",
            "trail.",
            "%E2%80%AEgnp.exe",
        ] {
            let answer = attach(&s, name, png(1, 1, 64)).await?;
            assert_eq!(
                code(&answer),
                (StatusCode::BAD_REQUEST, "ZN-F233"),
                "{name}: {}",
                answer.1
            );
        }
        // Not UTF-8.
        let answer = attach(&s, "%FF.png", png(1, 1, 64)).await?;
        assert_eq!(code(&answer), (StatusCode::BAD_REQUEST, "ZN-F233"));
        // An encoded body is never decoded.
        let (status, _, body) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=a.png",
            &[("content-encoding", "gzip".to_owned())],
            Body::from(png(1, 1, 64)),
        )
        .await?;
        assert_eq!(
            code(&(status, body)),
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, "ZN-F239")
        );
        // Malformed queries: the record API's shape code with a pointer at the parameter.
        for (query, pointer) in [
            ("model=demo:item&field=attachment", "?name"),
            ("model=demo:item&name=a.png", "?field"),
            ("model=demo:item&field=attachment&name=a&name=b", "?name"),
            ("model=demo:item&field=attachment&name=a&size=3", "?"),
            ("model=demo:item&field=attachment&name=%G1", "?name"),
        ] {
            let (status, _, body) =
                upload_with(&s, ACME, USER, query, &[], Body::from(png(1, 1, 64))).await?;
            assert_eq!(
                (status, body["code"].as_str(), body["pointer"].as_str()),
                (StatusCode::BAD_REQUEST, Some("ZN-H402"), Some(pointer)),
                "{query}: {body}"
            );
        }
        assert_eq!(objects(&tmp.0, s.acme.0), 0);
        expect(&s, "SELECT count(*) FROM zn_file", 0).await?;
        spool_empties(&s).await?;
        Ok(())
    })?
}

#[test]
fn an_image_at_the_side_and_pixel_limits_is_taken_and_one_over_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("image", |c| {
            c.image_side = 100;
            c.image_pixels = 5_000;
        });
        with_files(&s, settings)?;
        let at = attach(&s, "a.png", png(100, 50, 64)).await?;
        assert_eq!(at.0, StatusCode::CREATED, "{}", at.1);
        let wide = attach(&s, "b.png", png(101, 1, 64)).await?;
        assert_eq!(code(&wide), (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F238"));
        let many = attach(&s, "c.png", png(51, 99, 64)).await?;
        assert_eq!(code(&many), (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F238"));
        Ok(())
    })?
}

#[test]
fn the_tenants_slots_and_rates_refuse_at_their_limit_with_retry_after() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("rates", |c| {
            c.uploads_per_tenant = 2;
            c.uploads_per_user = 2;
            c.tenant_uploads_per_minute = 3;
        });
        with_files(&s, settings)?;
        let files = s.state.files().ok_or("no files")?;
        // Both of acme's slots held by other users' uploads in flight: the next one is refused at
        // once, and the answer names the tenant's share.
        let held = (files.admit(s.acme, 8)?, files.admit(s.acme, 9)?);
        let (status, headers, body) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=a.png",
            &[],
            Body::from(png(1, 1, 64)),
        )
        .await?;
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("ZN_FILES_UPLOADS_PER_TENANT")),
            "{body}"
        );
        assert_eq!(
            code(&(status, body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-F236")
        );
        assert!(headers.contains_key(header::RETRY_AFTER));
        // Another tenant is not held up by acme's full share.
        let (status, _, body) = upload_with(
            &s,
            BETA,
            USER,
            "model=demo:item&field=attachment&name=a.png",
            &[],
            Body::from(png(1, 1, 64)),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        drop(held);
        // Three uploads a minute: the third is the edge, the fourth refused.
        for n in 0..3 {
            let answer = attach(&s, &format!("{n}.png"), png(1, n + 1, 64)).await?;
            assert_eq!(answer.0, StatusCode::CREATED, "{n}: {}", answer.1);
        }
        let (status, headers, body) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=x.png",
            &[],
            Body::from(png(9, 9, 64)),
        )
        .await?;
        assert_eq!(
            code(&(status, body)),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-F249")
        );
        assert!(headers.contains_key(header::RETRY_AFTER));
        Ok(())
    })?
}

#[test]
fn a_user_at_their_upload_share_is_refused_and_a_colleagues_upload_starts() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("user-share", |c| {
            c.uploads_per_tenant = 2;
            c.uploads_per_user = 1;
        });
        with_files(&s, settings)?;
        let query = "model=demo:item&field=attachment&name=a.png";
        let send = |user: &'static str| {
            let s = &s;
            async move { upload_with(s, ACME, user, query, &[], Body::from(png(1, 1, 64))).await }
        };
        // The demo user (7) holds their whole share with an upload in flight.
        let held = s.state.files().ok_or("no files")?.admit(s.acme, 7)?;
        let (status, headers, body) = send(USER).await?;
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("ZN_FILES_UPLOADS_PER_USER")),
            "{body}"
        );
        assert_eq!(
            code(&(status, body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-F236")
        );
        assert!(headers.contains_key(header::RETRY_AFTER));
        // Another user of the tenant is not held up by it.
        let (status, _, body) = send(OTHER).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        // The first user's share comes back with their upload.
        drop(held);
        let (status, _, body) = send(USER).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        spool_empties(&s).await
    })?
}

#[test]
fn the_bytes_per_minute_admit_their_edge_and_refuse_one_more() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("bytes", |c| {
            c.tenant_upload_bytes_per_minute = 1 << 20;
            // The start checks: one upload at the minimum rate fits the minute (16 KiB/s), and
            // the largest file arrives at it within the timeout.
            c.upload_min_rate = 16 << 10;
            c.max_bytes = 16 << 20;
        });
        with_files(&s, settings)?;
        let half = 1 << 19;
        let a = attach(&s, "a.png", png(1, 1, half)).await?;
        assert_eq!(a.0, StatusCode::CREATED, "{}", a.1);
        let b = attach(&s, "b.png", png(1, 2, half)).await?;
        assert_eq!(b.0, StatusCode::CREATED, "the minute's last byte: {}", b.1);
        let c = attach(&s, "c.png", png(1, 3, 64)).await?;
        assert_eq!(code(&c), (StatusCode::TOO_MANY_REQUESTS, "ZN-F249"));
        spool_empties(&s).await?;
        Ok(())
    })?
}

#[test]
fn a_field_nobody_may_write_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("targets", |_| {});
        with_files(&s, settings)?;
        let body = || Body::from(png(1, 1, 64));
        let missing = without_request(
            upload_with(
                &s,
                ACME,
                USER,
                "model=demo:nothing&field=attachment&name=a.png",
                &[],
                body(),
            )
            .await
            .map(|(st, _, b)| (st, b))?,
        );
        assert_eq!(code(&missing), (StatusCode::NOT_FOUND, "ZN-F246"));
        for (user, query) in [
            (USER, "model=demo:item&field=nothing&name=a.png"),
            // Not a file field, a secret one (readonly ones:
            // `readonly_and_secret_file_fields_answer_like_a_missing_one`).
            (USER, "model=demo:item&field=name&name=a.png"),
            (USER, "model=demo:item&field=token&name=a.png"),
            // A model the demo user cannot read.
            (USER, "model=demo:vault&field=name&name=a.png"),
            // A caller without any right on the model.
            (
                "7;demo:nobody",
                "model=demo:item&field=attachment&name=a.png",
            ),
            // Not UTF-8.
            (USER, "model=demo%FF&field=attachment&name=a.png"),
        ] {
            let answer = without_request(
                upload_with(&s, ACME, user, query, &[], body())
                    .await
                    .map(|(st, _, b)| (st, b))?,
            );
            assert_eq!(answer, missing, "{user} {query}");
        }
        expect(&s, "SELECT count(*) FROM zn_file", 0).await?;
        Ok(())
    })?
}

#[test]
fn uploads_without_a_store_answer_not_configured() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let answer = attach(&s, "a.png", png(1, 1, 64)).await?;
        assert_eq!(code(&answer), (StatusCode::SERVICE_UNAVAILABLE, "ZN-F230"));
        Ok(())
    })?
}

fn across_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::across::DEFAULT_ACROSS_ROLE,
    )?)?)
}

/// The lists the test server lacks for the holds and the suspensions (as `tests/holds.rs` and
/// `tests/suspended.rs` migrate them).
fn admission_lists() -> Result<Vec<Vec<FrameworkMigration>>> {
    let app = app_role()?;
    let across = across_role()?;
    Ok(vec![
        zn_install::framework_migrations(&app)?,
        zn_jobs::framework_migrations(&app)?,
        zn_sql::across::framework_migrations(&app, &across)?,
        zn_sql::across::held_migrations(&app, &across)?,
        zn_server::migrate::suspended_index()?,
    ])
}

#[test]
fn a_held_or_suspended_tenant_is_refused_and_nothing_is_written() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        zn_server::migrate::run(s.db.owner_url(), &admission_lists()?).await?;
        zn_server::suspended::start(&s.state, DEADLINE).await?;
        let (_tmp, settings) = settings("admission", |_| {});
        with_files(&s, settings)?;
        let acme = s.acme.0;
        // Held: an install run left a hold.
        s.owner(&format!(
            "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({acme}, 'ZN-M090', \
             'held for the test')"
        ))
        .await?;
        zn_server::holds::refresh(&s.state, DEADLINE).await?;
        let held = attach(&s, "a.png", png(1, 1, 64)).await?;
        assert_eq!(code(&held), (StatusCode::SERVICE_UNAVAILABLE, "ZN-H426"));
        s.owner(&format!(
            "DELETE FROM zn_tenant_hold WHERE tenant_id = {acme}"
        ))
        .await?;
        zn_server::holds::refresh(&s.state, DEADLINE).await?;
        // Suspended: answers exactly like a host nobody serves.
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {acme}"
        ))
        .await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        let suspended = without_request(attach(&s, "a.png", png(1, 1, 64)).await?);
        let (status, _, body) = upload_with(
            &s,
            "nobody.test",
            USER,
            "model=demo:item&field=attachment&name=a.png",
            &[],
            Body::from(png(1, 1, 64)),
        )
        .await?;
        assert_eq!(suspended, without_request((status, body)));
        assert_eq!(code(&suspended), (StatusCode::NOT_FOUND, "ZN-H404"));
        expect(&s, "SELECT count(*) FROM zn_file", 0).await?;
        expect(&s, "SELECT count(*) FROM zn_blob", 0).await?;
        Ok(())
    })?
}

// ── Bodies that stall, fail or wait for each other | review of #435 ──

/// One step of a [`Scripted`] body.
#[derive(Debug, Clone)]
enum Step {
    Data(Bytes),
    /// Never ready again and never wakes: a client that stopped sending.
    Stall,
    /// The connection broke mid-body.
    Fail,
    /// Waits until every body sharing `Meet` reached it, then goes on.
    Meet(std::sync::Arc<Meet>),
}

/// A meeting point for bodies polled by one task (`tokio::join!`): the last to arrive wakes the
/// rest.
#[derive(Debug, Default)]
struct Meet {
    want: usize,
    arrived: std::sync::Mutex<(usize, Vec<std::task::Waker>)>,
}

impl Meet {
    fn new(want: usize) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            want,
            ..Self::default()
        })
    }
}

/// A body that plays its steps in order, then ends.
struct Scripted {
    steps: std::collections::VecDeque<Step>,
    /// This body counted itself at the meeting point it waits at.
    counted: bool,
}

impl Scripted {
    fn body(steps: Vec<Step>) -> Body {
        Body::new(Self {
            steps: steps.into(),
            counted: false,
        })
    }
}

impl hyper::body::Body for Scripted {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        loop {
            let Some(step) = self.steps.front().cloned() else {
                return Poll::Ready(None);
            };
            match step {
                Step::Data(bytes) => {
                    self.steps.pop_front();
                    return Poll::Ready(Some(Ok(hyper::body::Frame::data(bytes))));
                }
                Step::Stall => return Poll::Pending,
                Step::Fail => {
                    self.steps.pop_front();
                    return Poll::Ready(Some(Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "the client went away",
                    ))));
                }
                Step::Meet(meet) => {
                    let mut arrived = meet
                        .arrived
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !self.counted {
                        arrived.0 += 1;
                        self.counted = true;
                    }
                    if arrived.0 < meet.want {
                        arrived.1.push(cx.waker().clone());
                        return Poll::Pending;
                    }
                    for waker in arrived.1.drain(..) {
                        waker.wake();
                    }
                    drop(arrived);
                    self.steps.pop_front();
                    self.counted = false;
                }
            }
        }
    }
}

/// Checks that nothing of a refused upload stayed: no spool file, no blob row, no file row.
async fn nothing_left(s: &Server) -> Result {
    spool_empties(s).await?;
    expect(s, "SELECT count(*) FROM zn_blob", 0).await?;
    expect(s, "SELECT count(*) FROM zn_file", 0).await
}

#[test]
fn a_stalled_body_is_refused_at_the_upload_timeout_and_leaves_nothing() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // The smallest consistent pace: 1,024 bytes at 1,024 bytes a second within one second.
        let (_tmp, settings) = settings("stall", |c| {
            c.max_bytes = 1024;
            c.upload_min_rate = 1024;
            c.upload_timeout = Duration::from_secs(1);
        });
        with_files(&s, settings)?;
        let body = Scripted::body(vec![
            Step::Data(Bytes::from_static(b"name,amount\n")),
            Step::Stall,
        ]);
        let (status, _, answer) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=a.csv",
            &[],
            body,
        )
        .await?;
        assert_eq!(
            code(&(status, answer.clone())),
            (StatusCode::REQUEST_TIMEOUT, "ZN-F235")
        );
        assert!(
            answer["message"]
                .as_str()
                .is_some_and(|m| m.contains("ZN_FILES_UPLOAD_TIMEOUT_MS")),
            "{answer}"
        );
        nothing_left(&s).await
    })?
}

#[test]
fn a_client_that_drops_mid_body_is_refused_and_leaves_nothing() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (_tmp, settings) = settings("dropped", |_| {});
        with_files(&s, settings)?;
        let body = Scripted::body(vec![Step::Data(Bytes::from(png(2, 2, 4096))), Step::Fail]);
        let (status, _, answer) = upload_with(
            &s,
            ACME,
            USER,
            "model=demo:item&field=attachment&name=a.png",
            &[],
            body,
        )
        .await?;
        assert_eq!(
            code(&(status, answer)),
            (StatusCode::BAD_REQUEST, "ZN-H400")
        );
        nothing_left(&s).await
    })?
}

#[test]
fn a_store_failure_leaves_the_blob_storing_and_a_retry_heals_it() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (tmp, settings) = settings("store-fails", |_| {});
        with_files(&s, settings)?;
        let acme = s.acme.0;
        // The tenant's store directory is a plain file: the object cannot be linked under it.
        let tenant_dir = tmp.0.join("files/t").join(acme.to_string());
        std::fs::write(&tenant_dir, b"in the way")?;
        let bytes = png(3, 3, 300);
        let failed = attach(&s, "a.png", bytes.clone()).await?;
        assert_eq!(code(&failed), (StatusCode::SERVICE_UNAVAILABLE, "ZN-F244"));
        spool_empties(&s).await?;
        expect(
            &s,
            &format!("SELECT count(*) FROM zn_blob WHERE tenant_id = {acme} AND state = 'storing'"),
            1,
        )
        .await?;
        expect(&s, "SELECT count(*) FROM zn_file", 0).await?;
        // The store answers again: the same bytes finish the blob the failed upload reserved.
        std::fs::remove_file(&tenant_dir)?;
        let healed = attach(&s, "a.png", bytes).await?;
        assert_eq!(healed.0, StatusCode::CREATED, "{}", healed.1);
        assert_eq!(healed.1["state"], "pending");
        expect(
            &s,
            &format!("SELECT count(*) FROM zn_blob WHERE tenant_id = {acme} AND state = 'pending'"),
            1,
        )
        .await?;
        expect(&s, "SELECT count(*) FROM zn_blob", 1).await?;
        expect(&s, "SELECT count(*) FROM zn_file", 1).await?;
        assert_eq!(objects(&tmp.0, acme), 1);
        spool_empties(&s).await?;
        Ok(())
    })?
}

#[test]
fn two_uploads_of_one_new_body_at_once_make_one_blob_and_two_files() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let (tmp, settings) = settings("race", |_| {});
        with_files(&s, settings)?;
        let bytes = Bytes::from(png(5, 5, 2048));
        // Both bodies are in before either ends, so both commits meet the same new bytes.
        let meet = Meet::new(2);
        let body = || {
            Scripted::body(vec![
                Step::Data(bytes.clone()),
                Step::Meet(std::sync::Arc::clone(&meet)),
            ])
        };
        let query = "model=demo:item&field=attachment&name=same.png";
        let (first, second) = tokio::join!(
            upload_with(&s, ACME, USER, query, &[], body()),
            upload_with(&s, ACME, USER, query, &[], body()),
        );
        let (first, second) = (first?, second?);
        assert_eq!(first.0, StatusCode::CREATED, "{}", first.2);
        assert_eq!(second.0, StatusCode::CREATED, "{}", second.2);
        assert_ne!(first.2["id"], second.2["id"], "a file row each");
        let acme = s.acme.0;
        expect(&s, "SELECT count(*) FROM zn_blob", 1).await?;
        expect(&s, "SELECT count(*) FROM zn_file", 2).await?;
        assert_eq!(objects(&tmp.0, acme), 1, "one object");
        spool_empties(&s).await?;
        // The order decides the path, never the outcome. The second either found the bytes stored
        // (a hit, one put), or met the first's `storing` row and put the same bytes under the same
        // key; then it finished at wave 2 (two misses) or, the first having marked the blob, wrote
        // its row from wave 1 again (a hit after a put: the third round trip). Never two blobs,
        // never an error.
        let stats = s.state.files().ok_or("no files")?.stats();
        assert_eq!(stats.hits + stats.misses, 2, "{stats:?}");
        assert!(stats.misses >= 1, "{stats:?}");
        assert!((stats.misses..=2).contains(&stats.store_puts), "{stats:?}");
        Ok(())
    })?
}

#[test]
fn readonly_and_secret_file_fields_answer_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        // File fields on orders, which sales users create: a writable, a readonly and a secret one.
        // A computed file field cannot be declared (`ZN-E178`: logic cannot return a file), so the
        // route's computed check is a second line nothing reaches.
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            let order = sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
                .ok_or("no sales:order")?;
            let file = |name: &str, id: u32| {
                json!({ "name": name, "stable_id": id, "label": name, "help": "A test file",
                        "type": { "kind": "file" }, "pii": false })
            };
            let mut readonly = file("scan", 91);
            readonly["readonly"] = json!(true);
            let mut secret = file("sealed", 92);
            secret["secret"] = json!(true);
            order["fields"].as_array_mut().ok_or("no fields")?.extend([
                file("document", 90),
                readonly,
                secret,
            ]);
            Ok(())
        })
        .await?;
        let (_tmp, settings) = settings("shop-fields", |_| {});
        with_files(&s, settings)?;
        let send = |field: &str| {
            let query = format!("model=sales:order&field={field}&name=a.png");
            let s = &s;
            async move {
                let (status, _, body) =
                    upload_with(s, ACME, ALICE, &query, &[], Body::from(png(1, 1, 64))).await?;
                Result::Ok(without_request((status, body)))
            }
        };
        let writable = send("document").await?;
        assert_eq!(writable.0, StatusCode::CREATED, "{}", writable.1);
        let missing = send("nothing").await?;
        assert_eq!(code(&missing), (StatusCode::NOT_FOUND, "ZN-F246"));
        assert_eq!(send("scan").await?, missing, "readonly");
        assert_eq!(send("sealed").await?, missing, "secret");
        expect(&s, "SELECT count(*) FROM zn_file", 1).await?;
        Ok(())
    })?
}

// ── The attach guard: a write sets only the caller's fresh upload of that field | step 3b ──

/// An upload of `user` on `host` for `model`.`field`; the file's id.
async fn uploaded(s: &Server, host: &str, user: &str, model: &str, field: &str) -> Result<i64> {
    let query = format!("model={model}&field={field}&name=a.png");
    let (status, _, body) =
        upload_with(s, host, user, &query, &[], Body::from(png(1, 1, 64))).await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"]
        .as_i64()
        .ok_or_else(|| format!("no id in {body}").into())
}

/// The shop with its two file fields and a store, and order `A1` of Alice's with a file of each:
/// the server, the store's directory, the new order's `(document, sheet)`, and the record.
async fn attached_order(test: &str) -> Result<(Server, Temp, (i64, i64), Json)> {
    let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &attachable).await?;
    let (tmp, settings) = settings(test, |_| {});
    with_files(&s, settings)?;
    let doc = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
    let sheet = uploaded(&s, ACME, ALICE, "sales:order_line", "sheet").await?;
    let (status, body) = s
        .post(
            ACME,
            ALICE,
            "sales:order",
            "records",
            &with_files_of("A1", doc, sheet),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["record"]["document"]["id"], json!(doc), "{body}");
    // The child's file landed too, not only the parent's.
    let landed = format!("SELECT count(*) FROM sales_order_line WHERE sheet__file = {sheet}");
    expect(&s, &landed, 1).await?;
    Ok((s, tmp, (doc, sheet), body["record"].clone()))
}

/// A new order numbered `number` with `document` and one line holding `line_sheet`.
fn with_files_of(number: &str, document: i64, line_sheet: i64) -> Json {
    let mut o = order(number, RICH, &[("Pen", "1", "1")]);
    o["document"] = json!(document);
    o["lines"][0]["sheet"] = json!(line_sheet);
    json!({ "values": o })
}

/// Makes the files `ids` older than the unused grace.
async fn age(s: &Server, ids: &[i64]) -> Result {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    s.owner(&format!(
        "UPDATE zn_file SET created_at = now() - interval '25 hours' WHERE id IN ({})",
        ids.join(",")
    ))
    .await
}

#[test]
fn a_create_attaches_only_the_callers_fresh_upload_of_that_field() -> Result {
    zn_sql::block_on(async {
        let (s, _tmp, (_, sheet), _) = attached_order("attach-create").await?;
        // Every file the caller may not take answers as an id that does not exist.
        let bobs = uploaded(&s, ACME, BOB, "sales:order", "document").await?;
        let theirs = uploaded(&s, BETA, ALICE, "sales:order", "document").await?;
        let old = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
        age(&s, &[old]).await?;
        let fresh = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
        let fresh_sheet = uploaded(&s, ACME, ALICE, "sales:order_line", "sheet").await?;
        let mut missing = None;
        for (bad, why) in [
            (999_999, "no such id"),
            (bobs, "another user's"),
            (theirs, "another tenant's"),
            (old, "past the grace"),
            (fresh_sheet, "another model's and field's"),
        ] {
            let body = with_files_of("A2", bad, sheet);
            let answer =
                without_request(s.post(ACME, ALICE, "sales:order", "records", &body).await?);
            assert_eq!(
                code(&answer),
                (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F246"),
                "{why}: {}",
                answer.1
            );
            assert_eq!(answer.1["pointer"], json!("/values/document"), "{why}");
            assert_eq!(
                missing.get_or_insert_with(|| answer.clone()),
                &answer,
                "{why}"
            );
        }
        // A child's file is checked in the same guard, pointed at its row.
        let body = with_files_of("A2", fresh, bobs);
        let answer = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(code(&answer), (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F246"));
        assert_eq!(answer.1["pointer"], json!("/values/lines/0/sheet"));
        expect(&s, "SELECT count(*) FROM sales_order", 1).await
    })?
}

#[test]
fn an_update_keeps_its_own_file_and_takes_no_other_old_one() -> Result {
    zn_sql::block_on(async {
        let (s, _tmp, (doc, _), record) = attached_order("attach-update").await?;
        let id = record["id"].as_i64().ok_or("no id")?;
        let old = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
        age(&s, &[old, doc]).await?;
        let patch = |version: &Json, document: Json| json!({ "version": version, "values": { "document": document } });
        let version = record["version"].clone();
        let refused = s
            .patch(ACME, ALICE, "sales:order", id, &patch(&version, json!(old)))
            .await?;
        assert_eq!(
            code(&refused),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F246")
        );
        let (status, kept) = s
            .patch(ACME, ALICE, "sales:order", id, &patch(&version, json!(doc)))
            .await?;
        assert_eq!(status, StatusCode::OK, "{kept}");
        // Who cannot read the record learns nothing from the file it holds: as a missing one.
        let version = kept["record"]["version"].clone();
        let body = patch(&version, json!(doc));
        let hidden = without_request(s.patch(ACME, BOB, "sales:order", id, &body).await?);
        let gone = without_request(s.patch(ACME, BOB, "sales:order", 999_999, &body).await?);
        assert_eq!(hidden, gone);
        assert_eq!(code(&hidden), (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F246"));
        let (status, cleared) = s
            .patch(ACME, ALICE, "sales:order", id, &patch(&version, Json::Null))
            .await?;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert_eq!(cleared["record"]["document"], Json::Null);
        Ok(())
    })?
}

/// Sets the files `ids` to `minutes` old.
async fn age_by(s: &Server, ids: &[i64], minutes: u32) -> Result {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    s.owner(&format!(
        "UPDATE zn_file SET created_at = now() - interval '{minutes} minutes' WHERE id IN ({})",
        ids.join(",")
    ))
    .await
}

#[test]
fn the_unused_grace_setting_reaches_the_attach_check() -> Result {
    zn_sql::block_on(async {
        // ZN_FILES_UNUSED_GRACE_S at one hour: a file of two hours is past it, one of 55 minutes inside.
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &attachable).await?;
        let (_tmp, settings) = settings("attach-grace", |c| {
            c.unused_grace = Duration::from_secs(3600);
        });
        with_files(&s, settings)?;
        let sheet = uploaded(&s, ACME, ALICE, "sales:order_line", "sheet").await?;
        let past = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
        let inside = uploaded(&s, ACME, ALICE, "sales:order", "document").await?;
        age_by(&s, &[past], 120).await?;
        age_by(&s, &[inside, sheet], 55).await?;
        let refused = without_request(
            s.post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &with_files_of("G1", past, sheet),
            )
            .await?,
        );
        assert_eq!(
            code(&refused),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-F246"),
            "{}",
            refused.1
        );
        assert_eq!(refused.1["pointer"], json!("/values/document"));
        let (status, body) = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &with_files_of("G1", inside, sheet),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["record"]["document"]["id"], json!(inside), "{body}");
        Ok(())
    })?
}
