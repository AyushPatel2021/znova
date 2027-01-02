//! The query, the refusals' answers and the exemption, without a database.

use std::time::Duration;

use axum::http::HeaderValue;

use zn_files::error::Slots;

use super::*;

fn parsed(q: &str) -> Result<Query, (StatusCode, &'static str, Option<String>)> {
    Query::parse(Some(q)).map_err(|e| (e.status, e.code, e.pointer))
}

#[test]
fn the_query_holds_model_field_and_name_once_each() {
    assert_eq!(
        parsed("model=contacts%3Acontact&field=photo&name=Q3+figures%20%28final%29.png"),
        Ok(Query {
            model: "contacts:contact".into(),
            field: "photo".into(),
            name: Some("Q3 figures (final).png".into()),
        })
    );
    // A plus sign travels escaped; a name that is not UTF-8 is the name's refusal, later.
    assert_eq!(
        parsed("model=m&field=f&name=a%2Bb").map(|q| q.name),
        Ok(Some("a+b".into()))
    );
    assert_eq!(parsed("model=m&field=f&name=%FF").map(|q| q.name), Ok(None));
    assert_eq!(
        parsed("name=&model=m&field=f").map(|q| q.name),
        Ok(Some(String::new()))
    );
    for (q, pointer) in [
        ("model=m&field=f", "?name"),
        ("field=f&name=n", "?model"),
        ("model=m&name=n", "?field"),
        ("model=m&model=n&field=f&name=n", "?model"),
        ("model=m&field=f&name=n&x=1", "?"),
        ("model=m%2&field=f&name=n", "?model"),
        ("model=m&field=f&name=%zz", "?name"),
    ] {
        assert_eq!(
            parsed(q),
            Err((
                StatusCode::BAD_REQUEST,
                code::BAD_SHAPE,
                Some(pointer.to_owned())
            )),
            "{q}"
        );
    }
    assert!(Query::parse(None).is_err());
    // A model or field that is not UTF-8 names nothing.
    assert_eq!(
        parsed("model=%FF&field=f&name=n").map(|_| ()),
        Err((StatusCode::NOT_FOUND, files_code::NO_TARGET, None))
    );
}

type Refusal = (FilesError, StatusCode, &'static str, Option<u64>);

/// The caller's refusals, `ZN-F230` to `ZN-F238`.
fn caller_refusals() -> Vec<Refusal> {
    vec![
        (
            FilesError::NotConfigured,
            StatusCode::SERVICE_UNAVAILABLE,
            "ZN-F230",
            None,
        ),
        (
            FilesError::TooLarge { limit: 5 },
            StatusCode::PAYLOAD_TOO_LARGE,
            "ZN-F231",
            None,
        ),
        (
            FilesError::TypeNotAllowed {
                found: "image/gif".into(),
            },
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "ZN-F232",
            None,
        ),
        (
            FilesError::Name("is empty"),
            StatusCode::BAD_REQUEST,
            "ZN-F233",
            None,
        ),
        (
            FilesError::Extension {
                extension: "pdf".into(),
                found: "application/zip".into(),
            },
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "ZN-F234",
            None,
        ),
        (
            FilesError::TooSlow { setting: "x" },
            StatusCode::REQUEST_TIMEOUT,
            "ZN-F235",
            None,
        ),
        (
            FilesError::Busy(Slots::User),
            StatusCode::SERVICE_UNAVAILABLE,
            "ZN-F236",
            Some(1),
        ),
        (
            FilesError::SpoolFull,
            StatusCode::SERVICE_UNAVAILABLE,
            "ZN-F237",
            Some(1),
        ),
        (
            FilesError::Image { setting: "x" },
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-F238",
            None,
        ),
    ]
}

/// The rest: encodings, rejected bytes, the store, the settings and the internal failures.
fn other_refusals() -> Vec<Refusal> {
    vec![
        (
            FilesError::Encoded,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "ZN-F239",
            None,
        ),
        (
            FilesError::Rejected {
                reason: "type".into(),
            },
            StatusCode::CONFLICT,
            "ZN-F241",
            None,
        ),
        (
            FilesError::Store("disk".into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "ZN-F244",
            Some(1),
        ),
        (
            FilesError::Setting {
                var: "ZN_FILES_DIR",
                reason: "x".into(),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
            "ZN-F245",
            None,
        ),
        (
            FilesError::Mismatch {
                key: "t/1/2".into(),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
            "ZN-F248",
            None,
        ),
        (
            FilesError::Rate {
                setting: "x",
                retry: Duration::from_secs(9),
            },
            StatusCode::TOO_MANY_REQUESTS,
            "ZN-F249",
            Some(9),
        ),
        (
            FilesError::Steps { tenant: true },
            StatusCode::SERVICE_UNAVAILABLE,
            "ZN-F250",
            Some(1),
        ),
        (
            FilesError::Spool(std::io::ErrorKind::Other),
            StatusCode::INTERNAL_SERVER_ERROR,
            code::INTERNAL,
            None,
        ),
        (
            FilesError::Raced,
            StatusCode::INTERNAL_SERVER_ERROR,
            code::INTERNAL,
            None,
        ),
        (
            FilesError::MixedTenants,
            StatusCode::INTERNAL_SERVER_ERROR,
            code::INTERNAL,
            None,
        ),
    ]
}

#[test]
fn every_refusal_answers_with_its_status_code_and_retry() {
    for (e, status, want, retry) in caller_refusals().into_iter().chain(other_refusals()) {
        let what = e.to_string();
        let a = api(&e);
        assert_eq!((a.status, a.code), (status, want), "{what}");
        assert_eq!(a.retry_after.map(|d| d.as_secs()), retry, "{what}");
        assert!(
            !a.message.starts_with("ZN-"),
            "the code is not repeated: {}",
            a.message
        );
    }
    // A store failure's detail is logged, never answered.
    assert!(
        !api(&FilesError::Store("/srv/files/t/1/2".into()))
            .message
            .contains("/srv")
    );
    assert_eq!(
        api(&FilesError::Db(zn_sql::DbError::Decode("x".into()))).code,
        code::INTERNAL
    );
}

#[test]
fn only_an_upload_is_exempt_and_lengths_are_read_when_valid() {
    let req = |method: Method, path: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap_or_else(|e| panic!("{e}"))
    };
    assert!(exempt(&req(Method::POST, "/api/v1/files?model=m")));
    assert!(!exempt(&req(Method::GET, "/api/v1/files")));
    assert!(!exempt(&req(Method::POST, "/api/v1/files/x")));
    assert!(!exempt(&req(Method::POST, "/api/v1/models/m/records")));
    let mut h = HeaderMap::new();
    assert_eq!(declared_length(&h), None);
    h.insert(CONTENT_LENGTH, HeaderValue::from_static("12"));
    assert_eq!(declared_length(&h), Some(12));
    h.insert(CONTENT_LENGTH, HeaderValue::from_static("x"));
    assert_eq!(declared_length(&h), None);
    assert_eq!(decode("a%41+b"), Some(b"aA b".to_vec()));
    assert_eq!(decode("%4"), None);
    assert_eq!(no_target().status, StatusCode::NOT_FOUND);
}
