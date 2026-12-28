//! The fixture of `tests/formula.rs`: a `zn-testkit` setup script with an operand table (every
//! formula result read back exactly, as the decoded value and as Postgres's own text), and orders,
//! lines, products and tags for same-row formulas, related values and sums. Two tenants, row-level
//! security forced on every table with the policy the schema planner emits.
//!
//! The reference columns (`formula_line.order`, `.product`, the link table) carry no foreign key on
//! purpose: the isolation test points tenant 2's rows at tenant 1's ids, which a composite key
//! would refuse, to prove a formula never reads across tenants even when the ids match.
#![allow(dead_code, clippy::unwrap_used)]

use std::fmt::Write as _;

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

/// The tables of the shared formula vectors (`spec/vectors/formula.json`): an operand sum table and
/// its terms for the `sum` ops, and the models the `formulas` and `currency` cases read (a record
/// with its customer and region, lines with their parts and products and the products' groups,
/// tags linked to the record, and the currencies `mcur` the record and its lines name, with the
/// decimals the money functions read). Inputs have the vectors' declared types; `r` holds a formula's exact
/// value, and one `d_<p>_<s>` column per decimal target of the vectors proves the precision check.
/// No foreign keys, as above.
const VECTOR_SCHEMA: &str = r#"
CREATE TABLE formula_sum (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  r numeric,
  r_text text GENERATED ALWAYS AS (r::text) STORED,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_sum_term (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  "sum" bigint,
  v numeric,
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX formula_sum_term_sum ON formula_sum_term (tenant_id, "sum");
CREATE TABLE formula_record (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  quantity bigint,
  price numeric(12,2),
  rate numeric(7,4),
  discount numeric(5,3),
  fee numeric,
  customer bigint,
  currency bigint,
  amount numeric,
  measure numeric(40,20),
  per numeric(6,2),
  r numeric,
  r_text text GENERATED ALWAYS AS (r::text) STORED,
  {targets}
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_customer (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  credit numeric(14,2),
  region bigint,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_region (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  factor numeric(6,4),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_rline (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  record bigint,
  "count" bigint,
  amount numeric(12,2),
  weight numeric(10,3),
  charge numeric,
  product bigint,
  currency bigint,
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX formula_rline_record ON formula_rline (tenant_id, record);
CREATE TABLE formula_part (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  line bigint,
  units bigint,
  cost numeric(10,2),
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX formula_part_line ON formula_part (tenant_id, line);
CREATE TABLE formula_good (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  cost numeric(12,2),
  "group" bigint,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_group (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  margin numeric(6,4),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_point (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  points numeric(8,1),
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE formula_record_point (
  tenant_id bigint NOT NULL,
  source bigint NOT NULL,
  target bigint NOT NULL,
  PRIMARY KEY (tenant_id, source, target)
);
CREATE TABLE mcur (
  tenant_id bigint NOT NULL,
  id bigint NOT NULL,
  decimals bigint,
  PRIMARY KEY (tenant_id, id)
);
"#;

/// Owners of a stored sum for `Adjust`: ids 1 to `owners` in tenant 1 and 1 to 20 in tenant 2 (the
/// same ids), written before row-level security is forced. `total numeric(6,2)` holds at most
/// 9999.99.
pub fn adjust_setup(owners: usize) -> String {
    let p = zn_sql::TENANT_POLICY_EXPR;
    format!(
        "CREATE TABLE formula_total (
           tenant_id bigint NOT NULL,
           id bigint NOT NULL,
           version bigint NOT NULL DEFAULT 1,
           total numeric(6,2) NOT NULL DEFAULT 0,
           PRIMARY KEY (tenant_id, id)
         );
         INSERT INTO formula_total (tenant_id, id) SELECT 1, g FROM generate_series(1, {owners}) g;
         INSERT INTO formula_total (tenant_id, id) SELECT 2, g FROM generate_series(1, 20) g;
         ALTER TABLE formula_total ENABLE ROW LEVEL SECURITY;
         ALTER TABLE formula_total FORCE ROW LEVEL SECURITY;
         CREATE POLICY tenant ON formula_total USING ({p}) WITH CHECK ({p});"
    )
}

/// The vector tables, each with row-level security forced; `targets` are the `(precision, scale)`
/// of every decimal target in the vectors.
pub fn vector_setup(targets: &[(u8, u8)]) -> String {
    let mut columns = String::new();
    for (p, s) in targets {
        let _ = write!(columns, "d_{p}_{s} numeric({p},{s}),\n  ");
    }
    let mut sql = VECTOR_SCHEMA.replace("{targets}", &columns);
    for t in [
        "formula_sum",
        "formula_sum_term",
        "formula_record",
        "formula_customer",
        "formula_region",
        "formula_rline",
        "formula_part",
        "formula_good",
        "formula_group",
        "formula_point",
        "formula_record_point",
        "mcur",
    ] {
        let p = zn_sql::TENANT_POLICY_EXPR;
        let _ = write!(
            sql,
            "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY;\nALTER TABLE {t} FORCE ROW LEVEL SECURITY;\n\
             CREATE POLICY tenant ON {t} USING ({p}) WITH CHECK ({p});\n"
        );
    }
    sql
}

/// The money functions (`sql-0018-money`) migrated into the test database, as the server's start
/// runs them.
pub async fn money_functions(t: &zn_testkit::TestDb) -> Result<(), Box<dyn std::error::Error>> {
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = zn_sql::ddl::AppRole::new(id(&app))?;
    for entry in zn_sql::money::framework_migrations(&app)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(())
}

/// The currency table of the fixtures: `mcur`, its decimals in `decimals`.
pub fn currencies() -> zn_sql::query::CurrencyTable {
    zn_sql::query::CurrencyTable {
        table: id("mcur"),
        decimals: id("decimals"),
    }
}
