//! Answer memory in flight (CLAUDE.md rules 18 and 20, `docs/decisions.md` section 3 "Bytes and
//! memory in flight"): seventeen concurrent maximal answers of one tenant never hold more than the
//! tenant's half of `ZN_ANSWER_MEMORY` at once, the process's resident memory stays within a bound
//! of it, and every answer either comes whole or answers `503 ZN-H452` with `Retry-After`. Its own
//! test binary, so no other test's allocations move the resident memory it samples.
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use common::{ACME, Result, Server, USER};
use serde_json::json;
use tower::ServiceExt as _;
use zn_sql::db::PERMIT;

/// `ZN_ANSWER_BYTES` of the test: 4 MiB a page.
const BYTES: u64 = 4 << 20;
/// `ZN_ANSWER_MEMORY` of the test: the least for 4 MiB answers, 24 MiB (12 MiB a tenant).
const MEMORY: u64 = 6 * BYTES;
/// Concurrent maximal answers.
const CALLS: usize = 17;

/// The resident memory of this process, in bytes (`VmRSS` of `/proc/self/status`).
fn rss() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        })
        .map_or(0, |kb| kb * 1024)
}

async fn search(s: &Server) -> Result<(StatusCode, Option<String>, usize)> {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/models/demo:item/search")
        .header(header::HOST, ACME)
        .header("x-test-user", USER)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "fields": ["title", "body"], "limit": 10_000 }).to_string(),
        ))?;
    let response = s.app.clone().oneshot(req).await?;
    let status = response.status();
    let retry = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, retry, body.len()))
}

#[test]
fn concurrent_maximal_answers_stay_within_the_answer_memory() -> Result {
    zn_sql::block_on(async {
        let s = Arc::new(
            Server::with_pool(&|c| {
                c.answer_bytes = BYTES;
                c.answer_memory = MEMORY;
            })
            .await?,
        );
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO demo_item (tenant_id, title, body, created_by)
               SELECT {t}, 'i' || lpad(g::text, 3, '0'), repeat('b', 512 * 1024), 7
               FROM generate_series(1, 40) AS g"
        ))
        .await?;
        // A warm-up answer, so the baseline holds the buffers one answer leaves behind.
        let (status, _, len) = search(&s).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(len > 3 << 20, "a maximal page: {len} bytes");
        let baseline = rss();
        let done = Arc::new(AtomicBool::new(false));
        let peak_rss = Arc::new(AtomicU64::new(baseline));
        let peak_held = Arc::new(AtomicU64::new(0));
        let sampler = {
            let (s, done, peak_rss, peak_held) =
                (s.clone(), done.clone(), peak_rss.clone(), peak_held.clone());
            tokio::spawn(async move {
                while !done.load(Ordering::Relaxed) {
                    peak_rss.fetch_max(rss(), Ordering::Relaxed);
                    let held = u64::from(s.state.db().answers().in_use) * PERMIT;
                    peak_held.fetch_max(held, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        };
        let calls: Vec<_> = (0..CALLS)
            .map(|_| {
                let s = s.clone();
                tokio::spawn(async move { search(&s).await.map_err(|e| e.to_string()) })
            })
            .collect();
        let mut ok = 0;
        for call in calls {
            match call.await?? {
                (StatusCode::OK, _, _) => ok += 1,
                (StatusCode::SERVICE_UNAVAILABLE, Some(retry), _) if retry == "1" => {}
                other => return Err(format!("{other:?}").into()),
            }
        }
        done.store(true, Ordering::Relaxed);
        sampler.await?;
        let (held, grown) = (
            peak_held.load(Ordering::Relaxed),
            peak_rss.load(Ordering::Relaxed).saturating_sub(baseline),
        );
        assert!(ok >= 1, "no answer came whole");
        assert!(
            held <= MEMORY / 2,
            "{held} bytes held at once by one tenant"
        );
        // Without the bound seventeen answers would hold some 270 MiB at once (wire, values and
        // output of 4 MiB each); with it, at most the tenant's half plus the allocator's slack.
        assert!(grown <= 4 * MEMORY, "resident memory grew {grown} bytes");
        assert_eq!(
            s.state.db().answers().in_use,
            0,
            "every answer gave its memory back"
        );
        Ok(())
    })?
}
