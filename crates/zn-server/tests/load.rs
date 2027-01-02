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
        hidden: false,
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

// ── a load that reads a hiding delete job's rows as gone | #833 step 4 ──

/// The trusted batch of `ids` of `demo:item` for `paths`, read as an outside write's logic reads
/// (`hidden`) or not, and the statements it sent.
async fn hiding_load(
    s: &Server,
    ids: &[i64],
    paths: &[&str],
    hidden: bool,
) -> Result<(Batch, u32)> {
    let registry = s.state.registry();
    let item = registry.model("demo:item").ok_or("no item")?;
    let tx = s.db.db().begin(s.acme).await?;
    let loader = Loader {
        tx: &tx,
        registry,
        visible: &Trusted,
        input_bytes: u64::MAX,
        hidden,
    };
    let tree = Tree::of(paths.iter().copied());
    let (batch, sent) = zn_testkit::measure(loader.load(item, ids, &tree, true)).await;
    tx.rollback().await?;
    Ok((batch?, sent.statements))
}

#[test]
fn a_hiding_load_reads_a_deleting_jobs_rows_as_gone_in_the_same_statements() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "Going"}))
            .await?;
        let red = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "red"}))
            .await?;
        let blue = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "blue"}))
            .await?;
        let one = json!({"title": "One", "group": group, "tags": [red, blue]});
        let one = s.create(ACME, USER, "demo:item", &one).await?;
        let two = json!({"title": "Two", "group": group, "tags": [red]});
        let two = s.create(ACME, USER, "demo:item", &two).await?;
        let mut notes = Vec::new();
        for (item, text) in [(one, "first"), (one, "second"), (two, "third")] {
            let note = json!({"item": item, "text": text});
            notes.push(s.create(ACME, USER, "demo:note", &note).await?);
        }
        let ids = [one, two, one];
        let paths = ["title", "group.name", "tags.name", "notes.text"];
        // No job: hiding reads what a plain load reads, in the same statements.
        let (plain, sent) = hiding_load(&s, &ids, &paths, false).await?;
        assert_eq!(
            hiding_load(&s, &ids, &paths, true).await?,
            (plain.clone(), sent)
        );
        // A job deleting the blue tag (its links go), the second note and the group (a set-null
        // reference to it reads as null).
        let t = s.acme.0;
        let work = format!(
            "({t}, 'demo_tag', {blue}, (SELECT id FROM job)), \
             ({t}, 'demo_note', {}, (SELECT id FROM job)), \
             ({t}, 'demo_group', {group}, (SELECT id FROM job))",
            notes[1]
        );
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false);
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                          VALUES ({t}, 'demo_tag', 'deleting', decode(repeat('00', 32), 'hex'))
                          RETURNING id)
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) VALUES {work};"
        ))
        .await?;
        let (hidden, sent_hidden) = hiding_load(&s, &ids, &paths, true).await?;
        assert_eq!(
            sent_hidden, sent,
            "the terms ride in the statements already sent"
        );
        assert_ne!(hidden, plain);
        assert_eq!(hiding_load(&s, &ids, &paths, false).await?.0, plain);
        // Still checking, the job has decided nothing: nothing is hidden.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false);
             UPDATE zn_cascade SET state = 'checking' WHERE tenant_id = {t};"
        ))
        .await?;
        assert_eq!(hiding_load(&s, &ids, &paths, true).await?.0, plain);
        // What the hiding load read is the data once the job has deleted.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {t};
             DELETE FROM demo_item__tags WHERE tenant_id = {t} AND target = {blue};
             DELETE FROM demo_note WHERE tenant_id = {t} AND id = {};
             UPDATE demo_item SET \"group\" = NULL WHERE tenant_id = {t};",
            notes[1]
        ))
        .await?;
        assert_eq!(hiding_load(&s, &ids, &paths, false).await?.0, hidden);
        Ok(())
    })?
}

#[test]
fn a_hidden_set_null_hop_without_an_own_column_read_keeps_its_row() -> Result {
    zn_sql::block_on(async {
        let (s, _) = common::shop::shop(false).await?;
        let a = s.acme.0;
        // Head office 101 with branch 102 (`parent`, set null); a job deletes the head office.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             INSERT INTO contacts_contact (tenant_id, id, name, owner) OVERRIDING SYSTEM VALUE
               VALUES ({a}, 101, 'Head', 1), ({a}, 102, 'Branch', 1);
             UPDATE contacts_contact SET parent = 101 WHERE tenant_id = {a} AND id = 102;"
        ))
        .await?;
        let registry = s.state.registry();
        let contact = registry.model("contacts:contact").ok_or("no contact")?;
        let load = |paths: &'static [&'static str], hidden: bool| {
            let s = &s;
            async move {
                let tx = s.db.db().begin(s.acme).await?;
                let loader = Loader {
                    tx: &tx,
                    registry,
                    visible: &Trusted,
                    input_bytes: u64::MAX,
                    hidden,
                };
                let tree = Tree::of(paths.iter().copied());
                let (batch, sent) =
                    zn_testkit::measure(loader.load(contact, &[102], &tree, true)).await;
                tx.rollback().await?;
                Result::Ok((batch?, sent.statements))
            }
        };
        let named: &'static [&'static str] = &["parent.name"];
        let through: &'static [&'static str] = &["parent.people.name"];
        let (plain_named, _) = load(named, false).await?;
        let (plain_through, sent) = load(through, false).await?;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                          VALUES ({a}, 'contacts_contact', 'deleting',
                                  decode(repeat('00', 32), 'hex'))
                          RETURNING id)
             INSERT INTO zn_cascade_work (tenant_id, model, id, job)
               VALUES ({a}, 'contacts_contact', 101, (SELECT id FROM job));"
        ))
        .await?;
        // Reading an own column of the head office, its read leaves it out: no parent.
        let (hidden_named, _) = load(named, true).await?;
        assert_ne!(hidden_named, plain_named);
        // Reading none, no read of it is sent and none is added (the documented edge): the parent
        // stays, and the hop below it is cut by its own statement, so its people read as none.
        let (hidden_through, sent_hidden) = load(through, true).await?;
        assert_eq!(sent_hidden, sent, "no statement added");
        assert_ne!(
            hidden_through, plain_through,
            "the head office's people are cut"
        );
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {a};
             UPDATE contacts_contact SET parent = NULL WHERE tenant_id = {a} AND id = 102;"
        ))
        .await?;
        assert_eq!(
            load(named, false).await?.0,
            hidden_named,
            "as once it is gone"
        );
        assert_ne!(
            load(through, false).await?.0,
            hidden_through,
            "the edge: the parent itself stays"
        );
        Ok(())
    })?
}

#[test]
fn a_hiding_load_at_the_widest_model_stays_in_its_statements() -> Result {
    zn_sql::block_on(async {
        // `sales:wide`: 32 `cascade` references to orders, so its hiding term probes 33 times.
        let s =
            common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut serde_json::Value| {
                let mut fields = vec![json!({
                    "name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
                    "type": {"kind": "string", "max": 40}, "pii": false
                })];
                for i in 1..=32 {
                    fields.push(json!({
                        "name": format!("r{i}"), "stable_id": i + 1, "label": format!("R{i}"),
                        "help": "An order it goes with",
                        "type": {"kind": "ref", "target": "sales:order", "on_delete": "cascade"}
                    }));
                }
                sales["models"]
                    .as_array_mut()
                    .ok_or("no models")?
                    .push(json!({
                        "id": "sales:wide", "stable_id": 99, "label": "Wide",
                        "help": "A row going with many orders", "fields": fields
                    }));
                Ok(())
            })
            .await?;
        let a = s.acme.0;
        let refs: Vec<String> = (1..=32).map(|i| format!("r{i}")).collect();
        let row = |id: i64, order: i64| {
            let orders = vec![order.to_string(); 32].join(", ");
            format!("({a}, {id}, 'W{id}', {orders})")
        };
        // Wide row 1 points every reference at order 1, row 2 at order 2.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state,
               total) OVERRIDING SYSTEM VALUE VALUES ({a}, 1, 'S1', 1, 1, 1, 'draft', 0), ({a}, 2, 'S2', 1, 1, 1, 'draft', 0);
             INSERT INTO sales_wide (tenant_id, id, name, {}) OVERRIDING SYSTEM VALUE VALUES {}, {};",
            refs.join(", "),
            row(1, 1),
            row(2, 2)
        ))
        .await?;
        let registry = s.state.registry();
        let wide = registry.model("sales:wide").ok_or("no wide model")?;
        let mut paths = vec!["name".to_owned()];
        paths.extend(refs.iter().map(|r| format!("{r}.number")));
        let load = |hidden: bool| {
            let (s, paths) = (&s, &paths);
            async move {
                let tx = s.db.db().begin(s.acme).await?;
                let loader = Loader {
                    tx: &tx,
                    registry,
                    visible: &Trusted,
                    input_bytes: u64::MAX,
                    hidden,
                };
                let tree = Tree::of(paths.iter().map(String::as_str));
                let (batch, sent) =
                    zn_testkit::measure(loader.load(wide, &[1, 2], &tree, true)).await;
                tx.rollback().await?;
                Result::Ok((batch?, sent.statements))
            }
        };
        let (plain, sent) = load(false).await?;
        assert_eq!(load(true).await?, (plain.clone(), sent), "no job: the same");
        // A job deleting order 1: wide row 1 goes with it, through any of its references.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                          VALUES ({a}, 'sales_order', 'deleting', decode(repeat('00', 32), 'hex'))
                          RETURNING id)
             INSERT INTO zn_cascade_work (tenant_id, model, id, job)
               VALUES ({a}, 'sales_order', 1, (SELECT id FROM job));"
        ))
        .await?;
        let (hidden, sent_hidden) = load(true).await?;
        assert_eq!(
            sent_hidden, sent,
            "33 probes ride in the statements already sent"
        );
        assert_ne!(hidden, plain, "wide row 1 read as gone");
        // What it read is the data once row 1 and order 1 are gone.
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {a};
             DELETE FROM sales_wide WHERE tenant_id = {a} AND id = 1;"
        ))
        .await?;
        assert_eq!(load(false).await?.0, hidden, "as once it is gone");
        Ok(())
    })?
}

// ── required fields without a value | docs/decisions.md 5 "Logic over an empty value", #1083 ──

/// What a load of `ids` of `model` says it read empty: (row, model, id, field).
async fn read_empty(
    s: &Server,
    model: &str,
    ids: &[i64],
    paths: &[&str],
    hidden: bool,
) -> Result<Vec<(usize, String, i64, String)>> {
    let registry = s.state.registry();
    let model = registry.model(model).ok_or("no model")?;
    let tx = s.db.db().begin(s.acme).await?;
    let loader = Loader {
        tx: &tx,
        registry,
        visible: &Trusted,
        input_bytes: u64::MAX,
        hidden,
    };
    let tree = Tree::of(paths.iter().copied());
    let (judged, sent) = zn_testkit::measure(loader.judged(model, ids, &tree, true)).await;
    let (plain, sent_plain) = zn_testkit::measure(loader.load(model, ids, &tree, true)).await;
    tx.rollback().await?;
    let (batch, empty) = judged?;
    assert_eq!(batch, plain?, "a plain load builds the same batch");
    assert_eq!(sent.statements, sent_plain.statements, "and sends the same");
    Ok(empty
        .into_iter()
        .map(|e| (e.row, e.model, e.id, e.field))
        .collect())
}

#[test]
fn a_load_says_which_rows_read_a_required_field_without_a_value() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let t = s.acme.0;
        let red = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "red"}))
            .await?;
        let blue = s
            .create(ACME, MANAGER, "demo:tag", &json!({"name": "blue"}))
            .await?;
        let one = json!({"title": "One", "tags": [red, blue]});
        let one = s.create(ACME, USER, "demo:item", &one).await?;
        let two = s
            .create(ACME, USER, "demo:item", &json!({"title": "Two"}))
            .await?;
        let note = json!({"item": one, "text": "first"});
        let note = s.create(ACME, USER, "demo:note", &note).await?;
        let owner = |sql: String| {
            let s = &s;
            async move {
                let tenant = format!("SELECT set_config('zn.tenant_id', '{t}', false); ");
                s.owner(&format!("{tenant}{sql}")).await
            }
        };
        owner(
            "ALTER TABLE demo_item ALTER COLUMN title DROP NOT NULL;
             ALTER TABLE demo_tag ALTER COLUMN name DROP NOT NULL;
             ALTER TABLE demo_note ALTER COLUMN item DROP NOT NULL;"
                .to_owned(),
        )
        .await?;
        let found = |row: usize, model: &str, id: i64, field: &str| {
            (row, model.to_owned(), id, field.to_owned())
        };
        let gone = two + 1_000;
        let ids = [one, two, one, gone];
        let paths = ["title", "body", "unit.code", "tags.name", "notes.text"];
        let items = || read_empty(&s, "demo:item", &ids, &paths, false);
        // No unit, no body, no note of the second item, no row of the last id: all of it optional.
        assert_eq!(items().await?, []);
        // An own field, on each row of the record.
        owner(format!(
            "UPDATE demo_item SET title = NULL WHERE id = {one};"
        ))
        .await?;
        let own = |row| found(row, "demo:item", one, "title");
        assert_eq!(items().await?, [own(0), own(2)]);
        // A record further down, named for the rows that read it; the own field comes first.
        owner(format!(
            "UPDATE demo_item SET title = 'One' WHERE id = {one};
             UPDATE demo_item SET title = NULL WHERE id = {two};
             UPDATE demo_tag SET name = NULL WHERE id = {blue};"
        ))
        .await?;
        let tag = |row| found(row, "demo:tag", blue, "name");
        let second = found(1, "demo:item", two, "title");
        assert_eq!(items().await?, [tag(0), second, tag(2)]);
        // Two levels down, through the note's item.
        let notes = |paths: &'static [&'static str], hidden: bool| {
            read_empty(&s, "demo:note", &[note], paths, hidden)
        };
        let named: &[&str] = &["item.tags.name"];
        assert_eq!(notes(named, false).await?, [tag(0)]);
        // A required reference that a delete job is taking reads as none, and holds its value.
        let titled: &[&str] = &["item.title"];
        owner(format!(
            "WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                          VALUES ({t}, 'demo_item', 'deleting', decode(repeat('00', 32), 'hex'))
                          RETURNING id)
             INSERT INTO zn_cascade_work (tenant_id, model, id, job)
               VALUES ({t}, 'demo_item', {one}, (SELECT id FROM job));"
        ))
        .await?;
        assert_eq!(notes(titled, true).await?, []);
        // Empty itself, it is one, read on its own or as the way to a record.
        owner(format!(
            "DELETE FROM zn_cascade WHERE tenant_id = {t};
             UPDATE demo_note SET item = NULL WHERE id = {note};"
        ))
        .await?;
        let item = [found(0, "demo:note", note, "item")];
        assert_eq!(notes(titled, false).await?, item);
        assert_eq!(notes(titled, true).await?, item);
        assert_eq!(notes(&["item"], false).await?, item);
        Ok(())
    })?
}
