#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

#[test]
fn a_page_carries_the_mark_and_the_changed_hosts() {
    let page = page_rows(vec![
        vec![
            Some(text("10:12:10")),
            Some(Value::Int(10)),
            Some(text("a.example")),
            Some(Value::Int(3)),
        ],
        vec![
            Some(text("10:12:10")),
            Some(Value::Int(11)),
            Some(text("b.example")),
            Some(Value::Int(3)),
        ],
    ])
    .unwrap();
    assert_eq!(page.mark, ChangeMark("10:12:10".to_owned()));
    assert_eq!(page.pruned, 3, "the rows the retention deleted");
    assert_eq!(
        page.hosts,
        [
            HostChange {
                txid: 10,
                host: "a.example".to_owned()
            },
            HostChange {
                txid: 11,
                host: "b.example".to_owned()
            }
        ]
    );
    let nothing = page_rows(vec![vec![
        Some(text("12:12:")),
        None,
        None,
        Some(Value::Int(0)),
    ]])
    .unwrap();
    assert_eq!(
        (nothing.mark, nothing.hosts),
        (ChangeMark("12:12:".to_owned()), vec![])
    );
    assert_eq!(format!("{:?}", page.mark), "ChangeMark(10:12:10)");
}

#[test]
fn a_page_of_another_shape_is_refused() {
    let zero = || Some(Value::Int(0));
    for rows in [
        vec![],
        vec![vec![None, None, None, zero()]],
        vec![vec![Some(text("1:1:")), Some(Value::Int(1)), None, zero()]],
        vec![vec![
            Some(text("1:1:")),
            None,
            Some(text("a.example")),
            zero(),
        ]],
        vec![vec![Some(text("1:1:")), None, None]],
        vec![vec![Some(text("1:1:")), None, None, None]],
        vec![vec![Some(text("1:1:")), None, None, Some(Value::Int(-1))]],
        vec![vec![
            Some(text("1:1:")),
            Some(text("1")),
            Some(text("a.example")),
            zero(),
        ]],
    ] {
        let e = page_rows(rows.clone()).expect_err("another shape");
        assert_eq!(e.code(), "ZN-S322", "{rows:?}");
    }
}

#[test]
fn the_triggers_only_insert_and_reads_prune_past_twice_the_ttl() {
    // The triggers only insert: no writer ever deletes, so none locks another writer's rows.
    assert!(!CHANGED_BODY.contains("DELETE FROM"), "{CHANGED_BODY}");
    assert!(HOST_CHANGES.contains("FOR UPDATE SKIP LOCKED"));
    // Twice the longest host cache TTL (ZN_TENANT_CACHE_SECONDS, at most an hour).
    assert_eq!(CHANGES_KEPT_SECONDS, 2 * 3_600);
    assert!(CHANGED_BODY.contains(CHANGE_TABLE));
    assert!(CHANGED_BODY.contains(&format!("'{TENANT_TABLE}'")));
    assert!(CHANGED_BODY.contains(&format!("%I.{HOST_TABLE}")));
}

#[test]
fn the_change_log_is_a_control_table_with_its_triggers() {
    let role = AppRole::new(Ident::new("zn_control").unwrap()).unwrap();
    let ops = tenant_changes(&role).unwrap();
    let [
        DdlOp::CreateControlTable(table),
        DdlOp::CreateIndex(at),
        DdlOp::CreateIndex(tenant_hosts),
        DdlOp::Function(f),
        DdlOp::Trigger(tenant),
        DdlOp::Trigger(host),
    ] = ops.as_slice()
    else {
        panic!("{ops:?}");
    };
    assert_eq!(table.table.as_str(), CHANGE_TABLE);
    assert_eq!(table.control_role.as_ref(), Some(&role));
    let key: Vec<&str> = table
        .primary_key
        .columns
        .iter()
        .map(Ident::as_str)
        .collect();
    assert_eq!(key, ["txid", "host"], "the keyset of a page");
    assert_eq!(
        (at.table.as_str(), at.columns.len(), at.unique),
        (CHANGE_TABLE, 1, false)
    );
    assert_eq!(
        (
            tenant_hosts.table.as_str(),
            tenant_hosts.columns[0].as_str()
        ),
        (HOST_TABLE, "tenant_id")
    );
    assert!(!tenant_hosts.unique);
    assert_eq!(f.name().as_str(), CHANGED_FUNCTION);
    assert!(!f.is_definer());
    assert_eq!(
        (tenant.table().as_str(), tenant.events()),
        (TENANT_TABLE, [TriggerEvent::Update].as_slice())
    );
    assert_eq!(
        (host.table().as_str(), host.events().len()),
        (HOST_TABLE, 3)
    );
    assert_eq!(tenant.function(), f.name());
    assert_eq!(host.function(), f.name());
}
