use zn_sql::Ident;
use zn_sql::ddl::{ForeignKey, OnDelete};

use super::{CascadeWait, changes, letter};

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn fk(on_delete: OnDelete, replace: bool) -> ForeignKey {
    ForeignKey {
        table: id("zt_line"),
        name: id("zt_line__head__fk"),
        columns: vec![id("tenant_id"), id("head")],
        ref_table: id("zt_head"),
        ref_columns: vec![id("tenant_id"), id("id")],
        on_delete,
        replace,
    }
}

#[test]
fn the_wait_holds_from_none_to_a_day() {
    assert_eq!(CascadeWait::default(), CascadeWait::DEFAULT);
    assert_eq!(CascadeWait::DEFAULT.get().as_millis(), 900_000);
    assert_eq!(
        CascadeWait::parse(" 0 ").map(CascadeWait::get),
        Ok(std::time::Duration::ZERO)
    );
    assert_eq!(
        CascadeWait::parse("86400000").map(|w| w.get().as_millis()),
        Ok(86_400_000)
    );
    for refused in ["86400001", "-1", "1.5", "", "fifteen"] {
        assert_eq!(
            CascadeWait::parse(refused).map_err(|e| e.code()),
            Err("ZN-M102"),
            "{refused:?}"
        );
    }
    assert_eq!(
        CascadeWait::new(CascadeWait::MAX_MS + 1).map_err(|e| e.code()),
        Err("ZN-M102")
    );
    let long = "9".repeat(40);
    let quoted = CascadeWait::parse(&long).map_err(|e| e.to_string());
    assert!(
        quoted
            .as_ref()
            .is_err_and(|t| t.contains(&"9".repeat(32)) && !t.contains(&"9".repeat(33))),
        "{quoted:?}"
    );
    let read = |value: Option<&str>| {
        CascadeWait::from_vars(|name| {
            assert_eq!(name, CascadeWait::VAR);
            value.map(str::to_owned)
        })
    };
    assert_eq!(read(None), Ok(CascadeWait::DEFAULT));
    assert_eq!(read(Some("50")).map(|w| w.get().as_millis()), Ok(50));
    assert_eq!(read(Some("x")).map_err(|e| e.code()), Err("ZN-M102"));
}

#[test]
fn a_key_changes_the_edges_only_when_postgres_lacks_it_as_planned() {
    // Without replace: only an absent key is added.
    assert!(changes(&fk(OnDelete::Cascade, false), None));
    assert!(!changes(&fk(OnDelete::Cascade, false), Some('c')));
    assert!(!changes(&fk(OnDelete::Cascade, false), Some('r')));
    // With replace: absent, or held with another action.
    assert!(changes(&fk(OnDelete::Cascade, true), None));
    assert!(changes(&fk(OnDelete::Cascade, true), Some('r')));
    assert!(!changes(&fk(OnDelete::Cascade, true), Some('c')));
    assert!(!changes(&fk(OnDelete::Restrict, true), Some('r')));
    let null = OnDelete::SetNull(vec![id("head")]);
    assert_eq!(letter(&null), 'n');
    assert!(!changes(&fk(null.clone(), true), Some('n')));
    assert!(changes(&fk(null, true), Some('a')));
}
