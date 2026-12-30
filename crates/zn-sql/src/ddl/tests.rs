use serde_json::json;

use super::render::quote;
use super::*;

fn id(name: &str) -> Ident {
    Ident::new(name).expect("valid identifier")
}

fn text(s: &str) -> SqlText {
    SqlText::new(s).expect("no NUL")
}

fn one(op: &DdlOp) -> String {
    let mut statements = op.statements();
    assert_eq!(statements.len(), 1, "{statements:?}");
    statements.remove(0)
}

fn col(name: &str, ty: ColumnType, not_null: bool, default: Option<DefaultExpr>) -> Column {
    Column {
        name: id(name),
        ty,
        not_null,
        default,
    }
}

fn plain(name: &str, ty: ColumnType, not_null: bool, default: Option<DefaultExpr>) -> TableColumn {
    TableColumn::Plain(col(name, ty, not_null, default))
}

fn value(literal: Literal) -> DefaultExpr {
    DefaultExpr::Value(literal)
}

/// The two RLS statements every new table gets after its `CREATE TABLE`.
/// The RLS and grant statements every new table gets after its `CREATE TABLE`; the policy uses the
/// shared contract expression verbatim.
fn rls(table: &str) -> [String; 3] {
    let tenant = crate::TENANT_POLICY_EXPR;
    assert_eq!(
        tenant,
        "\"tenant_id\" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)"
    );
    [
        format!("ALTER TABLE \"{table}\" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"),
        format!("CREATE POLICY \"tenant\" ON \"{table}\" USING ({tenant}) WITH CHECK ({tenant})"),
        format!("GRANT SELECT, INSERT, UPDATE, DELETE ON \"{table}\" TO \"zn_app\""),
    ]
}

#[test]
fn literals_are_checked() {
    assert!(SqlText::new("a\0b").is_none());
    assert_eq!(text("x").as_str(), "x");
    assert!(Json::new(&json!({"a": ["\u{0}"]})).is_none());
    assert!(Json::new(&json!({"a\u{0}": 1})).is_none());
    // Read back from its text, it stays that text; a text `new` refuses is refused.
    let from = |s: &str| Json::from_text(s).map(|j| j.text().as_str().to_owned());
    assert_eq!(from("{\"a\":1.10}").as_deref(), Some("{\"a\":1.10}"));
    assert_eq!(from("{\"a\":\"\\u0000\"}"), None);
    assert_eq!(from("{\"a\":"), None);
    assert_eq!(
        Json::new(&json!({"a": [1, true, null, "s"]}))
            .expect("valid")
            .text()
            .as_str(),
        r#"{"a":[1,true,null,"s"]}"#
    );
    for good in ["0", "-12.50", "007.5"] {
        assert!(Decimal::new(good).is_some(), "{good}");
    }
    for bad in ["", "-", "1.", ".5", "1e3", "1.2.3", "+1", "1,5"] {
        assert!(Decimal::new(bad).is_none(), "{bad}");
    }
    let d = Decimal::new("-007.250").expect("valid");
    assert_eq!((d.integer_digits(), d.fraction_digits()), (1, 2));
    let whole = Decimal::new("0").expect("valid");
    assert_eq!((whole.integer_digits(), whole.fraction_digits()), (0, 0));
}

#[test]
fn quoting_escapes_quotes_and_backslashes() {
    assert_eq!(quote(&text(r"it's a \n")), r"E'it''s a \\n'");
    assert_eq!(quote(&text("")), "E''");
}

/// A length check and two enum checks, the second with no keys.
fn sample_checks() -> Vec<NamedCheck> {
    vec![
        NamedCheck {
            name: id("crm_lead__name__ck"),
            check: Check::MaxChars {
                column: id("name"),
                max: 120,
            },
        },
        NamedCheck {
            name: id("crm_lead__stage__ck"),
            check: Check::OneOf {
                column: id("stage"),
                values: vec![text("new"), text("won")],
            },
        },
        NamedCheck {
            name: id("crm_lead__kind__ck"),
            check: Check::OneOf {
                column: id("kind"),
                values: vec![],
            },
        },
    ]
}

#[test]
fn create_table_renders_every_column_form_and_forces_rls() {
    let decimal = Decimal::new("1.50").expect("valid");
    let json = Json::new(&json!({"k": "v"})).expect("valid");
    let op = DdlOp::CreateTable(CreateTable {
        table: id("crm_lead"),
        columns: vec![
            plain("tenant_id", ColumnType::Bigint, true, None),
            TableColumn::Identity(Identity {
                column: id("id"),
                sequence: id("crm_lead__id__seq"),
                start: 1,
                generated: Generated::Always,
            }),
            plain(
                "created_at",
                ColumnType::Timestamptz,
                true,
                Some(DefaultExpr::Now),
            ),
            plain(
                "name",
                ColumnType::Text,
                true,
                Some(value(Literal::Text(text("o'k")))),
            ),
            plain(
                "active",
                ColumnType::Boolean,
                false,
                Some(value(Literal::Bool(true))),
            ),
            plain(
                "closed",
                ColumnType::Boolean,
                false,
                Some(value(Literal::Bool(false))),
            ),
            plain(
                "count",
                ColumnType::Bigint,
                false,
                Some(value(Literal::Int(-3))),
            ),
            plain(
                "amount",
                ColumnType::Numeric(Some((12, 2))),
                false,
                Some(value(Literal::Decimal(decimal))),
            ),
            plain("fee", ColumnType::Numeric(None), false, None),
            plain("due", ColumnType::Date, false, None),
            plain(
                "data",
                ColumnType::Jsonb,
                false,
                Some(value(Literal::Json(json))),
            ),
        ],
        primary_key: PrimaryKey {
            name: id("crm_lead__id__pk"),
            columns: vec![id("tenant_id"), id("id")],
        },
        checks: sample_checks(),
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    });
    let mut expected = vec![
        "CREATE TABLE \"crm_lead\" (\n  \"tenant_id\" bigint NOT NULL,\n  \
         \"id\" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \"crm_lead__id__seq\" START WITH 1 \
         MAXVALUE 9007199254740991),\n  \
         \"created_at\" timestamptz NOT NULL DEFAULT now(),\n  \
         \"name\" text NOT NULL DEFAULT E'o''k',\n  \"active\" boolean DEFAULT true,\n  \
         \"closed\" boolean DEFAULT false,\n  \"count\" bigint DEFAULT -3,\n  \
         \"amount\" numeric(12, 2) DEFAULT 1.50,\n  \"fee\" numeric,\n  \"due\" date,\n  \
         \"data\" jsonb DEFAULT E'{\"k\":\"v\"}'::jsonb,\n  \
         CONSTRAINT \"crm_lead__id__pk\" PRIMARY KEY (\"tenant_id\", \"id\"),\n  \
         CONSTRAINT \"crm_lead__name__ck\" CHECK (char_length(\"name\") <= 120),\n  \
         CONSTRAINT \"crm_lead__stage__ck\" CHECK (\"stage\" IN (E'new', E'won')),\n  \
         CONSTRAINT \"crm_lead__kind__ck\" CHECK (\"kind\" IS NULL)\n)"
            .to_owned(),
    ];
    expected.extend(rls("crm_lead"));
    expected.push("GRANT USAGE, SELECT ON SEQUENCE \"crm_lead__id__seq\" TO \"zn_app\"".to_owned());
    assert_eq!(op.statements(), expected);
    assert_eq!(op.lock(), Lock::NewObject);
    assert!(op.in_transaction());
}

#[test]
fn link_table() {
    let op = DdlOp::CreateLinkTable {
        table: id("crm_lead__tags"),
        source: id("source"),
        target: id("target"),
        primary_key: id("crm_lead__tags__link__pk"),
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    };
    let mut expected = vec![
        "CREATE TABLE \"crm_lead__tags\" (\n  \"tenant_id\" bigint NOT NULL,\n  \"source\" bigint NOT NULL,\n  \
         \"target\" bigint NOT NULL,\n  \
         CONSTRAINT \"crm_lead__tags__link__pk\" PRIMARY KEY (\"tenant_id\", \"source\", \"target\")\n)"
            .to_owned(),
    ];
    expected.extend(rls("crm_lead__tags"));
    assert_eq!(op.statements(), expected);
    assert_eq!(op.lock(), Lock::NewObject);
}

#[test]
fn column_changes() {
    let t = id("crm_lead");
    let add = DdlOp::AddColumn {
        table: t.clone(),
        column: col(
            "score",
            ColumnType::Bigint,
            true,
            Some(value(Literal::Int(0))),
        ),
    };
    assert_eq!(
        one(&add),
        "ALTER TABLE \"crm_lead\" ADD COLUMN \"score\" bigint NOT NULL DEFAULT 0"
    );
    let set = DdlOp::SetDefault {
        table: t.clone(),
        column: id("score"),
        default: Some(DefaultExpr::Value(Literal::Int(5))),
    };
    assert_eq!(
        one(&set),
        "ALTER TABLE \"crm_lead\" ALTER COLUMN \"score\" SET DEFAULT 5"
    );
    let unset = DdlOp::SetDefault {
        table: t.clone(),
        column: id("score"),
        default: None,
    };
    assert_eq!(
        one(&unset),
        "ALTER TABLE \"crm_lead\" ALTER COLUMN \"score\" DROP DEFAULT"
    );
    let relax = DdlOp::DropNotNull {
        table: t,
        column: id("score"),
    };
    assert_eq!(
        one(&relax),
        "ALTER TABLE \"crm_lead\" ALTER COLUMN \"score\" DROP NOT NULL"
    );
    for op in [&add, &set, &unset, &relax] {
        assert_eq!(op.lock(), Lock::AccessExclusive);
        assert!(op.in_transaction());
    }
}

#[test]
fn indexes_run_outside_transactions() {
    let mut index = Index {
        name: id("crm_lead__email__ix"),
        table: id("crm_lead"),
        columns: vec![id("tenant_id"), id("email")],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    let plain = DdlOp::CreateIndex(index.clone());
    assert_eq!(
        one(&plain),
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"crm_lead__email__ix\" ON \"crm_lead\" (\"tenant_id\", \"email\")"
    );
    index.unique = true;
    assert_eq!(
        one(&DdlOp::CreateIndex(index.clone())),
        "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"crm_lead__email__ix\" ON \"crm_lead\" (\"tenant_id\", \"email\")"
    );
    index.unique = false;
    index.columns.push(id("id"));
    index.desc_nulls_last = vec![id("email")];
    assert_eq!(
        one(&DdlOp::CreateIndex(index)),
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"crm_lead__email__ix\" ON \"crm_lead\" (\"tenant_id\", \"email\" DESC NULLS LAST, \"id\")"
    );
    let drop = DdlOp::DropIndex {
        name: id("crm_lead__email__ix"),
    };
    assert_eq!(
        one(&drop),
        "DROP INDEX CONCURRENTLY IF EXISTS \"crm_lead__email__ix\""
    );
    for op in [&plain, &drop] {
        assert!(!op.in_transaction());
        assert_eq!(op.lock(), Lock::ShareUpdateExclusive);
    }
}

fn fk(on_delete: OnDelete, replace: bool) -> DdlOp {
    DdlOp::AddForeignKey(ForeignKey {
        table: id("crm_lead"),
        name: id("crm_lead__owner__fk"),
        columns: vec![id("tenant_id"), id("owner")],
        ref_table: id("base_user"),
        ref_columns: vec![id("tenant_id"), id("id")],
        on_delete,
        replace,
    })
}

#[test]
fn foreign_keys_are_composite_and_not_valid() {
    let head = "ALTER TABLE \"crm_lead\" ";
    let body = "ADD CONSTRAINT \"crm_lead__owner__fk\" FOREIGN KEY (\"tenant_id\", \"owner\") \
                REFERENCES \"base_user\" (\"tenant_id\", \"id\") ON DELETE";
    assert_eq!(
        one(&fk(OnDelete::Restrict, false)),
        format!("{head}{body} RESTRICT NOT VALID")
    );
    assert_eq!(
        one(&fk(OnDelete::Cascade, false)),
        format!("{head}{body} CASCADE NOT VALID")
    );
    let set_null = fk(OnDelete::SetNull(vec![id("owner")]), true);
    assert_eq!(
        one(&set_null),
        format!(
            "{head}DROP CONSTRAINT IF EXISTS \"crm_lead__owner__fk\", {body} SET NULL (\"owner\") NOT VALID"
        )
    );
    assert_eq!(fk(OnDelete::Cascade, false).lock(), Lock::ShareRowExclusive);
    assert_eq!(set_null.lock(), Lock::AccessExclusive);
}

#[test]
fn checks_and_constraints() {
    let t = id("crm_lead");
    let named = NamedCheck {
        name: id("crm_lead__name__ck"),
        check: Check::MaxChars {
            column: id("name"),
            max: 80,
        },
    };
    let add = DdlOp::AddCheck {
        table: t.clone(),
        check: named.clone(),
        replace: false,
    };
    assert_eq!(
        one(&add),
        "ALTER TABLE \"crm_lead\" ADD CONSTRAINT \"crm_lead__name__ck\" CHECK (char_length(\"name\") <= 80) NOT VALID"
    );
    let replace = DdlOp::AddCheck {
        table: t.clone(),
        check: named,
        replace: true,
    };
    assert_eq!(
        one(&replace),
        "ALTER TABLE \"crm_lead\" DROP CONSTRAINT IF EXISTS \"crm_lead__name__ck\", \
         ADD CONSTRAINT \"crm_lead__name__ck\" CHECK (char_length(\"name\") <= 80) NOT VALID"
    );
    let drop = DdlOp::DropConstraint {
        table: t.clone(),
        name: id("crm_lead__name__ck"),
    };
    assert_eq!(
        one(&drop),
        "ALTER TABLE \"crm_lead\" DROP CONSTRAINT \"crm_lead__name__ck\""
    );
    let validate = DdlOp::ValidateConstraint {
        table: t,
        name: id("crm_lead__name__ck"),
    };
    assert_eq!(
        one(&validate),
        "ALTER TABLE \"crm_lead\" VALIDATE CONSTRAINT \"crm_lead__name__ck\""
    );
    assert_eq!(add.lock(), Lock::AccessExclusive);
    assert_eq!(drop.lock(), Lock::AccessExclusive);
    assert_eq!(validate.lock(), Lock::ShareUpdateExclusive);
}

#[test]
fn comments() {
    let table = DdlOp::Comment {
        on: CommentOn::Table(id("crm_lead")),
        text: text("A lead's \\ help"),
    };
    assert_eq!(
        one(&table),
        r#"COMMENT ON TABLE "crm_lead" IS E'A lead''s \\ help'"#
    );
    let column = DdlOp::Comment {
        on: CommentOn::Column {
            table: id("crm_lead"),
            column: id("name"),
        },
        text: text("Name"),
    };
    assert_eq!(
        one(&column),
        r#"COMMENT ON COLUMN "crm_lead"."name" IS E'Name'"#
    );
    assert_eq!(column.lock(), Lock::ShareUpdateExclusive);
}

#[test]
fn scripts_hold_notes_and_statements() {
    let link = DdlOp::CreateLinkTable {
        table: id("crm_lead__tags"),
        source: id("source"),
        target: id("target"),
        primary_key: id("crm_lead__tags__link__pk"),
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    };
    let drop = DdlOp::DropIndex {
        name: id("crm_lead__email__ix"),
    };
    let out = script(1500, None, [("first\nnote", &drop), ("link", &link)]);
    let mut expected = String::from(
        "SET lock_timeout = '1500ms';\n\n-- first note\nDROP INDEX CONCURRENTLY IF EXISTS \"crm_lead__email__ix\";\n\n-- link\nBEGIN;\n",
    );
    for statement in link.statements() {
        expected.push_str(&statement);
        expected.push_str(";\n");
    }
    expected.push_str("COMMIT;\n");
    assert_eq!(out, expected);
    assert_eq!(script(10, None, []), "SET lock_timeout = '10ms';\n");
    assert_eq!(
        drop.unit(),
        "DROP INDEX CONCURRENTLY IF EXISTS \"crm_lead__email__ix\""
    );
    let unit = link.unit();
    assert!(
        unit.starts_with("BEGIN;\nCREATE TABLE") && unit.ends_with(";\nCOMMIT"),
        "{unit}"
    );
}

/// The shared policy expression compares the column every planned table leads with to the setting
/// the database layer sets; renaming either side breaks this test, not isolation.
#[test]
fn the_policy_compares_the_tenant_column_with_the_tenant_setting() {
    let expr = crate::TENANT_POLICY_EXPR;
    assert!(
        expr.starts_with(&format!("\"{TENANT_COLUMN}\" = ")),
        "{expr}"
    );
    assert!(
        expr.contains(&format!(
            "current_setting('{}', true)",
            crate::TENANT_SETTING
        )),
        "{expr}"
    );
}

#[test]
fn bytes_columns_and_their_length_checks() {
    let op = DdlOp::CreateTable(CreateTable {
        table: id("zn_sample"),
        columns: vec![
            plain("tenant_id", ColumnType::Bigint, true, None),
            plain("seed", ColumnType::Bytea, true, None),
            plain("digest", ColumnType::Bytea, false, None),
        ],
        primary_key: PrimaryKey {
            name: id("zn_sample__seed__pk"),
            columns: vec![id("tenant_id"), id("seed")],
        },
        checks: vec![
            NamedCheck {
                name: id("zn_sample__seed__ck"),
                check: Check::Octets {
                    column: id("seed"),
                    min: 16,
                    max: 16,
                },
            },
            NamedCheck {
                name: id("zn_sample__digest__ck"),
                check: Check::Octets {
                    column: id("digest"),
                    min: 1,
                    max: 255,
                },
            },
        ],
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    });
    let first = op.statements().remove(0);
    assert_eq!(
        first,
        "CREATE TABLE \"zn_sample\" (\n  \"tenant_id\" bigint NOT NULL,\n  \
         \"seed\" bytea NOT NULL,\n  \"digest\" bytea,\n  \
         CONSTRAINT \"zn_sample__seed__pk\" PRIMARY KEY (\"tenant_id\", \"seed\"),\n  \
         CONSTRAINT \"zn_sample__seed__ck\" CHECK (octet_length(\"seed\") = 16),\n  \
         CONSTRAINT \"zn_sample__digest__ck\" CHECK (octet_length(\"digest\") BETWEEN 1 AND 255)\n)"
    );
    // An existing table gains one the same way as any other column.
    let add = DdlOp::AddColumn {
        table: id("zn_sample"),
        column: col("extra", ColumnType::Bytea, false, None),
    };
    assert!(one(&add).contains("\"extra\" bytea"), "{}", one(&add));
}

#[test]
fn an_append_only_table_keeps_reads_and_inserts_for_the_application_role() {
    let op = DdlOp::AppendOnly {
        table: id("zn_trail"),
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    };
    assert_eq!(
        one(&op),
        "REVOKE UPDATE, DELETE ON \"zn_trail\" FROM \"zn_app\""
    );
    assert!(op.in_transaction());
    assert_eq!(
        op.lock(),
        Lock::ShareUpdateExclusive,
        "reads and writes go on"
    );
    let by = DdlOp::AddColumn {
        table: id("zn_trail"),
        column: col(
            "written_as",
            ColumnType::Text,
            true,
            Some(DefaultExpr::SessionUser),
        ),
    };
    assert_eq!(
        one(&by),
        "ALTER TABLE \"zn_trail\" ADD COLUMN \"written_as\" text NOT NULL DEFAULT session_user"
    );
}

mod control;

mod function;

#[test]
fn a_read_grant_lets_another_framework_role_read_a_control_table() {
    let op = DdlOp::GrantRead {
        table: id("zn_migration"),
        role: AppRole::new(id("zn_control")).expect("a role"),
    };
    assert_eq!(
        one(&op),
        "GRANT SELECT ON \"zn_migration\" TO \"zn_control\""
    );
    assert!(op.in_transaction());
    assert_eq!(op.lock(), Lock::ShareUpdateExclusive);
}

#[test]
fn a_script_waits_longer_around_each_concurrent_op_only_when_asked() {
    let link = DdlOp::CreateLinkTable {
        table: id("sales_order__tags"),
        source: id("source"),
        target: id("target"),
        primary_key: id("sales_order__tags__link__pk"),
        app_role: AppRole::new(id("zn_app")).expect("an application role"),
    };
    let drop = DdlOp::DropIndex {
        name: id("sales_order__ref__ix"),
    };
    let ops = [("drop", &drop), ("link", &link)];
    let plain = script(3000, None, ops);
    let longer = script(3000, Some(600_000), ops);
    let mut expected = String::from(
        "SET lock_timeout = '3000ms';\n\n-- drop\nSET lock_timeout = '600000ms';\n\
         DROP INDEX CONCURRENTLY IF EXISTS \"sales_order__ref__ix\";\n\
         SET lock_timeout = '3000ms';\n\n-- link\n",
    );
    expected.push_str(&link.unit());
    expected.push_str(";\n");
    assert_eq!(longer, expected, "only the concurrent op is wrapped");
    assert!(!plain.contains("600000"), "without it, the hashed text");
    assert_eq!(
        longer
            .replace("SET lock_timeout = '600000ms';\n", "")
            .replacen("SET lock_timeout = '3000ms';\n", "", 2),
        plain.replacen("SET lock_timeout = '3000ms';\n", "", 1),
        "nothing else differs"
    );
}

#[test]
fn an_at_least_check_bounds_a_number_from_below() {
    let at_least = |min| DdlOp::AddCheck {
        table: id("zn_sample"),
        check: NamedCheck {
            name: id("zn_sample__size__ck"),
            check: Check::AtLeast {
                column: id("size"),
                min,
            },
        },
        replace: false,
    };
    assert_eq!(
        one(&at_least(0)),
        "ALTER TABLE \"zn_sample\" ADD CONSTRAINT \"zn_sample__size__ck\" CHECK (\"size\" >= 0) NOT VALID"
    );
    assert!(one(&at_least(-5)).contains("CHECK (\"size\" >= -5)"));
}

#[test]
fn a_decimal_stops_at_the_digits_numeric_takes() {
    let ints = |n: usize| "7".repeat(n);
    let fracs = |n: usize| "0".repeat(n);
    // Leading zeros are not integer digits; every fraction digit counts, zeros too.
    for good in [
        ints(DECIMAL_INTEGER_DIGITS_MAX),
        format!("-000{}", ints(DECIMAL_INTEGER_DIGITS_MAX)),
        format!("{}.5", ints(DECIMAL_INTEGER_DIGITS_MAX)),
        format!("0.{}", fracs(DECIMAL_FRACTION_DIGITS_MAX)),
        format!("-1.{}", fracs(DECIMAL_FRACTION_DIGITS_MAX)),
    ] {
        assert!(Decimal::new(&good).is_some(), "{} chars", good.len());
    }
    for bad in [
        ints(DECIMAL_INTEGER_DIGITS_MAX + 1),
        format!("-000{}", ints(DECIMAL_INTEGER_DIGITS_MAX + 1)),
        format!("0.{}", fracs(DECIMAL_FRACTION_DIGITS_MAX + 1)),
        format!("-1.{}", fracs(DECIMAL_FRACTION_DIGITS_MAX + 1)),
    ] {
        assert!(Decimal::new(&bad).is_none(), "{} chars", bad.len());
    }
    assert_eq!(
        (DECIMAL_INTEGER_DIGITS_MAX, DECIMAL_FRACTION_DIGITS_MAX),
        (131_072, 16_383)
    );
}

// ── ids generated always (#754) ──

#[test]
fn an_identity_renders_always_bounded_or_by_default_as_before() {
    let table = |generated| {
        DdlOp::CreateControlTable(CreateControlTable {
            table: id("zn_t"),
            columns: vec![TableColumn::Identity(Identity {
                column: id("id"),
                sequence: id("zn_t__id__seq"),
                start: 7,
                generated,
            })],
            primary_key: PrimaryKey {
                name: id("zn_t__id__pk"),
                columns: vec![id("id")],
            },
            checks: vec![],
            control_role: None,
        })
        .statements()
        .remove(0)
    };
    assert_eq!(
        table(Generated::Always),
        "CREATE TABLE \"zn_t\" (\n  \"id\" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \
         \"zn_t__id__seq\" START WITH 7 MAXVALUE 9007199254740991),\n  CONSTRAINT \"zn_t__id__pk\" PRIMARY KEY \
         (\"id\")\n)"
    );
    // Byte for byte the text from before #754: an older release's plan hashes over it.
    assert_eq!(
        table(Generated::ByDefault),
        "CREATE TABLE \"zn_t\" (\n  \"id\" bigint NOT NULL GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME \
         \"zn_t__id__seq\" START WITH 7),\n  CONSTRAINT \"zn_t__id__pk\" PRIMARY KEY (\"id\")\n)"
    );
    assert_eq!(ID_MAX, (1_i64 << 53) - 1);
}

#[test]
fn an_identity_flip_is_one_bounded_alter_applied_on_its_own() {
    let op = DdlOp::IdentityAlways {
        table: id("crm_lead"),
        column: id("id"),
    };
    assert_eq!(
        op.statements(),
        [
            "ALTER TABLE \"crm_lead\" ALTER COLUMN \"id\" SET GENERATED ALWAYS SET MAXVALUE 9007199254740991"
        ]
    );
    assert_eq!(op.lock(), Lock::AccessExclusive);
    assert!(op.in_transaction(), "one statement, its own transaction");
    assert!(op.own_unit(), "a list entry holding it applies op by op");
    // Only a concurrent step and the flip need their own unit.
    let comment = DdlOp::Comment {
        on: CommentOn::Table(id("crm_lead")),
        text: text("x"),
    };
    assert!(!comment.own_unit());
    assert!(DdlOp::DropIndex { name: id("i") }.own_unit());
}
