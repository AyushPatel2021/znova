//! The batch load of logic calls (`zn_logic::Loader`; docs/decisions.md 2.1 "Input budget") against
//! the demo fixture: a tree with a `ref`, a `ref_many` and a `children` relation, the root ids
//! repeated, read through a caller's scope that hides some related rows. A limit of exactly the
//! built batch's size passes, one byte less is refused (`ZN-L612`) having counted no more than the
//! batch holds, and the rows the scope hides are never read: removing them changes neither the batch
//! nor the refusal's byte count.
mod common;

use common::{ACME, MANAGER, Result, Server, USER};
use serde_json::json;
use zn_engine::compile::ROOT_ALIAS;
use zn_engine::registry::Model;
use zn_logic::{Loader, LogicFault, Tree, Trusted, Visible};
use zn_runtime::Batch;
use zn_sql::Ident;
use zn_sql::query::{CmpOp, Col, Cond, Value};

/// A caller's scope that hides tags and notes holding `hidden` in their `name` / `text`.
struct Hides {
    tag: Ident,
    text: Ident,
    hidden: String,
}

impl Visible for Hides {
    fn rows(&self, model: &Model) -> Option<Cond> {
        let column = match model.id.as_str() {
            "demo:tag" => &self.tag,
            "demo:note" => &self.text,
            _ => return Some(Cond::True),
        };
        Some(Cond::Cmp {
            col: Col {
                alias: Ident::new(ROOT_ALIAS).ok()?,
                column: column.clone(),
            },
            op: CmpOp::Ne,
            value: Value::Text(self.hidden.clone()),
        })
    }
}

fn column(s: &Server, model: &str, field: &str) -> Result<Ident> {
    Ok(s.state
        .registry()
        .model(model)
        .and_then(|m| m.field(field))
        .and_then(|f| f.column())
        .ok_or("no column")?
        .clone())
}

/// The batch of `ids` loaded through `visible` with an input limit of `limit` bytes.
async fn load(
    s: &Server,
    visible: &dyn Visible,
    ids: &[i64],
    limit: u64,
) -> Result<std::result::Result<Batch, LogicFault>> {
    Ok(measured(s, visible, ids, limit).await?.0)
}

/// [`load`] and the statements the load sent.
async fn measured(
    s: &Server,
    visible: &dyn Visible,
    ids: &[i64],
    limit: u64,
) -> Result<(std::result::Result<Batch, LogicFault>, u32)> {
    let registry = s.state.registry();
    let item = registry.model("demo:item").ok_or("no item")?;
    let tx = s.db.db().begin(s.acme).await?;
    let loader = Loader {
        tx: &tx,
        registry,
        visible,
        input_bytes: limit,
    };
    let tree = Tree::of(["title", "unit.code", "tags.name", "notes.text"]);
    let (batch, sent) = zn_testkit::measure(loader.load(item, ids, &tree, true)).await;
    tx.rollback().await?;
    Ok((batch, sent.statements))
}

/// The bytes a refusal says were read, or why it is not one.
fn refused(batch: std::result::Result<Batch, LogicFault>, limit: u64) -> Result<u64> {
    match batch {
        Err(LogicFault::Budget { limit: l, read, .. }) if l == limit => Ok(read),
        other => Err(format!("not refused at {limit}: {other:?}").into()),
    }
}

#[test]
fn a_batch_at_its_size_loads_one_byte_less_is_refused_and_hidden_rows_never_count() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let hidden = "h".repeat(300);
        let unit = s
            .create(ACME, USER, "demo:unit", &json!({"code": "kg"}))
            .await?;
        let crimson = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "red"}))
            .await?;
        let secret = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": hidden}))
            .await?;
        let one = json!({"title": "One", "unit": unit, "tags": [crimson, secret]});
        let one = s.create(ACME, USER, "demo:item", &one).await?;
        let two = json!({"title": "Two", "unit": unit, "tags": [crimson]});
        let two = s.create(ACME, USER, "demo:item", &two).await?;
        let mut notes = Vec::new();
        for (item, text) in [(one, "first"), (one, hidden.as_str()), (two, "second")] {
            let note = json!({"item": item, "text": text});
            notes.push(s.create(ACME, USER, "demo:note", &note).await?);
        }
        let hides = Hides {
            tag: column(&s, "demo:tag", "name")?,
            text: column(&s, "demo:note", "text")?,
            hidden: hidden.clone(),
        };
        // The roots repeat: the unit, the tags and the notes of `one` count twice.
        let ids = [one, two, one];
        let wide = u64::MAX;
        // The statements of the tree, each scope inside its own (rule 17): the items; their
        // units; the tag links joined to the tags the scope keeps, then those tags; the notes the
        // scope keeps (ids), then their text. A trusted read sends the same six (before, a scope
        // added a statement per scoped relation).
        let (batch, sent) = measured(&s, &hides, &ids, wide).await?;
        let batch = batch?;
        assert_eq!(sent, 6, "items, units, tag links, tags, note ids, notes");
        assert_eq!(measured(&s, &Trusted, &ids, wide).await?.1, sent);
        let size = u64::try_from(batch.byte_size())?;
        let all = load(&s, &Trusted, &ids, wide).await??;
        assert!(
            u64::try_from(all.byte_size())? > size + 4 * 300,
            "the hidden tag and note are there, twice each, for a trusted read"
        );
        let at = load(&s, &hides, &ids, size).await??;
        assert_eq!(at, batch, "a limit of exactly the batch's size loads it");
        let read = refused(load(&s, &hides, &ids, size - 1).await?, size - 1)?;
        assert!(read > size - 1 && read <= size, "read {read} of {size}");
        // Without the hidden rows nothing changes for the caller.
        s.owner(&format!(
            "DELETE FROM demo_note WHERE tenant_id = {t} AND id = {};\
             DELETE FROM demo_item__tags WHERE tenant_id = {t} AND target = {secret};\
             DELETE FROM demo_tag WHERE tenant_id = {t} AND id = {secret}",
            notes[1],
            t = s.acme.0
        ))
        .await?;
        assert_eq!(load(&s, &hides, &ids, wide).await??, batch);
        let again = refused(load(&s, &hides, &ids, size - 1).await?, size - 1)?;
        assert_eq!(again, read, "the refusal reads the same bytes");
        let trusted = load(&s, &Trusted, &ids, wide).await??;
        assert_eq!(
            trusted, batch,
            "the trusted read now sees what the caller saw"
        );
        Ok(())
    })?
}
