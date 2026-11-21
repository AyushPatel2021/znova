//! Shared schema and query builders for the database tests.
#![allow(dead_code, clippy::unwrap_used, clippy::unnecessary_wraps)]

use zn_sql::Ident;
use zn_sql::query::{Col, Cond, Select, TableRef, TenantId, Value};

/// Two tenants, row-level security forced on both tables with the policy the schema planner emits.
pub const SETUP: &str = r#"
CREATE TABLE demo_group (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE demo_item (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text,
  email text,
  amount numeric(14,4),
  due date,
  seen timestamptz,
  score float8,
  active bool,
  data jsonb,
  "group" bigint,
  small int4,
  "order" int4,
  amount_text text GENERATED ALWAYS AS (amount::text) STORED,
  big numeric,
  big_text text GENERATED ALWAYS AS (big::text) STORED,
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, email),
  FOREIGN KEY (tenant_id, "group") REFERENCES demo_group (tenant_id, id)
);
ALTER TABLE demo_group ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_group FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_group
  USING (tenant_id = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint))
  WITH CHECK (tenant_id = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
ALTER TABLE demo_item ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_item FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_item
  USING (tenant_id = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint))
  WITH CHECK (tenant_id = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
INSERT INTO demo_group (tenant_id, name) VALUES (1, 'red'), (1, 'blue'), (2, 'red'), (2, 'blue');
INSERT INTO demo_item (tenant_id, name, email, amount, "group", active) VALUES
  (1, 'ada', 'ada@a', 10.5, 1, true),
  (1, 'bob', 'bob@a', NULL, 2, false),
  (1, NULL, 'nil@a', 3, 2, NULL),
  (2, 'cyd', 'cyd@b', 7, 3, true),
  (2, 'dee', 'dee@b', 8, 4, true);
"#;

pub fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

pub fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

pub fn table(t: &str, a: &str) -> TableRef {
    TableRef {
        table: id(t),
        alias: id(a),
    }
}

/// `SELECT <columns> FROM demo_item AS l WHERE <filter> ORDER BY l.id`.
pub fn items(tenant: i64, columns: &[&str], filter: Cond) -> Select {
    Select {
        tenant: TenantId(tenant),
        from: table("demo_item", "l"),
        columns: columns.iter().map(|c| col("l", c)).collect(),
        filter,
        order: vec![zn_sql::query::OrderBy {
            col: col("l", "id"),
            dir: zn_sql::query::Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    }
}

pub fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.to_owned()))
}

/// The first column of every row.
pub fn firsts(rows: Vec<Vec<Option<Value>>>) -> Vec<Option<Value>> {
    rows.into_iter()
        .map(|r| r.into_iter().next().flatten())
        .collect()
}
