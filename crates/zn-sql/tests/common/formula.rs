//! The fixture of `tests/formula.rs`: a `zn-testkit` setup script with an operand table (every
//! formula result read back exactly, as the decoded value and as Postgres's own text), and orders,
//! lines, products and tags for same-row formulas, related values and sums. Two tenants, row-level
//! security forced on every table with the policy the schema planner emits.
//!
//! The reference columns (`formula_line.order`, `.product`, the link table) carry no foreign key on
//! purpose: the isolation test points tenant 2's rows at tenant 1's ids, which a composite key
//! would refuse, to prove a formula never reads across tenants even when the ids match.
#![allow(dead_code, clippy::unwrap_used)]

use zn_sql::Ident;
use zn_sql::query::{Col, TableRef};

const SCHEMA: &str = r#"
CREATE TABLE formula_op (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  a numeric,
  b numeric,
  r numeric,
  r_text text GENERATED ALWAYS AS (r::text) STORED,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_product (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  weight numeric(10,3),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_order (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  version bigint NOT NULL DEFAULT 1,
  discount numeric(12,2),
  total numeric(14,2),
  net numeric(14,2),
  tags numeric(10,3),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  "order" bigint,
  product bigint,
  qty numeric(10,3),
  price numeric(12,2),
  amount numeric(14,2),
  weight numeric(14,3),
  small numeric(4,2),
  twice numeric,
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX formula_line_order ON formula_line (tenant_id, "order");
CREATE TABLE formula_tag (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  weight numeric(10,3),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_order_tag (
  tenant_id bigint NOT NULL,
  source bigint NOT NULL,
  target bigint NOT NULL,
  PRIMARY KEY (tenant_id, source, target)
);
ALTER TABLE formula_op ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_op FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_op USING ({policy}) WITH CHECK ({policy});
ALTER TABLE formula_product ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_product FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_product USING ({policy}) WITH CHECK ({policy});
ALTER TABLE formula_order ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_order FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_order USING ({policy}) WITH CHECK ({policy});
ALTER TABLE formula_line ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_line FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_line USING ({policy}) WITH CHECK ({policy});
ALTER TABLE formula_tag ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_tag FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_tag USING ({policy}) WITH CHECK ({policy});
ALTER TABLE formula_order_tag ENABLE ROW LEVEL SECURITY;
ALTER TABLE formula_order_tag FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON formula_order_tag USING ({policy}) WITH CHECK ({policy});
"#;

/// The setup script: [`SCHEMA`] with [`zn_sql::TENANT_POLICY_EXPR`] as the policy.
pub fn setup() -> String {
    SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
}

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
