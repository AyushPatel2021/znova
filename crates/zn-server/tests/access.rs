//! Tenants, hosts and access: two tenants never see each other, an unknown host is `404`, and a model
//! or record the caller may not touch answers exactly like one that does not exist.
mod common;

use axum::http::{Method, StatusCode};
use common::shop::{ALICE, BOB, MIA, RICH, order, sheet, shop};
use common::{ACME, BETA, MANAGER, OTHER, Result, Server, USER, err};
use serde_json::{Value as Json, json};
use zn_sql::Ident;
use zn_sql::query::{Cond, TableRef, Update};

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

// ── follow (the spec example `sales:order_line` follows `order`) ──

/// The ids of `model` records `user` finds with `filter`.
async fn found(s: &Server, user: &str, model: &str, filter: Json) -> Result<Vec<i64>> {
    let (status, body) = s
        .post(
            ACME,
            user,
            model,
            "search",
            &json!({"filter": filter, "fields": []}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let records = body["records"].as_array().cloned().unwrap_or_default();
    Ok(records.iter().filter_map(|r| r["id"].as_i64()).collect())
}

/// A line is its order's: on every path a line of an order the caller cannot read answers like a line
/// that does not exist, it cannot be moved to an order the caller cannot change, and a line with no
/// order is reached by nobody.
#[test]
fn a_line_is_reached_only_through_its_order() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let alices = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("F1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        let mut values = order("F2", RICH, &[("Ink", "1", "4"), ("Nib", "2", "1")]);
        values["salesperson"] = json!(2);
        let bobs = s.create(ACME, MIA, "sales:order", &values).await?;
        let lines_of = |id: i64| json!(["order", "=", id]);
        let line = *found(&s, MIA, "sales:order_line", lines_of(alices))
            .await?
            .first()
            .ok_or("no line")?;
        let bob_lines = found(&s, MIA, "sales:order_line", lines_of(bobs)).await?;

        // Bob reads his own order's lines and not Alice's, by id, by search or through a filter.
        let nothing = s.get(ACME, BOB, "sales:order_line", 999_999).await?;
        let missing = err(&nothing);
        assert_eq!(missing, (StatusCode::NOT_FOUND, "ZN-H406", None));
        assert_eq!(
            err(&s.get(ACME, BOB, "sales:order_line", line).await?),
            missing
        );
        assert_eq!(
            found(&s, BOB, "sales:order_line", json!({"and": []})).await?,
            bob_lines
        );
        let pen = json!(["lines.description", "=", "Pen"]);
        assert_eq!(
            found(&s, ALICE, "sales:order", pen.clone()).await?,
            vec![alices]
        );
        assert_eq!(found(&s, BOB, "sales:order", pen).await?, Vec::<i64>::new());
        let (_, body) = s
            .post(
                ACME,
                BOB,
                "sales:order_line",
                "read",
                &json!({"ids": [line]}),
            )
            .await?;
        assert_eq!(body["records"], json!([]));

        // Alice cannot move her line to an order she may read (shop's `shared_orders`) but not change:
        // the line would leave her update scope, which follows the order's update rules.
        let mut values = order("SH1", RICH, &[]);
        values["salesperson"] = json!(2);
        let shared = s.create(ACME, MIA, "sales:order", &values).await?;
        assert_eq!(
            s.get(ACME, ALICE, "sales:order", shared).await?.0,
            StatusCode::OK
        );
        let (_, read) = s.get(ACME, ALICE, "sales:order_line", line).await?;
        let patch = json!({"version": read["record"]["version"], "values": {"order": shared}});
        let answer = s
            .patch(ACME, ALICE, "sales:order_line", line, &patch)
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{answer:?}"
        );
        assert_eq!(
            found(&s, MIA, "sales:order_line", lines_of(alices)).await?,
            vec![line]
        );

        // A line whose order is gone from it (the column made optional for the test) has no parent.
        s.owner("ALTER TABLE sales_order_line ALTER COLUMN \"order\" DROP NOT NULL")
            .await?;
        let tx = s.db.db().begin(s.acme).await?;
        let orphaned = tx
            .update(&Update {
                tenant: s.acme,
                from: TableRef {
                    table: Ident::new("sales_order_line")?,
                    alias: Ident::new("l")?,
                },
                columns: vec![Ident::new("order")?],
                computed: Vec::new(),
                rows: vec![(line, vec![None])],
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await?;
        tx.commit().await?;
        assert_eq!(orphaned, 1);
        for user in [ALICE, MIA] {
            assert_eq!(
                err(&s.get(ACME, user, "sales:order_line", line).await?),
                missing,
                "{user}"
            );
            let all = found(&s, user, "sales:order_line", json!({"and": []})).await?;
            assert!(!all.contains(&line), "{user}: {all:?}");
        }
        Ok(())
    })?
}

/// Under an order Alice reads (shop's `shared_orders`) but may not change, she reads its lines and
/// may neither add a line nor delete one: a line is changed through its order's update rules.
#[test]
fn a_line_of_an_order_read_but_not_changed_is_neither_added_nor_deleted() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let mut values = order("SH2", RICH, &[("Pen", "1", "2")]);
        values["salesperson"] = json!(2);
        let shared = s.create(ACME, MIA, "sales:order", &values).await?;
        let lines = found(&s, ALICE, "sales:order_line", json!(["order", "=", shared])).await?;
        let line = *lines
            .first()
            .ok_or("Alice reads no line of the shared order")?;
        let add = json!({ "values": { "order": shared, "description": "Ink", "quantity": "1", "price": "3" } });
        let added = s
            .post(ACME, ALICE, "sales:order_line", "records", &add)
            .await?;
        assert_eq!(
            err(&added),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{added:?}"
        );
        // Out of her delete scope, as every write path answers a record outside it.
        let deleted = s.delete(ACME, ALICE, "sales:order_line", line).await?;
        assert_eq!(
            err(&deleted),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{deleted:?}"
        );
        // Her own order's lines she adds and deletes.
        let own = s
            .create(ACME, ALICE, "sales:order", &order("OWN1", RICH, &[]))
            .await?;
        let mut mine = add.clone();
        mine["values"]["order"] = json!(own);
        let (status, body) = s
            .post(ACME, ALICE, "sales:order_line", "records", &mine)
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["record"]["id"].as_i64().ok_or("no id")?;
        assert_eq!(
            s.delete(ACME, ALICE, "sales:order_line", id).await?.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            found(&s, MIA, "sales:order_line", json!(["order", "=", shared])).await?,
            vec![line],
            "the order still has its one line"
        );
        Ok(())
    })?
}

/// A file is read only through the record that holds it (rule 19, docs/decisions.md 7.8): a line of
/// an order the caller cannot read answers like a missing line, with the same code, on every read
/// path, so its file's metadata never shows, while the order's own salesperson reads it.
#[test]
fn a_file_on_an_unreadable_record_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &sheet).await?;
        let alices = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &order("F1", RICH, &[("Pen", "1", "2")]),
            )
            .await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO zn_blob (tenant_id, sha256, size, type, state)
               VALUES ({a}, sha256(convert_to('sheet', 'UTF8')), 1234, 'application/pdf', 'clean');
             INSERT INTO zn_file (tenant_id, blob_id, name, type, model, field, created_by)
               SELECT {a}, id, 'pen-sheet.pdf', 'application/pdf', 'sales:order_line', 'sheet', 1
               FROM zn_blob WHERE tenant_id = {a};
             UPDATE sales_order_line SET sheet__file = (SELECT id FROM zn_file WHERE tenant_id = {a})
               WHERE tenant_id = {a} AND description = 'Pen'"
        ))
        .await?;
        let line = *found(&s, MIA, "sales:order_line", json!(["order", "=", alices]))
            .await?
            .first()
            .ok_or("no line")?;
        let fields = json!(["description", "sheet"]);

        // The happy path: Alice reads her line's file by id, by search and through her order.
        let (status, own) = s.get(ACME, ALICE, "sales:order_line", line).await?;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_eq!(
            own["record"]["sheet"]["name"],
            json!("pen-sheet.pdf"),
            "{own}"
        );
        let search = json!({"filter": ["id", "=", line], "fields": fields});
        let (_, body) = s
            .post(ACME, ALICE, "sales:order_line", "search", &search)
            .await?;
        assert_eq!(
            body["records"][0]["sheet"], own["record"]["sheet"],
            "{body}"
        );
        let through = json!({"ids": [alices], "fields": ["lines.sheet"]});
        let (_, body) = s.post(ACME, ALICE, "sales:order", "read", &through).await?;
        assert_eq!(
            body["records"][0]["lines"][0]["sheet"], own["record"]["sheet"],
            "{body}"
        );

        // Bob: the line, its order and a missing line answer alike, and no answer holds the file.
        let nothing = s.get(ACME, BOB, "sales:order_line", 999_999).await?;
        let missing = err(&nothing);
        assert_eq!(missing, (StatusCode::NOT_FOUND, "ZN-H406", None));
        let hidden = s.get(ACME, BOB, "sales:order_line", line).await?;
        assert_eq!(err(&hidden), missing);
        // Its message names only the id asked for, as for a missing one.
        assert_eq!(
            hidden.1["message"],
            json!(format!("record {line} is not found")),
            "{hidden:?}"
        );
        assert_eq!(
            err(&s.get(ACME, BOB, "sales:order", alices).await?),
            missing
        );
        let mut answers = Vec::new();
        for (model, verb, body) in [
            ("sales:order_line", "search", search.clone()),
            (
                "sales:order_line",
                "read",
                json!({"ids": [line], "fields": fields}),
            ),
            (
                "sales:order_line",
                "read",
                json!({"ids": [999_999], "fields": fields}),
            ),
            ("sales:order", "read", through.clone()),
        ] {
            let (status, answer) = s.post(ACME, BOB, model, verb, &body).await?;
            assert_eq!(
                (status, &answer["records"]),
                (StatusCode::OK, &json!([])),
                "{model} {verb}: {answer}"
            );
            answers.push(answer);
        }
        // The unreadable line's read is the missing line's, byte for byte.
        assert_eq!(answers[1], answers[2]);
        assert!(
            answers.iter().all(|b| !b.to_string().contains("pen-sheet")),
            "{answers:?}"
        );
        Ok(())
    })?
}

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

/// Two test roles on `sales:order`, each reading it through one sole rule (so each rule has its
/// list index): `sales:clerk` the drafts, `sales:keeper` the orders of customer Rich.
fn two_sole_rules(sales: &mut Json) -> Result {
    let roles = sales["roles"].as_array_mut().ok_or("no roles")?;
    roles.push(
        json!({"id": "sales:clerk", "label": "Clerk", "help": "Reads drafts", "implies": []}),
    );
    roles.push(
        json!({"id": "sales:keeper", "label": "Keeper", "help": "Reads Rich", "implies": []}),
    );
    let access = sales["access"].as_array_mut().ok_or("no access")?;
    for role in ["sales:clerk", "sales:keeper"] {
        access.push(json!({"model": "sales:order", "role": role, "read": true}));
    }
    let added = sales["rules"].as_array_mut().ok_or("no rules")?;
    added.push(
        json!({"name": "drafts_read", "model": "sales:order", "roles": ["sales:clerk"],
                      "filter": ["state", "=", "draft"], "ops": {"read": true}}),
    );
    added.push(
        json!({"name": "rich_read", "model": "sales:order", "roles": ["sales:keeper"],
                      "filter": ["customer", "=", RICH], "ops": {"read": true}}),
    );
    Ok(())
}

/// A caller holding two roles with one sole rule each lists exactly the orders either rule lets
/// it read, each once, in the default order, page by page, with the count of distinct orders:
/// orders both rules hold are not repeated, and orders neither holds never show.
#[test]
fn a_list_through_several_sole_rules_holds_each_order_once() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &two_sole_rules).await?;
        let tight = common::shop::TIGHT;
        for (number, customer) in [
            ("D1", RICH),
            ("D2", tight),
            ("C1", RICH),
            ("C2", tight),
            ("D3", RICH),
            ("C3", RICH),
            ("C4", tight),
        ] {
            s.create(ACME, ALICE, "sales:order", &order(number, customer, &[]))
                .await?;
        }
        let a = s.acme.0;
        s.owner(&format!(
            "UPDATE sales_order SET state = 'confirmed' WHERE tenant_id = {a} AND number LIKE 'C%'"
        ))
        .await?;
        let both = "1;sales:clerk,sales:keeper";
        // The server reads this list as two arms, one per rule, each on its list index.
        let reg = s.state.registry();
        let model = reg.model("sales:order").ok_or("no sales:order")?;
        let ctx = zn_engine::compile::Ctx::for_user(
            a,
            1,
            1,
            vec![1],
            zn_engine::compile::Date::UNIX_EPOCH,
            zn_engine::compile::UTC.to_owned(),
        )
        .ok_or("no ctx")?;
        let mut compiler = zn_engine::compile::Compiler::new(reg, &ctx);
        let roles = reg.role_set(["sales:clerk", "sales:keeper"]);
        let Ok(zn_engine::compile::Access::Allow(scope)) = compiler.scope(
            model.handle(),
            &roles,
            zn_engine::registry::Operation::Read,
            None,
        ) else {
            return Err("no access".into());
        };
        let order = compiler.order(&scope, &[]).map_err(|e| format!("{e:?}"))?;
        assert_eq!(model.arms(&scope.rows, &order).len(), 2, "{:?}", scope.rows);
        // What the manager (no rule) finds under the rules' `or`: the expected list, in order.
        let either = json!({"or": [["state", "=", "draft"], ["customer", "=", RICH]]});
        let want = found(&s, MIA, "sales:order", either).await?;
        assert_eq!(want.len(), 5, "D1, D2, C1, D3, C3");
        // Every page size walks the same list, each order once.
        for limit in 1..=3 {
            let mut got = Vec::new();
            let mut after = Json::Null;
            loop {
                let mut body = json!({"fields": ["number"], "limit": limit, "count": true});
                if !after.is_null() {
                    body["after"] = after.clone();
                }
                let (status, page) = s.post(ACME, both, "sales:order", "search", &body).await?;
                assert_eq!(status, StatusCode::OK, "{page}");
                // The count is of distinct orders (3 drafts and 4 of Rich's would sum to 7), from
                // the cursor on.
                let rest = i64::try_from(want.len() - got.len())?;
                assert_eq!(
                    (&page["count"], &page["capped"]),
                    (&json!(rest), &json!(false))
                );
                let records = page["records"].as_array().cloned().unwrap_or_default();
                got.extend(records.iter().filter_map(|r| r["id"].as_i64()));
                after = page["next"].clone();
                if after.is_null() {
                    break;
                }
            }
            assert_eq!(got, want, "pages of {limit}");
        }
        // Each role alone reads its own rule's orders.
        assert_eq!(
            found(&s, "1;sales:clerk", "sales:order", json!({"and": []}))
                .await?
                .len(),
            3
        );
        assert_eq!(
            found(&s, "1;sales:keeper", "sales:order", json!({"and": []}))
                .await?
                .len(),
            4
        );
        // A caller filter beside the rules: the order it names when a rule lets the caller read
        // it, nothing for one neither rule holds.
        let named = |n: &str| json!(["number", "=", n]);
        assert_eq!(found(&s, both, "sales:order", named("D2")).await?.len(), 1);
        assert_eq!(found(&s, both, "sales:order", named("C1")).await?.len(), 1);
        assert_eq!(
            found(&s, both, "sales:order", named("C2")).await?,
            Vec::<i64>::new()
        );
        Ok(())
    })?
}
