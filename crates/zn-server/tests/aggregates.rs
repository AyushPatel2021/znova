//! The aggregate share through the API (docs/decisions.md section 8 "Aggregate share", #606): an
//! exact count or a group finding no slot answers `503 ZN-H731` with `Retry-After: 1` and nothing
//! sent, one answer whether the tenant held its share or every slot was in use; pages and capped
//! counts never wait on it; a dropped read gives its slot back; a suspended tenant is refused at
//! admission without touching a slot, and so is a held one. Proved by counters and zero waits,
//! never a wall-clock bound.
mod common;

use std::time::Duration;

use axum::http::{HeaderValue, Method, StatusCode, header};
use serde_json::{Value as Json, json};
use zn_sql::db::{AggregateSetting, AggregateShare};
use zn_testkit::{Budget, measure};

use common::{ACME, BETA, Result, Server, USER};

/// A server whose request pool shares one aggregate slot, refusing at once. Its scanners wait 7 s
/// for a table lock (below the 8 s statement bound), so a count held behind [`lock`] keeps its slot
/// until the holder commits, never for a window the test must finish in.
async fn one_slot() -> Result<Server> {
    Server::with_pool(&|c| {
        c.range.lock = Duration::from_secs(7);
        c.aggregates = AggregateSetting::Share(AggregateShare {
            in_flight: 1,
            per_tenant: 1,
            wait: Duration::ZERO,
        });
    })
    .await
}

/// `POST /api/v1/models/{model}/{verb}` with `body` as `USER` of `host`: status, `Retry-After`,
/// body.
async fn post(
    s: &Server,
    host: &str,
    model: &str,
    verb: &str,
    body: &Json,
) -> Result<(StatusCode, Option<HeaderValue>, Json)> {
    let path = format!("/api/v1/models/{model}/{verb}");
    let req = axum::extract::Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, host)
        .header("x-test-user", USER)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))?;
    let (status, headers, body) = s.send(req).await?;
    Ok((status, headers.get(header::RETRY_AFTER).cloned(), body))
}

fn exact() -> Json {
    json!({"exact": true})
}

/// An owner session holding `ACCESS EXCLUSIVE` on `model`'s table until it commits.
async fn lock(s: &Server, model: &str) -> Result<zn_sql::admin::Admin> {
    let m = s.state.registry().model(model).ok_or("no such model")?;
    let holder = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; LOCK TABLE \"{}\" IN ACCESS EXCLUSIVE MODE",
            m.table.as_str()
        ))
        .await?;
    Ok(holder)
}

/// Sends an exact count of `model` for ACME that waits behind the table lock, and waits until it
/// holds the slot (a hang guard, never a bound on time).
async fn held(s: &Server, model: &str) -> Result<tokio::task::JoinHandle<Option<StatusCode>>> {
    let task = tokio::spawn({
        let app = s.app.clone();
        let req = axum::extract::Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/models/{model}/count"))
            .header(header::HOST, ACME)
            .header("x-test-user", USER)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(exact().to_string()))?;
        async move {
            use tower::ServiceExt as _;
            app.oneshot(req).await.ok().map(|r| r.status())
        }
    });
    for _ in 0..4_000 {
        if s.state.db().aggregates().is_some_and(|a| a.in_use == 1) {
            return Ok(task);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    task.abort();
    Err("the held count never took the slot".into())
}

fn answer(body: &Json) -> (&str, &str) {
    (
        body["code"].as_str().unwrap_or_default(),
        body["message"].as_str().unwrap_or_default(),
    )
}

#[test]
fn a_busy_share_answers_503_with_nothing_sent_and_one_answer_for_both_bounds() -> Result {
    zn_sql::block_on(async {
        let s = one_slot().await?;
        // Warm both tenants' host lookups, so a measured request counts only its own work.
        for host in [ACME, BETA] {
            let (status, _, body) = post(&s, host, "demo:group", "count", &exact()).await?;
            assert_eq!(
                (status, body["capped"].clone()),
                (StatusCode::OK, false.into())
            );
        }
        let holder = lock(&s, "demo:unit").await?;
        let count = held(&s, "demo:unit").await?;
        // ACME holds its share: its next exact count is refused, nothing sent.
        let (refused, sent) = measure(post(&s, ACME, "demo:group", "count", &exact())).await;
        let (status, retry, tenant) = refused?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{tenant}");
        assert_eq!(retry.as_ref().map(HeaderValue::as_bytes), Some(&b"1"[..]));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("an exact count refused by the aggregate share", sent)?;
        // BETA meets a full process: the same answer, so it never learns ACME's load.
        let (status, retry, total) = post(&s, BETA, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_ref().map(HeaderValue::as_bytes), Some(&b"1"[..]));
        assert_eq!(answer(&tenant), answer(&total));
        assert_eq!(
            answer(&tenant),
            (
                "ZN-H731",
                "the server is busy with other totals and groups; retry shortly"
            )
        );
        let text = tenant.to_string();
        assert!(
            !text.contains("tenant") && !text.contains("SELECT"),
            "{text}"
        );
        // A group is an aggregate too; a capped count and a search are pages and go on.
        let group = json!({"group_by": ["name"]});
        let (status, _, body) = post(&s, ACME, "demo:group", "group", &group).await?;
        assert_eq!(
            (status, answer(&body).0),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H731")
        );
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _, body) = post(&s, BETA, "demo:group", "search", &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let share = s.state.db().aggregates().ok_or("a share")?;
        assert_eq!(
            (share.in_use, share.busy_key, share.busy_total),
            (1, 2, 1),
            "{share:?}"
        );
        // The lock goes: the held count ends and gives its slot back.
        holder.script("COMMIT").await?;
        let _ = count.await?;
        let share = s.state.db().aggregates().ok_or("a share")?;
        assert_eq!((share.in_use, share.waiters, share.keys), (0, 0, 0));
        let (status, _, body) = post(&s, BETA, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

#[test]
fn a_dropped_aggregate_read_gives_its_slot_back() -> Result {
    zn_sql::block_on(async {
        let s = one_slot().await?;
        let holder = lock(&s, "demo:unit").await?;
        let count = held(&s, "demo:unit").await?;
        // The client goes away: the request future is dropped with its slot and its scanner.
        count.abort();
        let _ = count.await;
        let share = s.state.db().aggregates().ok_or("a share")?;
        assert_eq!((share.in_use, share.waiters, share.keys), (0, 0, 0));
        drop(holder);
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

#[test]
fn a_suspended_tenant_is_refused_before_any_slot() -> Result {
    zn_sql::block_on(async {
        let s = one_slot().await?;
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::OK, "served before: {body}");
        // Suspended, as another process would: the start's read, then a refresh sees it.
        zn_server::migrate::run(s.db.owner_url(), &[zn_server::migrate::suspended_index()?])
            .await?;
        zn_server::suspended::start(&s.state, Duration::from_secs(10)).await?;
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        let change = zn_server::suspended::refresh(&s.state, Duration::from_secs(10)).await?;
        assert_eq!(change.suspended, [s.acme]);
        let before = s.state.db().aggregates().ok_or("a share")?;
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &exact()).await?;
        // Refused by the admission check, as a host nobody serves: the handler never ran.
        assert_eq!(
            (status, answer(&body).0),
            (StatusCode::NOT_FOUND, "ZN-H404"),
            "{body}"
        );
        let after = s.state.db().aggregates().ok_or("a share")?;
        assert_eq!(before, after, "no slot touched");
        Ok(())
    })?
}

#[test]
fn a_held_tenant_is_refused_before_any_slot() -> Result {
    zn_sql::block_on(async {
        let s = one_slot().await?;
        // Served before, which also warms the host lookup, so the refusal counts only its own work.
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::OK, "served before: {body}");
        // Held, as an install run leaves it: refused at admission, the handler never runs.
        let hold = zn_install::Hold {
            tenant: s.acme,
            code: "ZN-M089".to_owned(),
            message: "held for the test".to_owned(),
        };
        s.state
            .replace_holds(zn_server::admission::Holds::new(vec![hold], 2));
        let before = s.state.db().aggregates().ok_or("a share")?;
        let (refused, sent) = measure(post(&s, ACME, "demo:group", "count", &exact())).await;
        let (status, _, body) = refused?;
        assert_eq!(
            (status, answer(&body).0),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H426"),
            "{body}"
        );
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("an exact count of a held tenant", sent)?;
        let after = s.state.db().aggregates().ok_or("a share")?;
        assert_eq!(before, after, "no slot touched");
        // Released: served again, through the same share.
        s.state.replace_holds(zn_server::admission::Holds::none());
        let (status, _, body) = post(&s, ACME, "demo:group", "count", &exact()).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}
