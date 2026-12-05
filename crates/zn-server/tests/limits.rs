//! The request pool's lanes through the API (`docs/decisions.md` section 8, "Limits per lane"): a
//! search held up in the database never delays a form read, and each limit that bites answers with
//! its code and `Retry-After` (`503 ZN-H452` when every scanner the tenant may hold is busy or a read
//! waits behind a schema change, `503 ZN-H453` for a statement past its bound), never naming a
//! tenant or a statement; a request whose deadline passes while its commit is in flight answers
//! `503 ZN-H455` and the commit still finishes.
mod common;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::from_fn;
use serde_json::{Value as Json, json};
use zn_server::admission::Holds;
use zn_server::state::AppState;
use zn_sql::admin::Admin;
use zn_sql::{Db, DbConfig};

use common::{ACME, Result, Server, USER, test_principal};

/// `s` serving from a pool built from the request defaults with `f` applied.
async fn on_lanes(s: &mut Server, f: impl FnOnce(&mut DbConfig)) -> Result {
    let mut config = DbConfig::requests(s.db.app_url());
    f(&mut config);
    let state = AppState::with_logic(
        Db::connect(&config).await?,
        s.state.control().clone(),
        s.state.registry().clone(),
        Duration::from_secs(30),
        s.state.runtime().clone(),
        Holds::none(),
    );
    s.app = zn_server::app(state.clone(), Duration::from_secs(10), 64 * 1024, |r| {
        r.layer(from_fn(test_principal))
    });
    s.state = state;
    Ok(())
}

/// `POST /api/v1/models/{model}/search` with `{}` as `USER` of ACME: status, `Retry-After`, body.
async fn search(s: &Server, model: &str) -> Result<(StatusCode, Option<HeaderValue>, Json)> {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/models/{model}/search"))
        .header(header::HOST, ACME)
        .header("x-test-user", USER)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))?;
    let (status, headers, body) = s.send(req).await?;
    Ok((status, headers.get(header::RETRY_AFTER).cloned(), body))
}

/// The physical table of `model`.
fn table(s: &Server, model: &str) -> Result<String> {
    let m = s.state.registry().model(model).ok_or("no such model")?;
    Ok(m.table.as_str().to_owned())
}

/// An owner session holding `ACCESS EXCLUSIVE` on `model`'s table until it commits.
async fn lock(s: &Server, model: &str) -> Result<Admin> {
    let holder = Admin::connect(s.db.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; LOCK TABLE \"{}\" IN ACCESS EXCLUSIVE MODE",
            table(s, model)?
        ))
        .await?;
    Ok(holder)
}

fn code(body: &Json) -> &str {
    body.get("code").and_then(Json::as_str).unwrap_or_default()
}

#[test]
fn a_held_up_search_never_delays_a_form_read() -> Result {
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "red"}))
            .await?;
        on_lanes(&mut s, |c| {
            c.readers = 1;
            c.writers = 1;
            c.scanners = 2;
            c.waits.per_tenant = 1;
        })
        .await?;
        let holder = lock(&s, "demo:unit").await?;
        // Open loop: four searches go out at once, whatever happens to them, and a form read 100 ms
        // later; on shared readers it would queue behind them.
        let started = Instant::now();
        let form = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let sent = Instant::now();
            let answer = s.get(ACME, USER, "demo:group", group).await;
            (answer, sent.elapsed())
        };
        let (s1, s2, s3, s4, (form, took)) = tokio::join!(
            search(&s, "demo:unit"),
            search(&s, "demo:unit"),
            search(&s, "demo:unit"),
            search(&s, "demo:unit"),
            form
        );
        let searched = started.elapsed();
        holder.script("COMMIT").await?;
        assert_eq!(form?.0, StatusCode::OK);
        assert!(
            took < Duration::from_millis(300),
            "the form read took {took:?}"
        );
        let answers = [s1?, s2?, s3?, s4?];
        // One scanner per tenant: a search on the scanner waits behind the schema lock, the others
        // wait for the tenant's scanner. Either way the database is busy (503 ZN-H452), never "another
        // change holds this record": a read takes no row lock. Each says when to retry, and no more.
        assert!(
            answers.iter().all(|(status, _, body)| {
                *status == StatusCode::SERVICE_UNAVAILABLE && code(body) == "ZN-H452"
            }),
            "{answers:?}"
        );
        for (_, retry, body) in &answers {
            assert_eq!(retry.as_ref().map(HeaderValue::as_bytes), Some(&b"1"[..]));
            let text = body.to_string();
            assert!(
                !text.contains("tenant") && !text.contains("SELECT"),
                "{text}"
            );
        }
        assert!(searched >= Duration::from_millis(1000), "{searched:?}");
        let lanes = s.state.db().lanes();
        assert!(lanes.range.lock_timeouts >= 1, "{lanes:?}");
        assert_eq!(lanes.range.busy + lanes.range.lock_timeouts, 4, "{lanes:?}");
        assert_eq!(lanes.point.statement_timeouts, 0);
        Ok(())
    })?
}

#[test]
fn a_statement_past_its_bound_answers_503_with_retry_after() -> Result {
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        // A short statement bound and a long lock wait on the scanners: the search held by the lock
        // ends at the statement bound.
        on_lanes(&mut s, |c| {
            c.point.statement = Duration::from_millis(300);
            c.range.statement = Duration::from_millis(300);
            c.range.lock = Duration::from_secs(5);
        })
        .await?;
        let holder = lock(&s, "demo:unit").await?;
        let started = Instant::now();
        let (status, retry, body) = search(&s, "demo:unit").await?;
        let took = started.elapsed();
        holder.script("COMMIT").await?;
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H453")
        );
        assert_eq!(retry.as_ref().map(HeaderValue::as_bytes), Some(&b"2"[..]));
        assert!(body.get("fix").is_some(), "{body}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert_eq!(s.state.db().lanes().range.statement_timeouts, 1);
        // Once the lock is gone the same search answers.
        assert_eq!(search(&s, "demo:unit").await?.0, StatusCode::OK);
        Ok(())
    })?
}

#[test]
fn a_deadline_during_commit_answers_outcome_unknown_and_the_commit_finishes() -> Result {
    zn_sql::block_on(async {
        let mut s = Server::new().await?;
        // A 1 s request deadline; the group table's commit takes 2 s (a deferred trigger sleeps).
        s.app = zn_server::app(s.state.clone(), Duration::from_secs(1), 64 * 1024, |r| {
            r.layer(from_fn(test_principal))
        });
        let owner = Admin::connect(s.db.owner_url()).await?;
        owner
            .script(&format!(
                "CREATE FUNCTION slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$ \
                 BEGIN PERFORM pg_sleep(2); RETURN NULL; END $$; \
                 CREATE CONSTRAINT TRIGGER slow_commit AFTER INSERT ON \"{}\" \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION slow_commit()",
                table(&s, "demo:group")?
            ))
            .await?;
        let started = Instant::now();
        let (status, retry, body) = {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/models/demo:group/records")
                .header(header::HOST, ACME)
                .header("x-test-user", USER)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"values": {"name": "late"}}).to_string()))?;
            let (status, headers, body) = s.send(req).await?;
            (status, headers.get(header::RETRY_AFTER).cloned(), body)
        };
        let took = started.elapsed();
        // Not "stopped": the change may have been saved, so the caller reads before repeating.
        assert_eq!(
            (status, code(&body)),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H455"),
            "{body}"
        );
        assert_eq!(retry, None);
        assert!(body.get("fix").is_some(), "{body}");
        assert!(took < Duration::from_millis(1800), "{took:?}");
        // The commit was not cut short: it finishes and the record is there.
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let (status, found) = s
            .post(ACME, USER, "demo:group", "search", &json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<_> = found["records"]
            .as_array()
            .map_or_else(Vec::new, |r| r.iter().map(|g| g["name"].clone()).collect());
        assert_eq!(names, [json!("late")], "{found}");
        assert_eq!(s.state.db().lanes().write.reopens, 0);
        Ok(())
    })?
}
