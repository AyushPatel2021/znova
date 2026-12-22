#![allow(clippy::unwrap_used)]

use super::*;

fn ops() -> Vec<DdlOp> {
    let role = AppRole::new(Ident::new("zn_app").unwrap()).unwrap();
    tables(&role).unwrap()
}

fn sql() -> String {
    ops()
        .iter()
        .flat_map(DdlOp::statements)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_four_tables_are_tenant_tables_with_their_keys_first() {
    let all = ops();
    let created: Vec<(&str, Vec<&str>)> = all
        .iter()
        .filter_map(|op| match op {
            DdlOp::CreateTable(t) => Some((
                t.table.as_str(),
                t.primary_key.columns.iter().map(Ident::as_str).collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        created,
        [
            (BLOB_TABLE, vec![TENANT_COLUMN, "id"]),
            (FILE_TABLE, vec![TENANT_COLUMN, "id"]),
            (DERIVED_TABLE, vec![TENANT_COLUMN, "blob_id", "kind"]),
            (TRASH_TABLE, vec![TENANT_COLUMN, "blob_id"]),
        ]
    );
    let sql = sql();
    for t in [BLOB_TABLE, FILE_TABLE, DERIVED_TABLE, TRASH_TABLE] {
        assert!(
            sql.contains(&format!(
                "ALTER TABLE \"{t}\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"
            )),
            "{t}: {sql}"
        );
        assert!(
            sql.contains(&format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON \"{t}\" TO \"zn_app\""
            )),
            "{t}: {sql}"
        );
    }
}

#[test]
fn every_index_and_foreign_key_leads_with_the_tenant() {
    let mut indexes = Vec::new();
    let mut keys = Vec::new();
    for op in ops() {
        match op {
            DdlOp::CreateIndex(i) => {
                assert_eq!(i.columns[0].as_str(), TENANT_COLUMN, "{}", i.name.as_str());
                indexes.push((i.name.as_str().to_owned(), i.unique));
            }
            DdlOp::AddForeignKey(fk) => {
                assert_eq!(fk.columns[0].as_str(), TENANT_COLUMN);
                assert_eq!(
                    fk.ref_columns.iter().map(Ident::as_str).collect::<Vec<_>>(),
                    [TENANT_COLUMN, "id"]
                );
                keys.push((
                    fk.name.as_str().to_owned(),
                    fk.ref_table.as_str().to_owned(),
                    fk.on_delete,
                ));
            }
            _ => {}
        }
    }
    assert_eq!(
        indexes,
        [
            ("zn_blob__sha256__uq".to_owned(), true),
            ("zn_file__blob_id__ix".to_owned(), false),
            ("zn_file__created_by__ix".to_owned(), false),
            ("zn_file_derived__derived_id__ix".to_owned(), false),
            ("zn_blob_trash__deleted_at__ix".to_owned(), false),
        ]
    );
    assert_eq!(
        keys,
        [
            (
                "zn_file__blob_id__fk".to_owned(),
                BLOB_TABLE.to_owned(),
                OnDelete::Restrict
            ),
            (
                "zn_file_derived__blob_id__fk".to_owned(),
                BLOB_TABLE.to_owned(),
                OnDelete::Cascade
            ),
            (
                "zn_file_derived__derived_id__fk".to_owned(),
                BLOB_TABLE.to_owned(),
                OnDelete::Restrict
            ),
        ]
    );
    // The uploader's files in id order.
    let sql = sql();
    assert!(
        sql.contains("ON \"zn_file\" (\"tenant_id\", \"created_by\", \"id\")"),
        "{sql}"
    );
}

#[test]
fn the_checks_bound_the_hash_size_states_and_texts() {
    let sql = sql();
    for check in [
        "CONSTRAINT \"zn_blob__sha256__ck\" CHECK (octet_length(\"sha256\") = 32)",
        "CONSTRAINT \"zn_blob__size__ck\" CHECK (\"size\" >= 0)",
        "CONSTRAINT \"zn_blob__state__ck\" CHECK (\"state\" IN (E'storing', E'pending', E'clean', E'rejected', E'unscannable'))",
        "CONSTRAINT \"zn_blob__reason__ck\" CHECK (\"reason\" IN (E'infected', E'archive', E'image', E'type', E'svg'))",
        "CONSTRAINT \"zn_blob__type__ck\" CHECK (char_length(\"type\") <= 255)",
        "CONSTRAINT \"zn_file__name__ck\" CHECK (octet_length(\"name\") BETWEEN 1 AND 1024)",
        "CONSTRAINT \"zn_file__model__ck\" CHECK (char_length(\"model\") <= 127)",
        "CONSTRAINT \"zn_file__field__ck\" CHECK (char_length(\"field\") <= 127)",
        "CONSTRAINT \"zn_file_derived__kind__ck\" CHECK (char_length(\"kind\") <= 64)",
    ] {
        assert!(sql.contains(check), "{check}\n{sql}");
    }
    // A reason is optional: a blob that is not rejected has none, which the check lets through.
    assert!(sql.contains("\"reason\" text,"), "{sql}");
}

#[test]
fn the_trash_outlives_its_blob_row() {
    let trash_keys = ops()
        .iter()
        .filter(|op| matches!(op, DdlOp::AddForeignKey(fk) if fk.table.as_str() == TRASH_TABLE))
        .count();
    assert_eq!(trash_keys, 0);
}
