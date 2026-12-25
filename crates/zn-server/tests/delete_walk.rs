//! A delete's walk read page by page (`ZN_CASCADE_INLINE`, docs/decisions.md 2.2 "On the write
//! path, as built"): at any page size every row the delete reaches is noted, so every stored compute
//! that reads through it is recomputed, and nothing is left out past a page. The demo's `total` is
//! ten times the weight, plus one while the item is in a group; deleting the group empties every
//! item's `group` (`set_null`), and deleting an item deletes its notes (`cascade`).

mod common;

use axum::http::StatusCode;
use common::{ACME, Result, Server, USER};
use serde_json::{Value as Json, json};
use zn_testkit::{Counts, measure};

/// Items in the deleted group: with the group itself, the walk reads six rows.
const ITEMS: i64 = 5;
const ROWS: u32 = 6;

/// A server whose delete walk reads `page` rows at a time (`None`: the default).
async fn server(page: Option<u32>) -> Result<Server> {
    let s = Server::new().await?;
    if let Some(rows) = page {
        // Before the first request, as the start sets it from `ZN_CASCADE_INLINE`.
        s.state.set_cascade_inline(rows);
    }
    Ok(s)
}

async fn totals(s: &Server, ids: &[i64]) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for id in ids {
        let (status, body) = s.get(ACME, USER, "demo:item", *id).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        out.push(body["record"]["total"].clone());
    }
    Ok(out)
}

/// Deletes a group of [`ITEMS`] items (weights 1 to 5) beside a group of one that stays, and returns
/// what the delete sent; checks every item of the deleted group lost its group and was recomputed.
async fn delete_a_group(page: Option<u32>) -> Result<Counts> {
    let s = server(page).await?;
    let group = s
        .create(ACME, USER, "demo:group", &json!({"name": "Gone"}))
        .await?;
    let kept = s
        .create(ACME, USER, "demo:group", &json!({"name": "Kept"}))
        .await?;
    let mut items = Vec::new();
    for weight in 1..=ITEMS {
        let values = json!({"title": format!("Item {weight}"), "weight": weight, "group": group});
        items.push(s.create(ACME, USER, "demo:item", &values).await?);
    }
    let other = s
        .create(
            ACME,
            USER,
            "demo:item",
            &json!({"title": "Other", "weight": 9, "group": kept}),
        )
        .await?;
    assert_eq!(
        totals(&s, &items).await?,
        [json!(11), json!(21), json!(31), json!(41), json!(51)]
    );
    let (answer, sent) = measure(s.delete(ACME, USER, "demo:group", group)).await;
    let (status, body) = answer?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        totals(&s, &items).await?,
        [json!(10), json!(20), json!(30), json!(40), json!(50)],
        "page {page:?}: every item the delete reached is recomputed"
    );
    for id in &items {
        let (_, body) = s.get(ACME, USER, "demo:item", *id).await?;
        assert_eq!(body["record"]["group"], Json::Null);
    }
    assert_eq!(
        totals(&s, &[other]).await?,
        [json!(91)],
        "the other group's item stays"
    );
    Ok(sent)
}

#[test]
fn a_delete_reaching_more_than_a_page_recomputes_every_row_it_reaches() -> Result {
    zn_sql::block_on(async {
        let default = delete_a_group(None).await?;
        // The delete with its checks and recomputes; its walk is one statement of them.
        assert_eq!((default.statements, default.round_trips), (11, 10));
        // At the limit: a page of exactly the rows reached is still one capped read.
        let exact = delete_a_group(Some(ROWS)).await?;
        assert_eq!(
            exact, default,
            "a walk that fits a page sends what the default sends"
        );
        // One row more than a page: the walk again behind a cursor, read in pages of five and
        // closed (the declare, two fetches and the close: four statements more), the second page
        // noted on its own.
        let over = delete_a_group(Some(ROWS - 1)).await?;
        assert_eq!(
            (over.statements, over.round_trips),
            (default.statements + 4, default.round_trips + 4),
            "past a page the walk is read page by page: {over} against {default}"
        );
        // Pages of two: the declare, four fetches (the last one empty) and the close.
        let small = delete_a_group(Some(2)).await?;
        assert_eq!(
            (small.statements, small.round_trips),
            (default.statements + 6, default.round_trips + 6),
            "smaller pages send more: {small} against {over}"
        );
        Ok(())
    })?
}

#[test]
fn a_cascade_past_a_page_deletes_every_row_below() -> Result {
    zn_sql::block_on(async {
        let s = server(Some(2)).await?;
        let item = s
            .create(ACME, USER, "demo:item", &json!({"title": "With notes"}))
            .await?;
        let kept = s
            .create(ACME, USER, "demo:item", &json!({"title": "Kept"}))
            .await?;
        let mut notes = Vec::new();
        for n in 0..5 {
            let values = json!({"item": item, "text": format!("note {n}")});
            notes.push(s.create(ACME, USER, "demo:note", &values).await?);
        }
        let other = s
            .create(
                ACME,
                USER,
                "demo:note",
                &json!({"item": kept, "text": "stays"}),
            )
            .await?;
        let (status, body) = s.delete(ACME, USER, "demo:item", item).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        for note in notes {
            let (status, _) = s.get(ACME, USER, "demo:note", note).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "note {note} went with its item"
            );
        }
        let (status, _) = s.get(ACME, USER, "demo:note", other).await?;
        assert_eq!(status, StatusCode::OK, "another item's note stays");
        Ok(())
    })?
}
