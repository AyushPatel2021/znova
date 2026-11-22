//! Tenants, hosts and access: two tenants never see each other, an unknown host is `404`, and a model
//! or record the caller may not touch answers exactly like one that does not exist.
mod common;

use axum::http::{Method, StatusCode};
use common::{ACME, BETA, MANAGER, OTHER, Result, Server, USER, err};
use serde_json::json;

#[test]
fn tenants_never_see_each_other() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let id = s
            .create(ACME, USER, "demo:item", &json!({"title": "Acme only"}))
            .await?;
        // The same user id with the same role, on the other tenant's host.
        let (status, body) = s
            .post(BETA, USER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!((status, &body["records"]), (StatusCode::OK, &json!([])));
        let (_, body) = s
            .post(BETA, MANAGER, "demo:item", "read", &json!({"ids": [id]}))
            .await?;
        assert_eq!(body["records"], json!([]));
        assert_eq!(
            err(&s.get(BETA, MANAGER, "demo:item", id).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        let patch = json!({"version": 1, "values": {"title": "Taken"}});
        assert_eq!(
            err(&s.patch(BETA, MANAGER, "demo:item", id, &patch).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        assert_eq!(
            err(&s.delete(BETA, MANAGER, "demo:item", id).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        // A reference across tenants cannot be stored either.
        let unit = s
            .create(ACME, USER, "demo:unit", &json!({"code": "kg"}))
            .await?;
        let answer = s
            .post(
                BETA,
                USER,
                "demo:item",
                "records",
                &json!({"values": {"title": "x", "unit": unit}}),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H411",
                Some("/values/unit")
            )
        );
        let (_, body) = s
            .post(BETA, USER, "demo:item", "count", &json!({"exact": true}))
            .await?;
        assert_eq!(body["count"], 0);
        // Acme still sees its record, also through a host with a port and in capitals.
        let (status, body) = s.get("ACME.test:8443", USER, "demo:item", id).await?;
        assert_eq!(
            (status, &body["record"]["title"]),
            (StatusCode::OK, &json!("Acme only"))
        );
        Ok(())
    })?
}

#[test]
fn unknown_hosts_and_missing_sign_in_are_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for host in ["other.test", "bad host", "", "acme.test.evil", "[::1]:80"] {
            let answer = s
                .call(
                    Method::POST,
                    host,
                    "/api/v1/models/demo:item/search",
                    Some(USER),
                    Some(&json!({})),
                )
                .await?;
            assert_eq!(
                err(&answer),
                (StatusCode::NOT_FOUND, "ZN-H404", None),
                "{host:?}"
            );
        }
        let answer = s
            .call(
                Method::POST,
                ACME,
                "/api/v1/models/demo:item/search",
                None,
                Some(&json!({})),
            )
            .await?;
        assert_eq!(err(&answer), (StatusCode::UNAUTHORIZED, "ZN-H401", None));
        // A suspended tenant's host is unknown (beta was never looked up here, so nothing is cached).
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.beta.0
        ))
        .await?;
        let answer = s
            .post(BETA, USER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!(err(&answer), (StatusCode::NOT_FOUND, "ZN-H404", None));
        // Health checks need no host or sign-in.
        for (path, status) in [("/health/live", "live"), ("/health/ready", "ready")] {
            let (code, body) = s.call(Method::GET, "", path, None, None).await?;
            assert_eq!(
                (code, &body["status"]),
                (StatusCode::OK, &json!(status)),
                "{path}"
            );
        }
        Ok(())
    })?
}

#[test]
fn what_the_caller_may_not_touch_looks_like_nothing() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let mine = s
            .create(ACME, USER, "demo:item", &json!({"title": "Mine"}))
            .await?;
        // Another plain user: the record rule hides the record, for every operation alike.
        let missing = 999_999;
        for id in [mine, missing] {
            assert_eq!(
                err(&s.get(ACME, OTHER, "demo:item", id).await?),
                (StatusCode::NOT_FOUND, "ZN-H406", None)
            );
            let patch = json!({"version": 1, "values": {"title": "x"}});
            assert_eq!(
                err(&s.patch(ACME, OTHER, "demo:item", id, &patch).await?),
                (StatusCode::NOT_FOUND, "ZN-H406", None)
            );
            assert_eq!(
                err(&s.delete(ACME, OTHER, "demo:item", id).await?),
                (StatusCode::NOT_FOUND, "ZN-H406", None)
            );
        }
        let (_, body) = s
            .post(ACME, OTHER, "demo:item", "search", &json!({}))
            .await?;
        assert_eq!(body["records"], json!([]));
        // The manager sees every record (no grant rule of its own).
        let (status, _) = s.get(ACME, MANAGER, "demo:item", mine).await?;
        assert_eq!(status, StatusCode::OK);
        // A model without a right is the same answer as a model that does not exist.
        for model in ["demo:vault", "demo:nothing"] {
            let answer = s.post(ACME, USER, model, "search", &json!({})).await?;
            assert_eq!(
                err(&answer),
                (StatusCode::NOT_FOUND, "ZN-H405", None),
                "{model}"
            );
        }
        let answer = s
            .post(
                ACME,
                USER,
                "demo:tag",
                "records",
                &json!({"values": {"name": "x"}}),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H405", None),
            "read right without create right"
        );
        s.create(ACME, MANAGER, "demo:vault", &json!({"name": "Box"}))
            .await?;
        // A hidden tag is not found, by id or by filter.
        let hidden = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "hidden"}))
            .await?;
        assert_eq!(
            err(&s.get(ACME, MANAGER, "demo:tag", hidden).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        let (_, body) = s
            .post(
                ACME,
                USER,
                "demo:tag",
                "count",
                &json!({"filter": ["name", "=", "hidden"]}),
            )
            .await?;
        assert_eq!(body["count"], 0);
        Ok(())
    })?
}

#[test]
fn writes_stay_inside_the_callers_scope() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let mine = s
            .create(ACME, USER, "demo:item", &json!({"title": "Mine"}))
            .await?;
        // A write that would leave the caller's own update scope is rolled back.
        let answer = s
            .patch(
                ACME,
                USER,
                "demo:item",
                mine,
                &json!({"version": 1, "values": {"state": "locked"}}),
            )
            .await?;
        assert_eq!(err(&answer), (StatusCode::FORBIDDEN, "ZN-H403", None));
        let (_, body) = s.get(ACME, USER, "demo:item", mine).await?;
        assert_eq!(
            (&body["record"]["state"], &body["record"]["version"]),
            (&json!("draft"), &json!(1))
        );
        // Locked records cannot be changed or deleted by anyone.
        s.owner(&format!(
            "UPDATE demo_item SET state = 'locked' WHERE id = {mine}"
        ))
        .await?;
        assert_eq!(
            err(&s.delete(ACME, MANAGER, "demo:item", mine).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        // Deleting what the caller may delete works once.
        let gone = s
            .create(ACME, USER, "demo:item", &json!({"title": "Gone"}))
            .await?;
        let (status, body) = s.delete(ACME, USER, "demo:item", gone).await?;
        assert_eq!(
            (status, body),
            (StatusCode::NO_CONTENT, serde_json::Value::Null)
        );
        assert_eq!(
            err(&s.delete(ACME, USER, "demo:item", gone).await?),
            (StatusCode::NOT_FOUND, "ZN-H406", None)
        );
        Ok(())
    })?
}

#[test]
fn refs_to_records_out_of_reach_read_as_empty() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let item = s
            .create(ACME, OTHER, "demo:item", &json!({"title": "Not yours"}))
            .await?;
        let note = s
            .create(
                ACME,
                MANAGER,
                "demo:note",
                &json!({"item": item, "text": "seen by all"}),
            )
            .await?;
        for (user, want) in [(USER, json!(null)), (MANAGER, json!(item))] {
            let (status, body) = s.get(ACME, user, "demo:note", note).await?;
            assert_eq!(
                (status, &body["record"]["item"]),
                (StatusCode::OK, &want),
                "{user}"
            );
        }
        // Grouping on, or counting, a ref needs every target readable: the manager reads every
        // item, a plain user only its own.
        let by_item = json!({"group_by": ["item"]});
        let (status, body) = s
            .post(ACME, MANAGER, "demo:note", "group", &by_item)
            .await?;
        assert_eq!(
            (status, &body["groups"]),
            (StatusCode::OK, &json!([{"key": [item], "values": [1]}]))
        );
        let answer = s.post(ACME, USER, "demo:note", "group", &by_item).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H421", Some("/group_by/0"))
        );
        let counted =
            json!({"group_by": ["text"], "measures": [{"agg": "count", "field": "item"}]});
        let answer = s.post(ACME, USER, "demo:note", "group", &counted).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H421", Some("/measures/0/field"))
        );
        // Filtering on it treats the hidden item as empty instead.
        let hidden = json!({"filter": ["item", "=", null]});
        let (_, body) = s.post(ACME, USER, "demo:note", "count", &hidden).await?;
        assert_eq!(body["count"], 1);
        let (_, body) = s.post(ACME, MANAGER, "demo:note", "count", &hidden).await?;
        assert_eq!(body["count"], 0);
        Ok(())
    })?
}
