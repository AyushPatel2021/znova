//! Trusted proxies (docs/decisions.md 8 "Trusted proxies"; CLAUDE.md rules 18 and 19): behind a
//! trusted proxy each client gets its own host lookup allowance from `X-Forwarded-For`, a client
//! cannot pick its identity by writing the left of the header, and a peer that is not trusted is its
//! own client whatever it sends. Counted by `zn_sql::meter` (one control statement per lookup) and
//! the operator counters.

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use common::{Result, Server, USER};
use zn_server::proxy::{ProxyStats, TrustedProxies};
use zn_server::tenant::HostRate;
use zn_testkit::measure;

/// A search on the unknown `host` from the socket `peer`, with `forwarded` as `X-Forwarded-For`:
/// status, code and the statements sent.
async fn search(
    s: &Server,
    host: &str,
    peer: &str,
    forwarded: Option<&str>,
) -> Result<(StatusCode, String, u32)> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/models/demo:item/search")
        .header(header::HOST, host)
        .header("x-test-user", USER)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(f) = forwarded {
        req = req.header("x-forwarded-for", f);
    }
    let mut req = req.body(Body::from("{}"))?;
    let peer: SocketAddr = peer.parse()?;
    req.extensions_mut().insert(ConnectInfo(peer));
    let (answer, counts) = measure(s.send(req)).await;
    let (status, _, body) = answer?;
    let code = body["code"].as_str().unwrap_or_default().to_owned();
    Ok((status, code, counts.statements))
}

const LOOKED_UP: (StatusCode, &str, u32) = (StatusCode::NOT_FOUND, "ZN-H404", 1);
const LIMITED: (StatusCode, &str, u32) = (StatusCode::TOO_MANY_REQUESTS, "ZN-H428", 0);

fn result(got: &(StatusCode, String, u32)) -> (StatusCode, &str, u32) {
    (got.0, got.1.as_str(), got.2)
}

#[test]
fn clients_behind_a_trusted_proxy_get_their_own_allowance() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state
            .set_trusted_proxies(TrustedProxies::parse("10.0.0.0/8")?);
        // One lookup a day per network: nothing refills while the test runs.
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
        let proxy = "10.0.0.5:40000";
        // The first client spends its allowance through the proxy.
        let got = search(&s, "a1.test", proxy, Some("198.51.100.7")).await?;
        assert_eq!(result(&got), LOOKED_UP);
        let got = search(&s, "a2.test", proxy, Some("198.51.100.7")).await?;
        assert_eq!(result(&got), LIMITED, "its own allowance is spent");
        // Another client behind the same proxy still has its own.
        let got = search(&s, "b1.test", proxy, Some("203.0.113.9")).await?;
        assert_eq!(result(&got), LOOKED_UP, "another client, its own share");
        // Writing another address on the left changes nothing: the proxy's entry decides.
        let got = search(&s, "a3.test", proxy, Some("192.0.2.200, 198.51.100.7")).await?;
        assert_eq!(result(&got), LIMITED, "a forged left entry is not read");
        // A trusted hop between the proxy and the client is skipped.
        let got = search(&s, "a4.test", proxy, Some("198.51.100.7, 10.9.9.9")).await?;
        assert_eq!(
            result(&got),
            LIMITED,
            "the hop is skipped, the client is spent"
        );
        assert_eq!(
            s.state.proxy_stats(),
            ProxyStats {
                forwarded: 5,
                malformed: 0,
                too_long: 0,
            }
        );
        Ok(())
    })?
}

#[test]
fn an_untrusted_peer_is_its_own_client_whatever_it_forwards() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state
            .set_trusted_proxies(TrustedProxies::parse("10.0.0.0/8")?);
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
        let peer = "192.0.2.50:40000";
        let got = search(&s, "c1.test", peer, Some("198.51.100.1")).await?;
        assert_eq!(result(&got), LOOKED_UP);
        // A fresh address in the header every time does not buy a fresh allowance.
        for (i, forged) in ["198.51.100.2", "203.0.113.3", "2001:db8::4"]
            .iter()
            .enumerate()
        {
            let got = search(&s, &format!("c{}.test", i + 2), peer, Some(forged)).await?;
            assert_eq!(result(&got), LIMITED, "{forged}");
        }
        // A broken entry from a trusted proxy counts the proxy's last hop, never the garbage.
        let got = search(&s, "d1.test", "10.0.0.5:40000", Some("unknown")).await?;
        assert_eq!(result(&got), LOOKED_UP, "the proxy's own network");
        let got = search(&s, "d2.test", "10.0.0.5:40000", Some("_hidden")).await?;
        assert_eq!(result(&got), LIMITED, "the same proxy, already spent");
        // With a trusted hop on the right of the garbage, that hop is the client: its own allowance,
        // where the socket-only reading would have charged the spent proxy.
        let got = search(
            &s,
            "d3.test",
            "10.0.0.5:40000",
            Some("198.51.100.9, garbage, 10.2.2.2"),
        )
        .await?;
        assert_eq!(
            result(&got),
            LOOKED_UP,
            "the trusted hop 10.2.2.2, not the peer"
        );
        assert_eq!(
            s.state.proxy_stats(),
            ProxyStats {
                forwarded: 0,
                malformed: 3,
                too_long: 0,
            }
        );
        Ok(())
    })?
}

#[test]
fn without_trusted_proxies_the_header_is_never_read() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.state
            .tenants()
            .set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
        let proxy = "10.0.0.5:40000";
        let got = search(&s, "e1.test", proxy, Some("198.51.100.7")).await?;
        assert_eq!(result(&got), LOOKED_UP);
        let got = search(&s, "e2.test", proxy, Some("203.0.113.9")).await?;
        assert_eq!(result(&got), LIMITED, "every client is the proxy");
        assert_eq!(s.state.proxy_stats(), ProxyStats::default());
        Ok(())
    })?
}
