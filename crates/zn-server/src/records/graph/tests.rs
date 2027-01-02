//! The `masked` side table of every answer with records, from masks set by hand: on the demo
//! fixture, without a database.

use std::time::SystemTime;

use serde_json::{Value as Json, json};
use zn_sql::TenantId;
use zn_sql::db::{GroupRow, Memory};
use zn_sql::query::CmpOp;

use super::*;
use crate::records::fields::{Defaults, select};
use crate::records::{demo, root};

const FIELDS: [&str; 4] = ["title", "weight", "group", "notes.text"];

fn caller(reg: &Registry) -> Caller {
    let principal = zn_auth::Principal {
        tenant: TenantId(9),
        user: 4,
        roles: vec!["demo:user".into()],
        company: 2,
        companies: vec![2],
        tz: zn_auth::UTC.to_owned(),
    };
    Caller::new(reg, principal, SystemTime::UNIX_EPOCH, Some(0))
        .unwrap_or_else(|| panic!("the principal's company is among its companies"))
}

/// The plan of a page of `fields`, sorted by the weight.
fn planned<'a>(reg: &'a Registry, caller: &Caller, fields: &[&'a str]) -> Plan<'a> {
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let made = || -> Result<Plan<'a>, ApiError> {
        let sel = select(
            &reg.rights(item, &caller.roles),
            Some(fields),
            Defaults::Columns,
        )?;
        let select = Select {
            tenant: caller.tenant(),
            from: root(item)?,
            columns: sel.columns.clone(),
            filter: Cond::True,
            order: vec![OrderBy {
                col: sys("weight")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(10),
            offset: None,
        };
        let mut compiler = Compiler::new(reg, &caller.ctx);
        plan(reg, caller, &mut compiler, item, &sel, select, 5)
    };
    made().unwrap_or_else(|e| panic!("{}", e.message))
}

/// A mask on the columns `names` of `table`, shown where its id is above 20.
fn mask(table: &TableRef, names: &[&str]) -> Mask {
    Mask {
        columns: names
            .iter()
            .map(|n| ident(n).unwrap_or_else(|e| panic!("{}", e.message)))
            .collect(),
        shown: Cond::Cmp {
            col: at(
                &table.alias,
                &ident("id").unwrap_or_else(|e| panic!("{}", e.message)),
            ),
            op: CmpOp::Gt,
            value: Value::Int(20),
        },
    }
}

fn child(id: i64, columns: usize, hidden: Vec<usize>) -> NestedRow {
    let mut row = vec![None; columns];
    row[0] = Some(Value::Int(id));
    NestedRow {
        columns: row,
        refs: vec![],
        files: vec![],
        deferred: vec![],
        hidden,
    }
}

fn record(plan: &Plan<'_>, id: i64, hidden: Vec<usize>, children: Vec<NestedRow>) -> ReadRow {
    let own = child(id, plan.read.root.columns.len(), hidden);
    ReadRow {
        columns: own.columns,
        refs: vec![],
        files: vec![],
        nested: vec![NestedRows {
            rows: children,
            more: false,
        }],
        deferred: vec![],
        hidden: own.hidden,
    }
}

fn found(rows: Vec<ReadRow>) -> ReadRows {
    ReadRows {
        rows,
        bytes: 1 << 16,
        ..ReadRows::default()
    }
}

fn parsed(body: Result<Body, ApiError>) -> Json {
    let body = body.unwrap_or_else(|e| panic!("{}", e.message));
    serde_json::from_slice(&body.bytes).unwrap_or_else(|e| panic!("{e}"))
}

/// The keys of an answer as written, which are in byte order.
fn in_order(body: &Json, text: &[u8]) {
    let again = serde_json::to_vec(body).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        String::from_utf8_lossy(&again),
        String::from_utf8_lossy(text)
    );
}

#[test]
fn a_page_names_the_records_of_each_masked_field() {
    let reg = demo();
    let caller = caller(&reg);
    let mut plan = planned(&reg, &caller, &FIELDS);
    let (root, notes) = (
        plan.read.root.from.clone(),
        plan.read.nested[0].from.clone(),
    );
    let width = plan.read.nested[0].columns.len();
    plan.read.masks = vec![mask(&root, &["weight", "group"]), mask(&root, &["title"])];
    plan.read.nested[0].masks = vec![mask(&notes, &["text"])];
    let rows = vec![
        record(&plan, 15, vec![0, 1], vec![child(7, width, vec![0])]),
        record(
            &plan,
            12,
            vec![0],
            vec![child(3, width, vec![]), child(2, width, vec![0])],
        ),
        record(&plan, 16, vec![], vec![]),
    ];
    let Ok(body) = plan.write(found(rows), None, true) else {
        panic!("written");
    };
    let answer = parsed(Ok(Body {
        bytes: body.bytes.clone(),
        ..Body::default()
    }));
    assert_eq!(
        answer["masked"],
        json!({ "group": [12, 15], "notes.text": [2, 7], "title": [15], "weight": [12, 15] })
    );
    // The value is there, as null: a client sees which field it is.
    assert_eq!(answer["records"][0]["weight"], Json::Null);
    in_order(&answer, &body.bytes);
}

#[test]
fn nothing_hidden_writes_no_side_table() {
    let reg = demo();
    let caller = caller(&reg);
    let mut plan = planned(&reg, &caller, &FIELDS);
    let rows = vec![record(&plan, 15, vec![], vec![])];
    let plain = parsed(plan.write(found(rows.clone()), None, true));
    assert!(plain.get("masked").is_none(), "{plain}");
    // A mask that hides no row of the page leaves the answer as it is.
    plan.read.masks = vec![mask(&plan.read.root.from.clone(), &["weight"])];
    assert_eq!(parsed(plan.write(found(rows), None, true)), plain);
}

/// A sort key the request did not name is read for the cursor and never returned: nothing names it.
#[test]
fn a_hidden_sort_key_nobody_asked_for_is_not_named() {
    let reg = demo();
    let caller = caller(&reg);
    let mut plan = planned(&reg, &caller, &["title", "notes.text"]);
    assert!(
        plan.read.root.columns.len() > plan.fields.len(),
        "the weight is read for the cursor"
    );
    plan.read.masks = vec![mask(&plan.read.root.from.clone(), &["weight"])];
    let rows = vec![record(&plan, 15, vec![0], vec![])];
    let answer = parsed(plan.write(found(rows), None, false));
    assert!(answer.get("masked").is_none(), "{answer}");
}

#[test]
fn a_page_of_one_list_names_its_fields_alone() {
    let reg = demo();
    let caller = caller(&reg);
    let mut plan = planned(&reg, &caller, &FIELDS);
    let notes = plan.read.nested[0].from.clone();
    let width = plan.read.nested[0].columns.len();
    plan.read.nested[0].masks = vec![mask(&notes, &["text"])];
    let rows = vec![record(
        &plan,
        15,
        vec![],
        vec![child(7, width, vec![0]), child(8, width, vec![])],
    )];
    let Ok(Some(body)) = plan.list(found(rows)) else {
        panic!("written");
    };
    let answer = parsed(Ok(Body {
        bytes: body.bytes.clone(),
        ..Body::default()
    }));
    assert_eq!(answer["masked"], json!({ "text": [7] }));
    in_order(&answer, &body.bytes);
}

/// The records of a group take the plan's masks, moved to their alias, and the page names what they
/// hide once, over all groups.
#[test]
fn the_groups_records_take_the_plans_masks() {
    let reg = demo();
    let caller = caller(&reg);
    let fields = ["title", "weight", "group"];
    let mut plan = planned(&reg, &caller, &fields);
    plan.read.masks = vec![mask(&plan.read.root.from.clone(), &["weight", "group"])];
    let alias = ident("g9").unwrap_or_else(|e| panic!("{}", e.message));
    let records = plan
        .group_records(&alias, &[], &Cond::True, 3, KeyPath::Index)
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        records.masks,
        [mask(
            &TableRef {
                table: records.from.table.clone(),
                alias,
            },
            &["weight", "group"]
        )]
    );
    let width = plan.read.root.columns.len();
    let group = |rows: Vec<NestedRow>| GroupRow {
        keys: vec![],
        values: vec![Some(Value::Int(2))],
        key_refs: vec![],
        records: NestedRows { rows, more: false },
    };
    let page = GroupedRows {
        groups: vec![
            group(vec![child(5, width, vec![0]), child(6, width, vec![])]),
            group(vec![child(4, width, vec![0])]),
        ],
        cut: false,
        bytes: 1 << 16,
        memory: Memory::default(),
    };
    let Ok(body) = plan.write_group(page, &[], &plan.keys, None) else {
        panic!("written");
    };
    let answer = parsed(Ok(Body {
        bytes: body.bytes.clone(),
        ..Body::default()
    }));
    assert_eq!(
        answer["masked"],
        json!({ "group": [4, 5], "weight": [4, 5] })
    );
    in_order(&answer, &body.bytes);
}
