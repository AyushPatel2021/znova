use std::net::Ipv4Addr;
use std::time::Duration;

use axum::http::header::HeaderName;

use super::*;

async fn body_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[test]
fn error_bodies_are_flat_json() -> Result<(), zn_sql::DbError> {
    zn_sql::block_on(async {
        let r = error_response(&AuthError::BadRequest {
            message: "is required",
            pointer: "/login".to_owned(),
        });
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            r.headers().get(CONTENT_TYPE).map(HeaderValue::as_bytes),
            Some(&b"application/json"[..])
        );
        assert_eq!(
            r.headers().get(CACHE_CONTROL).map(HeaderValue::as_bytes),
            Some(&b"no-store"[..])
        );
        let body = body_json(r).await;
        assert_eq!(body["code"], "ZN-A506");
        assert_eq!(body["message"], "is required");
        assert_eq!(body["pointer"], "/login");
        assert!(body["fix"].is_string());

        // Server faults: no pointer, no fix, no detail.
        let r = error_response(&AuthError::Database(zn_sql::DbError::Connect(
            "secret host".to_owned(),
        )));
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_json(r).await;
        assert_eq!(body["code"], "ZN-A512");
        assert!(!body.to_string().contains("secret host"));
        assert!(body.get("pointer").is_none());
        // A database limit says when to retry, as the record API does; an outage does not.
        let busy = error_response(&AuthError::Database(zn_sql::DbError::Busy {
            lane: zn_sql::Lane::Write,
            waited_ms: 1000,
        }));
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy.headers().get(RETRY_AFTER).map(HeaderValue::as_bytes),
            Some(&b"1"[..])
        );
        let slow = error_response(&AuthError::Database(zn_sql::DbError::Query {
            sqlstate: Some("57014".to_owned()),
            constraint: None,
            message: "canceling statement due to statement timeout".to_owned(),
        }));
        assert_eq!(
            slow.headers().get(RETRY_AFTER).map(HeaderValue::as_bytes),
            Some(&b"2"[..])
        );
        let down = error_response(&AuthError::Database(zn_sql::DbError::Connect("x".into())));
        assert_eq!(down.headers().get(RETRY_AFTER), None);
        let r = error_response(&AuthError::Random);
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body_json(r).await.get("fix").is_none());

        // Whole seconds rounded up: a client waiting 1 s would be refused again.
        let r = error_response(&AuthError::TooManyAttempts {
            retry_after: Duration::from_millis(1500),
        });
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            r.headers().get(RETRY_AFTER).map(HeaderValue::as_bytes),
            Some(&b"2"[..])
        );

        let r = error_response(&AuthError::NotSignedIn);
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let cookie = r
            .headers()
            .get(SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(cookie.contains("Max-Age=0"), "{cookie}");
        assert!(
            error_response(&AuthError::InvalidCredentials)
                .headers()
                .get(SET_COOKIE)
                .is_none()
        );
    })
}

#[test]
fn a_cookie_that_is_not_a_header_value_fails_the_response() {
    let mut r = StatusCode::OK.into_response();
    set_cookie(&mut r, "bad\nvalue");
    assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.headers().get(SET_COOKIE).is_none());
}

#[test]
fn sign_in_bodies() {
    assert_eq!(
        credentials(br#"{"login": "a@example.com", "password": "p", "extra": 1}"#),
        Ok(("a@example.com".to_owned(), "p".to_owned()))
    );
    let pointer = |body: &[u8]| {
        credentials(body)
            .err()
            .and_then(|e| e.pointer().map(str::to_owned))
    };
    assert_eq!(pointer(b"not json"), Some(String::new()));
    assert_eq!(pointer(b"[1]"), Some(String::new()));
    assert_eq!(pointer(br#"{"password": "p"}"#), Some("/login".to_owned()));
    assert_eq!(
        pointer(br#"{"login": 5, "password": "p"}"#),
        Some("/login".to_owned())
    );
    assert_eq!(pointer(br#"{"login": "a"}"#), Some("/password".to_owned()));
    assert_eq!(
        pointer(br#"{"login": "a", "password": null}"#),
        Some("/password".to_owned())
    );
}

fn with(pairs: &[(HeaderName, &'static str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.append(k.clone(), HeaderValue::from_static(v));
    }
    h
}

#[test]
fn json_content_type() {
    assert!(is_json(&with(&[(CONTENT_TYPE, "application/json")])));
    assert!(is_json(&with(&[(
        CONTENT_TYPE,
        "Application/JSON; charset=utf-8"
    )])));
    assert!(!is_json(&with(&[(CONTENT_TYPE, "text/plain")])));
    assert!(!is_json(&with(&[(
        CONTENT_TYPE,
        "application/x-www-form-urlencoded"
    )])));
    assert!(!is_json(&HeaderMap::new()));
}

#[test]
fn session_cookie_from_any_cookie_header() {
    let h = with(&[
        (COOKIE, "theme=dark"),
        (COOKIE, "__Host-zn_session=tok; a=b"),
    ]);
    assert_eq!(session_cookie(&h), Some("tok"));
    assert_eq!(session_cookie(&with(&[(COOKIE, "theme=dark")])), None);
    assert_eq!(session_cookie(&HeaderMap::new()), None);
}

#[test]
fn client_address_prefers_the_server_s_choice() {
    let mut req = Request::new(Body::empty());
    // Neither the server's choice nor the socket: a wiring fault, never a shared bucket.
    assert_eq!(
        client_ip(&req),
        Err(AuthError::MissingContext("client address"))
    );
    let socket = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 7), 4000));
    req.extensions_mut().insert(ConnectInfo(socket));
    assert_eq!(client_ip(&req), Ok(socket.ip()));
    let proxied = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
    req.extensions_mut().insert(ClientIp(proxied));
    assert_eq!(client_ip(&req), Ok(proxied));
    assert_eq!(tenant(&req), Err(AuthError::MissingContext("tenant")));
    req.extensions_mut().insert(TenantId(4));
    assert_eq!(tenant(&req), Ok(TenantId(4)));
}

#[test]
fn principal_as_json() {
    let p = Principal {
        tenant: TenantId(1),
        user: 7,
        roles: vec!["contacts:manager".to_owned()],
        company: 3,
        companies: vec![3, 4],
        tz: "Europe/Brussels".to_owned(),
    };
    assert_eq!(
        principal_json(&p, 1_000),
        json!({"tenant": 1, "user": 7, "roles": ["contacts:manager"], "company": 3, "companies": [3, 4], "companies_count": 2, "companies_more": false, "companies_after": null, "tz": "Europe/Brussels"})
    );
}

#[test]
fn me_lists_companies_up_to_its_bound_and_says_how_many() {
    let p = Principal {
        tenant: TenantId(1),
        user: 7,
        roles: vec![],
        company: 1,
        companies: (1..=1_001).collect(),
        tz: crate::UTC.to_owned(),
    };
    let listed = |inline| {
        let v = principal_json(&p, inline);
        (
            v["companies"].as_array().map(Vec::len),
            v["companies_count"].clone(),
            v["companies_more"].clone(),
            v["companies_after"].clone(),
        )
    };
    // One under, at and one above the number of companies; the cursor is the last id listed.
    assert_eq!(
        listed(1_000),
        (Some(1_000), json!(1_001), json!(true), json!(1_000))
    );
    assert_eq!(
        listed(1_001),
        (Some(1_001), json!(1_001), json!(false), json!(null))
    );
    assert_eq!(
        listed(1_002),
        (Some(1_001), json!(1_001), json!(false), json!(null))
    );
    // None listed: no cursor either, the client starts from the lowest id.
    assert_eq!(listed(0), (Some(0), json!(1_001), json!(true), json!(null)));
}

#[test]
fn me_without_a_principal_is_not_signed_in() -> Result<(), zn_sql::DbError> {
    zn_sql::block_on(async {
        let r = me(&Request::new(Body::empty()), 1_000);
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    })
}
