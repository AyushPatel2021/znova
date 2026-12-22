//! Host lookups on the control connection are bounded per client network (docs/decisions.md 7.1
//! "Host lookups"; CLAUDE.md rules 18 and 19): N random hosts send at most the network's allowance of
//! statements, counted by `zn_sql::meter`; past it a host the cache does not hold answers `429
//! ZN-H428` and sends nothing, while a cached host, a known host past its TTL, another network, the
//! start's `ZN_UNKNOWN_HOSTS_PER_MINUTE` and the hosts it warms behave as documented.

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::{ACME, Result, Server, USER, app_role, control_role, control_url};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zn_server::config::Config;
use zn_server::tenant::HostRate;
use zn_testkit::{TestDb, measure};

/// `POST /api/v1/models/demo:item/search` on `host` from `client`: status, code, `Retry-After`
/// and the statements the request sent.
async fn search(
    s: &Server,
    host: &str,
    client: SocketAddr,
) -> Result<(StatusCode, String, Option<String>, u32)> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/models/demo:item/search")
        .header(header::HOST, host)
        .header("x-test-user", USER)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))?;
    req.extensions_mut().insert(ConnectInfo(client));
    let (answer, counts) = measure(s.send(req)).await;
    let (status, headers, body) = answer?;
    let code = body["code"].as_str().unwrap_or_default().to_owned();
    let after = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok((status, code, after, counts.statements))
}

#[test]
fn random_hosts_send_at_most_the_allowance_of_control_statements() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Five a day: nothing refills while the test runs, so the counts are exact.
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(5, Duration::from_hours(24)));
        let client: SocketAddr = "192.0.2.7:40000".parse()?;
        // A known host, cached before the flood.
        let (status, ..) = search(&s, ACME, client).await?;
        assert_eq!(status, StatusCode::OK);
        let mut lookups = 0;
        for i in 0..40 {
            let (status, code, after, statements) =
                search(&s, &format!("r{i}.test"), client).await?;
            if i < 5 {
                // One statement each: the host lookup; nothing after the tenant layer.
                assert_eq!(
                    (status, code.as_str(), after, statements),
                    (StatusCode::NOT_FOUND, "ZN-H404", None, 1),
                    "host {i}"
                );
                lookups += statements;
            } else {
                assert_eq!(
                    (status, code.as_str(), statements),
                    (StatusCode::TOO_MANY_REQUESTS, "ZN-H428", 0),
                    "host {i}"
                );
                let wait: u64 = after.as_deref().unwrap_or_default().parse()?;
                assert!(wait >= 1, "Retry-After {after:?}");
            }
        }
        assert_eq!(lookups, 5, "the allowance, however many hosts came");
        // A cached unknown host and the cached known host still answer, without a lookup.
        let (status, code, _, statements) = search(&s, "r4.test", client).await?;
        assert_eq!(
            (status, code.as_str(), statements),
            (StatusCode::NOT_FOUND, "ZN-H404", 0)
        );
        let (status, ..) = search(&s, ACME, client).await?;
        assert_eq!(status, StatusCode::OK);
        // Another address of the same /24 has its own share, and so has another network.
        for (other, host) in [
            ("192.0.2.8:40000", "fresh1.test"),
            ("198.51.100.7:40000", "fresh2.test"),
        ] {
            let (status, code, _, statements) = search(&s, host, other.parse()?).await?;
            assert_eq!(
                (status, code.as_str(), statements),
                (StatusCode::NOT_FOUND, "ZN-H404", 1),
                "{other}"
            );
        }
        let counted = s.state.tenants().stats();
        assert_eq!((counted.missing, counted.limited), (7, 35));
        Ok(())
    })?
}

#[test]
fn a_known_host_never_spends_the_allowance() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
        let control = zn_sql::control::Control::connect(&control_url(&s.db)?).await?;
        for i in 0..10 {
            control
                .add_host(&format!("site{i}.acme.test"), s.acme)
                .await?;
        }
        let client: SocketAddr = "203.0.113.20:5000".parse()?;
        for i in 0..10 {
            let (status, _, _, statements) =
                search(&s, &format!("site{i}.acme.test"), client).await?;
            assert!(status == StatusCode::OK && statements > 1, "site {i}");
        }
        // The one lookup of an unknown host is still there, and then spent.
        let (status, ..) = search(&s, "nobody.test", client).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let answer = search(&s, "nobody-else.test", client).await?;
        assert_eq!(
            (answer.0, answer.1.as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-H428")
        );
        // Past the allowance, a known host the cache does not hold is refused too: the network,
        // not the host, is limited (decisions 7.1).
        control.add_host("late.acme.test", s.acme).await?;
        let answer = search(&s, "late.acme.test", client).await?;
        assert_eq!(answer.0, StatusCode::TOO_MANY_REQUESTS);
        let answer = s
            .call(
                Method::POST,
                "late.acme.test",
                "/api/v1/models/demo:item/search",
                Some(USER),
                Some(&json!({})),
            )
            .await?;
        assert_eq!(
            answer.0,
            StatusCode::OK,
            "in-process callers have their own share"
        );
        Ok(())
    })?
}

#[test]
fn a_known_host_past_its_ttl_is_served_while_its_network_is_drained() -> Result {
    zn_sql::block_on(async {
        // The hour-long TTL of the test server: nothing turns stale unless made stale.
        let s = Server::new().await?;
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
        // Behind one proxy: every client shares its address and so its allowance.
        let proxy: SocketAddr = "192.0.2.50:443".parse()?;
        let (status, _, _, cold) = search(&s, ACME, proxy).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _, cached) = search(&s, ACME, proxy).await?;
        assert_eq!(
            (status, cached + 1),
            (StatusCode::OK, cold),
            "one host lookup"
        );
        assert_eq!(s.state.tenants().stats().refreshed, 0, "a cached hit");
        // One client spends the proxy's allowance on hosts nobody serves.
        assert_eq!(search(&s, "r0.test", proxy).await?.0, StatusCode::NOT_FOUND);
        let answer = search(&s, "r1.test", proxy).await?;
        assert_eq!(
            (answer.0, answer.1.as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-H428")
        );
        // Past its TTL (made stale) the tenant is still served: one control statement refreshes
        // it, no token; the refreshed entry is fresh again.
        assert!(s.state.tenants().expire(ACME));
        let (status, code, _, statements) = search(&s, ACME, proxy).await?;
        assert_eq!(
            (status, code.as_str(), statements),
            (StatusCode::OK, "", cached + 1)
        );
        let (status, _, _, statements) = search(&s, ACME, proxy).await?;
        assert_eq!((status, statements), (StatusCode::OK, cached));
        assert!(!s.state.tenants().expire("r0.test"), "not a known host");
        let counted = s.state.tenants().stats();
        assert_eq!((counted.refreshed, counted.limited), (1, 1));
        Ok(())
    })?
}

/// A free loopback port: bound, read and released.
fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// One search with `host` over a fresh connection to `port`; the status code of the answer.
async fn status_over_tcp(egress: &zn_egress::Egress, port: u16, host: &str) -> Result<u16> {
    let op = zn_egress::Destination::Operator(zn_egress::Operator::new(&format!(
        "http://127.0.0.1:{port}"
    ))?);
    let mut stream = egress
        .connect_checked(&op, "127.0.0.1", port, Duration::from_secs(2))
        .await?
        .into_stream();
    let request = format!(
        "POST /api/v1/models/demo:item/search HTTP/1.1\r\nHost: {host}\r\n\
         Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    let text = String::from_utf8_lossy(&answer);
    let status = text
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .ok_or_else(|| format!("not an HTTP answer: {text:?}"))?;
    Ok(status.parse()?)
}

/// An empty module path, removed whatever the test's outcome.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_start_applies_unknown_hosts_per_minute() -> Result {
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        // As `common::Server`: without zn-testkit's default grants the control tables the start
        // creates stay out of the application role's reach, as in a deployment.
        let app = app_role()?;
        let app = app.ident().as_str();
        zn_sql::admin::Admin::connect(db.owner_url())
            .await?
            .script(&format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
            ))
            .await?;
        // A tenant served before the start: warmed, so never looked up with a token.
        zn_server::migrate::run(
            db.owner_url(),
            &[zn_server::migrate::control(&control_role()?)?],
        )
        .await?;
        zn_sql::control::Control::connect(&control_url(&db)?)
            .await?
            .create_tenant_with_host("Warm", "warm.test")
            .await?;
        let modules =
            Scratch(std::env::temp_dir().join(format!("zn-server-hosts-{}", std::process::id())));
        std::fs::create_dir_all(&modules.0)?;
        let port = free_port()?;
        let vars: HashMap<&str, String> = [
            ("ZN_DATABASE_URL", db.app_url().to_owned()),
            ("ZN_ADMIN_DATABASE_URL", db.owner_url().to_owned()),
            // This start migrates as the owner (the test harness says so; the default is off).
            ("ZN_MIGRATE_ON_START", "on".to_owned()),
            ("ZN_CONTROL_DATABASE_URL", control_url(&db)?),
            // No breached list in tests, on purpose (decisions 7.9 "Where it ships").
            ("ZN_BREACHED_FILE", "off".to_owned()),
            ("ZN_MODULE_PATH", modules.0.display().to_string()),
            ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
            (
                "ZN_CONTROL_ROLE",
                control_role()?.ident().as_str().to_owned(),
            ),
            (
                "ZN_ACROSS_ROLE",
                std::env::var("ZN_TEST_PG_ACROSS").unwrap_or_else(|_| "zn_across".to_owned()),
            ),
            ("ZN_LISTEN", format!("127.0.0.1:{port}")),
            ("ZN_JOBS", "off".to_owned()),
            ("ZN_UNKNOWN_HOSTS_PER_MINUTE", "2".to_owned()),
        ]
        .into_iter()
        .collect();
        let config = Config::from_vars(|k| vars.get(k).cloned())?;
        assert_eq!(config.unknown_hosts, HostRate::per_minute(2));
        let client = async {
            // Wait for the listener: bounded attempts, no timing claim; a fresh client per attempt,
            // since refused connects while the start migrates would open one client's circuit
            // breaker (zn-egress) for longer than this wait.
            let mut first = None;
            for _ in 0..600 {
                let Ok(egress) = zn_egress::Egress::new() else {
                    break;
                };
                if let Ok(status) = status_over_tcp(&egress, port, "u0.test").await {
                    first = Some(status);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let Ok(egress) = zn_egress::Egress::new() else {
                return [first, None, None, None];
            };
            [
                first,
                status_over_tcp(&egress, port, "u1.test").await.ok(),
                status_over_tcp(&egress, port, "u2.test").await.ok(),
                status_over_tcp(&egress, port, "warm.test").await.ok(),
            ]
        };
        // Serving ends (and closes its pools) once the client is done.
        let statuses = tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                return Err(format!("the server stopped: {served:?}").into());
            }
            statuses = client => statuses,
        };
        // Two a minute from this address, not the default sixty; the warmed host still resolves
        // (to the auth layer's answer, nobody being signed in) with the allowance spent.
        assert_eq!(statuses, [Some(404), Some(404), Some(429), Some(401)]);
        Ok(())
    })?
}
