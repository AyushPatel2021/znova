//! The id runs a bulk insert answers: their map from position to id, and the check that they cover
//! each model's rows once.

use super::*;
use crate::query::Insert;

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

/// A page of models with `rows` rows each (one text column).
fn page(rows: &[usize]) -> Bulk {
    Bulk {
        tenant: TenantId(1),
        models: rows
            .iter()
            .map(|n| BulkModel {
                insert: Insert {
                    tenant: TenantId(1),
                    table: id("t"),
                    alias: id("t"),
                    columns: vec![id("name")],
                    computed: vec![],
                    rows: vec![vec![None]; *n],
                    returning: vec![],
                    money: vec![],
                },
                kinds: vec![Kind::Text],
                fill: vec![],
                guard: vec![],
                parent: None,
                runs: None,
            })
            .collect(),
    }
}

fn run(m: i64, first: i64, first_id: i64, length: i64) -> crate::Row {
    vec![
        Some(Value::Int(m)),
        Some(Value::Int(first)),
        Some(Value::Int(first_id)),
        Some(Value::Int(length)),
    ]
}

#[test]
fn a_run_maps_its_positions_and_no_other() {
    let r = IdRun {
        model: 0,
        first: 3,
        first_id: 100,
        length: 2,
    };
    assert_eq!(r.id_of(2), None);
    assert_eq!(r.id_of(3), Some(100));
    assert_eq!(r.id_of(4), Some(101));
    assert_eq!(r.id_of(5), None);
    let past = IdRun {
        model: 0,
        first: i64::MAX,
        first_id: 1,
        length: 2,
    };
    assert_eq!(
        past.id_of(i64::MAX),
        None,
        "a run past the integers holds nothing"
    );
    let high = IdRun {
        model: 0,
        first: 1,
        first_id: i64::MAX,
        length: 2,
    };
    assert_eq!(high.id_of(1), Some(i64::MAX));
    assert_eq!(high.id_of(2), None, "an id past the integers is none");
}

#[test]
fn runs_that_cover_each_model_once_are_answered() {
    let q = page(&[3, 0, 2]);
    let rows = vec![run(0, 1, 10, 2), run(0, 3, 20, 1), run(2, 1, 5, 2)];
    let runs = runs_of(&rows, &q).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(
        runs[1],
        IdRun {
            model: 0,
            first: 3,
            first_id: 20,
            length: 1
        }
    );
    assert_eq!(runs[2].model, 2);
}

#[test]
fn runs_out_of_shape_are_refused() {
    let q = page(&[3]);
    let refused = |rows: Vec<crate::Row>| runs_of(&rows, &q).unwrap_err().code();
    // A gap, an overlap, too few, too many, a run of length 0, of no model, a negative model, not
    // four integers.
    assert_eq!(refused(vec![run(0, 1, 10, 1), run(0, 3, 20, 1)]), "ZN-S322");
    assert_eq!(refused(vec![run(0, 1, 10, 2), run(0, 2, 20, 2)]), "ZN-S322");
    assert_eq!(refused(vec![run(0, 1, 10, 2)]), "ZN-S322");
    assert_eq!(refused(vec![run(0, 1, 10, 4)]), "ZN-S322");
    assert_eq!(refused(vec![run(0, 1, 10, 0), run(0, 1, 10, 3)]), "ZN-S322");
    assert_eq!(refused(vec![run(0, 1, 10, 3), run(1, 1, 5, 1)]), "ZN-S322");
    assert_eq!(refused(vec![run(-1, 1, 10, 3)]), "ZN-S322");
    assert_eq!(refused(vec![vec![Some(Value::Int(0))]]), "ZN-S322");
    let mut text = run(0, 1, 10, 3);
    text[3] = Some(Value::Text("3".into()));
    assert_eq!(refused(vec![text]), "ZN-S322");
    let mut long = run(0, 1, 10, 3);
    long.push(None);
    assert_eq!(refused(vec![long]), "ZN-S322");
    assert_eq!(
        refused(vec![run(0, 1, 10, 1), run(0, 2, 10, i64::MAX)]),
        "ZN-S322",
        "a run past the integers"
    );
}

#[test]
fn an_array_fits_up_to_the_largest_field_value() {
    assert!(array_fits(0));
    assert!(array_fits(MAX_ARRAY_BYTES));
    assert!(!array_fits(MAX_ARRAY_BYTES + 1));
    assert_eq!(MAX_ARRAY_BYTES, (1 << 30) - 1);
}
