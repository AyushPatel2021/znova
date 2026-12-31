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

// ── Settle pages past a limit | docs/decisions.md 2.2 "Settle pages" ──

/// The logic pool of the halving tests: two threads, a logic input limit of 8,000 bytes (a page of
/// ten 500-byte lines fits, twenty do not) and a call deadline of `deadline`.
fn small_logic(deadline: Duration) -> zn_runtime::PoolConfig {
    zn_runtime::PoolConfig {
        threads: 2,
        call_deadline: deadline,
        limits: zn_runtime::Limits {
            input_bytes: 8_000,
            ..zn_runtime::Limits::default()
        },
        ..zn_runtime::PoolConfig::default()
    }
}

#[test]
fn input_limit_halves_and_succeeds() -> Result {
    use common::settle::{Shape, echoing, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, small_logic(Duration::from_secs(10)), 20).await?;
        let wide = "x".repeat(500);
        order_with_lines(&s, 1, common::shop::RICH, "old", 1, &wide).await?;
        order_with_lines(&s, 2, common::shop::RICH, "old", 10, &wide).await?;
        order_with_lines(&s, 3, common::shop::RICH, "old", 20, &wide).await?;
        let (warm, _) = set_terms(&s, 1, "warm").await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.1);
        let (_, fits) = set_terms(&s, 2, "new").await?;
        assert_eq!(s.state.runtime().settle_stats().request, 0);
        let (answer, halved) = set_terms(&s, 3, "new").await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(echoing(&s, 3, "new", 20).await);
        // The page of 20 failed in its load and was tried again as two pages of 10: one page of 10
        // more (5 statements) and the failed page's read of what exists and its load, refused at
        // its first statement; no write.
        zn_testkit::Budget {
            statements: fits.statements + 5 + 2,
            round_trips: fits.round_trips + 5 + 2,
        }
        .check("a page over the input limit, halved", halved)?;
        assert_eq!(s.state.runtime().settle_stats().request, 1);
        Ok(())
    })?
}

#[test]
fn one_row_over_input_limit_answers_h423() -> Result {
    use common::settle::{Shape, echoing, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, small_logic(Duration::from_secs(10)), 20).await?;
        order_with_lines(&s, 1, common::shop::RICH, "old", 1, &"x".repeat(9_000)).await?;
        let (answer, _) = set_terms(&s, 1, "new").await?;
        assert_eq!(
            common::err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H423", None)
        );
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(message.contains("ZN-L612"), "{message}");
        // One row cannot halve: nothing counted, nothing written.
        assert_eq!(s.state.runtime().settle_stats().request, 0);
        assert!(echoing(&s, 1, "old", 1).await);
        Ok(())
    })?
}

/// The shop whose `echo` spins on a call of more than five rows (`slowEcho`) under a 300 ms call
/// deadline, in pages of 10, with order 1 of ten lines: a page of 10 runs out its deadline. Order 2
/// (one line) gets new terms first, so the module's runtime is built before any measured call.
async fn slow() -> Result<Server> {
    use common::settle::{Shape, order_with_lines, set_terms, shop_settled};
    let s = shop_settled(Shape::Slow, small_logic(Duration::from_millis(300)), 10).await?;
    order_with_lines(&s, 1, common::shop::RICH, "old", 10, "line").await?;
    order_with_lines(&s, 2, common::shop::RICH, "old", 1, "line").await?;
    let (warm, _) = set_terms(&s, 2, "warm").await?;
    assert_eq!(warm.0, StatusCode::OK, "{}", warm.1);
    Ok(s)
}

#[test]
fn request_halves_after_a_shorter_logic_deadline() -> Result {
    use common::settle::{echoing, set_terms};
    zn_sql::block_on(async {
        let s = slow().await?;
        // The call's 300 ms deadline ends well inside the request's 20 s: the page of 10 is tried
        // again as two of five, which finish.
        let (answer, _) = set_terms(&s, 1, "new").await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(echoing(&s, 1, "new", 10).await);
        assert_eq!(s.state.runtime().settle_stats().request, 1);
        Ok(())
    })?
}

#[test]
fn spent_request_deadline_does_not_halve() -> Result {
    use common::settle::{echoing, set_terms};
    zn_sql::block_on(async {
        let mut s = slow().await?;
        // A request deadline (250 ms) before the call's own (300 ms): the call is cut at the
        // request's, which leaves no room, so the page is not tried again.
        s.app = zn_server::app(
            s.state.clone(),
            Duration::from_millis(250),
            64 * 1024,
            |r| r.layer(from_fn(test_principal)),
        );
        let (answer, _) = set_terms(&s, 1, "new").await?;
        let (status, code, _) = common::err(&answer);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", answer.1);
        assert!(matches!(code, "ZN-H423" | "ZN-H419"), "{}", answer.1);
        assert_eq!(s.state.runtime().settle_stats().request, 0);
        assert!(echoing(&s, 1, "old", 10).await);
        Ok(())
    })?
}

#[test]
fn job_deadline_halves() -> Result {
    use common::settle::echoing;
    zn_sql::block_on(async {
        let s = slow().await?;
        // The schedule `job_terms` sets order 1's terms: its page of 10 is halved to two of five.
        let worker = common::jobs::worker_of(&s, common::jobs::quick()).await?;
        let job = zn_jobs::NewJob::new(
            "sales:job_terms",
            json!({}),
            zn_jobs::RunAs::Role("sales:manager".into()),
        );
        let id = common::jobs::add(&s, &job).await?;
        let outcomes = worker.pass(s.acme).await?.outcomes;
        assert_eq!(outcomes, [(id, zn_jobs::Outcome::Done)], "{outcomes:?}");
        assert!(echoing(&s, 1, "By the job", 10).await);
        let stats = s.state.runtime().settle_stats();
        assert_eq!((stats.job, stats.request), (1, 0), "{stats:?}");
        Ok(())
    })?
}

#[test]
fn constraint_pass_halves_on_the_request_lane() -> Result {
    use common::settle::{Shape, echoing, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Checked, small_logic(Duration::from_secs(10)), 20).await?;
        let wide = "x".repeat(500);
        order_with_lines(&s, 1, common::shop::RICH, "old", 1, &wide).await?;
        order_with_lines(&s, 3, common::shop::RICH, "old", 20, &wide).await?;
        let (warm, _) = set_terms(&s, 1, "warm").await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.1);
        // The 20 echoes make `line_fits` due on the 20 lines: the recompute page of 20 halves once
        // (as in `input_limit_halves_and_succeeds`) and the constraint page of 20, whose load
        // reads the same 500-byte descriptions, halves once more.
        let (answer, halved) = set_terms(&s, 3, "new").await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(echoing(&s, 3, "new", 20).await);
        // Rule 17: the whole write with both halvings, each failed page's statements included.
        zn_testkit::Budget {
            statements: 27,
            round_trips: 26,
        }
        .check("a constraint page halved on the request lane", halved)?;
        let stats = s.state.runtime().settle_stats();
        assert_eq!((stats.request, stats.job), (2, 0), "{stats:?}");
        Ok(())
    })?
}

#[test]
fn constraint_pass_halves_on_the_job_lane() -> Result {
    use common::settle::{Shape, echoing, order_with_lines, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Checked, small_logic(Duration::from_secs(10)), 20).await?;
        order_with_lines(&s, 1, common::shop::RICH, "old", 20, &"x".repeat(500)).await?;
        // The schedule `job_terms` sets order 1's terms: its recompute page and its constraint
        // page of 20 each halve once, on the job lane.
        let worker = common::jobs::worker_of(&s, common::jobs::quick()).await?;
        let job = zn_jobs::NewJob::new(
            "sales:job_terms",
            json!({}),
            zn_jobs::RunAs::Role("sales:manager".into()),
        );
        let id = common::jobs::add(&s, &job).await?;
        let (pass, halved) = zn_testkit::measure(worker.pass(s.acme)).await;
        let outcomes = pass?.outcomes;
        assert_eq!(outcomes, [(id, zn_jobs::Outcome::Done)], "{outcomes:?}");
        assert!(echoing(&s, 1, "By the job", 20).await);
        // Rule 17: the whole pass (claim, the schedule's write with both halvings, the job's end).
        zn_testkit::Budget {
            statements: 37,
            round_trips: 29,
        }
        .check("a constraint page halved on the job lane", halved)?;
        let stats = s.state.runtime().settle_stats();
        assert_eq!((stats.job, stats.request), (2, 0), "{stats:?}");
        Ok(())
    })?
}

/// A schedule's write set that halves a settle page before a delete and then fails at a later op
/// reports the halving, as one failing at its end does: here the delete of line 1 reads the stored
/// `echo` of order 1's twenty lines, a page too large for the logic, and the next delete names a
/// line nobody has.
#[test]
fn a_schedule_failing_after_a_settle_before_a_delete_reports_its_halvings() -> Result {
    use common::settle::{Shape, echoing, order_with_lines, settled};
    use zn_server::writes::{Bill, Exempt};
    zn_sql::block_on(async {
        let s = common::shop::shop_logic(small_logic(Duration::from_secs(10)), &|sales| {
            settled(sales, Shape::Echo)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "echoing", "model": "sales:order_line",
                    "filter": ["echo", "=", "By the job"], "ops": { "delete": true },
                }));
            sales["schedules"]
                .as_array_mut()
                .and_then(|l| l.iter_mut().find(|s| s["name"] == "job_terms"))
                .ok_or("no job_terms")?["function"] = json!("jobTermsDelete");
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!("jobTermsDelete"));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            Ok(())
        })
        .await?;
        s.state.set_recompute_page(20);
        order_with_lines(&s, 1, common::shop::RICH, "old", 20, &"x".repeat(500)).await?;
        let registry = s.state.registry();
        let mut caller = zn_server::caller::Caller::new(
            registry,
            zn_auth::Principal {
                tenant: s.acme,
                user: 3,
                roles: vec!["sales:manager".to_owned()],
                company: 1,
                companies: vec![1],
                tz: zn_auth::UTC.to_owned(),
            },
            std::time::SystemTime::now(),
            None,
        )
        .ok_or("a caller")?;
        caller.user = None;
        let schedule = registry.schedule("sales:job_terms").ok_or("no schedule")?;
        let tx = s.state.db().begin(s.acme).await?;
        let mut halvings = 0;
        let ran = zn_server::records::schedule::run(
            &s.state,
            &tx,
            &caller,
            schedule,
            None,
            &Bill::exempt(Exempt::RoleRun).meter(),
            &mut halvings,
        )
        .await;
        tx.rollback().await?;
        let Err(e) = ran else {
            return Err("the missing line was deleted".into());
        };
        assert_eq!((e.status, e.code), (StatusCode::NOT_FOUND, "ZN-H406"));
        assert_eq!(halvings, 1, "the page of twenty, before the first delete");
        assert_eq!(s.state.runtime().settle_stats().job, 1);
        assert!(echoing(&s, 1, "old", 20).await, "nothing written");
        Ok(())
    })?
}
