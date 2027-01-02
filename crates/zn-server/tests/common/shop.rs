//! The spec examples (`base`, `contacts`, `sales`) installed with their logic bundle, for the write
//! path, the action endpoint and sign-in. Test-only changes to the manifests, each named below:
//!
//! - `check` constraints are left out: the schema planner cannot render them yet (`ZN-M060`);
//! - `sales:order.number` is a plain writable field, unique through the test rule `number_unique`, so
//!   the record API can create orders: the example numbers it by a sequence nothing draws yet and drops
//!   the rule for the sequence's own index (decisions 7.17); SQ1 moves these tests to that index;
//! - `sales:user` may read currencies and users, `sales:manager` may read users and roles, and
//!   `sales:people` may update and delete users (the example `base` declares no access; a run role
//!   never manages users, so changing them is not the manager's);
//! - two test functions are appended to the bundle with their actions: `quick_order` creates an order
//!   with two lines through `tmp` labels, `rename_role` writes a read-only field of another module,
//!   `bad_op` returns the write set its `case` argument names (or throws), `set_zone` sets a user's
//!   time zone (a manager's action writing the principal model), `mail_new_order` creates an order and
//!   then returns a `send_mail` op (refused until the server sends mail), `hand_over` (`handOver`)
//!   gives the order its `order` argument names to salesperson `user` and sets the terms of the others;
//! - authoring-contract actions: `confirm_draft` is `confirm` with `when: state = draft`, and
//!   `set_terms` (`setTerms`) declares `writes: ["terms"]` and also sets the state when asked;
//!   `note_draft` (`noteOrder`, `when: state = draft`) writes only another record (it creates order
//!   `N1`), and `purge_draft` (`purgePage`, `when: state = draft`, `sales:manager`) deletes its records;
//!   `run_ops` (`runOps`, `sales:manager`) applies the write set its `ops` argument holds as JSON,
//!   and `run_range` (`runRange`) updates orders `first` to `first + count - 1` with its `values`;
//! - rule `shared_orders`: `sales:user` also reads (never changes) orders numbered `SH...`, so a test
//!   has an order a salesperson may read but not update;
//! - test schedules (never due unless a test makes them due): `note_order` (no model) creates an
//!   order through `noteOrder`; `expire_and_more` cancels its page and order 1 too (`expireAndMore`);
//!   `own_expire` runs `expireQuotations` as `sales:user` (rule `salesperson = $ctx user`) and
//!   `audit_expire` as the test role `sales:auditor` (read and update orders, rule
//!   `salesperson != $ctx user`); `purge_drafts` deletes its page (`purgePage`);
//! - the compute function `picked`, the rounded sum of the amounts of a `picks` link to order lines,
//!   for a test that adds that field (`tests/delete_walk.rs`);
//! - the compute function `partyOf`, a line's contact read from its order's terms when they are an
//!   id, for a test that adds that stored computed reference (`tests/cascade.rs`);
//! - the default functions `hiddenCustomer` (contact 4, which nobody reads) and `missingCustomer`
//!   (999, no contact), for a test that makes one `sales:order.customer`'s default
//!   (`tests/cascade.rs`);
//! - the compute functions `echo` (a line's copy of its order's terms; `slowEcho` spins on more than
//!   five rows), `seen` (how many lines of a line's order echo its terms) and `balance` (a contact's
//!   rounded sum of its orders' totals), `jobTerms` (sets order 1's terms) and the constraint
//!   function `lineFits` (no line breaks it), for the settle page tests that add those fields
//!   (`tests/common/settle.rs`);
//! - the compute function `crewOf`, how many people (contacts whose `parent` it is) an order's
//!   customer has, for a test that adds that stored field (`tests/cascade.rs`);
//! - the action function `takeDeposit`, which writes its `amount` argument to the `deposit` of each
//!   of its orders, and the text the logic saw to their `terms`, for the money tests that add that
//!   field and action (`tests/money.rs`).
//! - the compute `sales$order$compute$fee`, the formula `deposit * rate` cut to two decimals, for
//!   the money test that adds those fields (`tests/money.rs`, #912).
//! - the compute `flatFee` (an order's `flat`: 10.5 when its terms are `cents`, else 17), and the
//!   line computes `lineCurrency` (its order's currency), `lineFlat` (10.5 when its description is
//!   `cents`, else 17) and `sales$order_line$compute$copy` (its price rounded to two digits), for
//!   the money tests that add those fields (`tests/money.rs`, #937, #940).
//! - `lineNet` (a line's `copy` less its `discount`), which throws below zero, for the money tests
//!   that add those fields (`tests/money.rs`).
//! - `billedCurrency` (an order's `billed`, its currency) and `lineBilled` (a line's currency, its
//!   order's `billed`): a currency two computes away, for the money test that adds those fields
//!   (`tests/money.rs`).
//! - `lineRate` (a line's currency and rate, its order's currency and 2 when its order's terms are
//!   `double`, else 1) and `sales$order_line$compute$fee` (price times rate to two digits), for the
//!   money test that adds those fields (`tests/money.rs`, #940).
//! - the compute `turns`, one more than the highest `turn` among the lines of a line's order, so it
//!   never settles, for a test that adds that stored field (`tests/cascade.rs`), and
//!   `jobTermsDelete`, which sets order 1's terms, deletes line 1 and then a line nobody has, for a
//!   schedule a test adds (`tests/limits.rs`).
//! - for the settle order (`tests/settle_order.rs`): `lineBill` (a line's `net`, refused under 50 in
//!   currency 1), `dealt` (an order's lines, each as its currency and `copy`), `sizeOf` and `wholeOf`
//!   (an order's `weight` with the `whole` of its `parts`, and that size: a loop of two), `shareOf`
//!   (a line's order's `whole`), `pathOf` (an order's `weight` on top of its `parent`'s `path`), and
//!   `lineFails` and `orderFails`, which throw when the order's terms are `both`.
//! - `openSet`, which returns the write set its `set` argument holds as JSON text whole (its `open`
//!   too), for the actions `tests/actions.rs` adds, and the schedule `open_page` (`openPage`, no
//!   model), whose set opens a screen though a run has none (`tests/role_runs.rs`, #919).
//! - `writeOrders`, an action of the bundle's own records runtime over two orders with the test
//!   relation `labels` (`tests/actions.rs` adds it, #977): the first order links a tag made after its
//!   first change, the two trade their numbers, the first loses its first line, and a contact is made
//!   whose json value has an `id`, nests as deep as one may (123 levels) and changes after the call. The
//!   second order's terms say what the run reads back: the lists after the writes, and the code each read
//!   of a value it cannot know throws (#980).
//! - the computes `sold` (a product's rounded sum of its lines' amounts, `tests/delete_walk.rs`),
//!   `partyTotal` (a contact's sum over the lines whose computed `party` it is) and `groupTotal` (a
//!   contact's sum over those of its people), for the tests that add those fields (`tests/cascade.rs`).
//! - for the series date a numbering fills (`tests/sequence.rs`, #1010): the computes `dueOn` (an
//!   order's `quoted_on` and 30 days) and `parentDay` (its `parent`'s `quoted_on`), the constraints
//!   `quotedEarly` (an order quoted before 2020, or not yet) and `quotedLate` (one quoted from 2020
//!   on, or not yet) and the default functions `quotedInMay` (2010-05-01) and `bornConfirmed` (the
//!   state `confirmed`).
//! - the compute `datedOrders`, how many of a contact's orders have a `quoted_on`, for a test that
//!   locks orders by it (`tests/immutable.rs`, #1060).
//!
//! - for values read through references (`tests/value_races.rs`, #998): on a line `costOf` (quantity
//!   times its product's price), `dutyOf` (quantity times the rate of its product's category),
//!   `alsoCost` (the prices of the products it links), `namedProduct` (the product its order's terms
//!   name, a computed reference), `namedCost` (that product's price), `amountShare` (its amount over its
//!   order's total) and the check `lineAllowed` (at most its product's `most`); `spentOn` (an order's sum
//!   of its lines' costs), `creditOf` (an order's copy of its customer's `balance`), `owedBy` (a contact's
//!   sum of its orders' `spent`), `volumeOf` (a contact's sum of its orders' lines' amounts) and `openOf`
//!   (an invoice's copy of its order's total), `orderDay` (a line's copy of its order's
//!   `quoted_on`, which a numbering fills) and `groupedOf` (1 on a line whose product has a second
//!   category).
//!
//! - the computes `sales$order$compute$costs`, the sum of the lines' `cost` to two digits as the
//!   build writes it for money: its last argument is the currencies the sum compares
//!   (`packages/sdk/test/money.test.ts` pins that form); `costs_cut` cuts it to the order's
//!   currency, `costs_figure` writes it into a decimal and `shared_costs` sums the lines of a
//!   `ref_many`; for the money tests that add those fields (`tests/money.rs`, #996).
//! - `lineCostIn` (a line's `cost_in`, its order's currency), `lineHalf` (`half`, half of its
//!   order's `costs`), `lineLoop` (both in one function: a loop with `costs`), and `lineVia`
//!   (`via`, the order's currency) with `lineViaIn` (`cost_in`, the line's `paid_in` or else
//!   `via`), for the same tests.
//!
//! Contact 3 (`Elsewhere`) is unused; contact 4 (`Hidden`) has a company the callers do not work in, so
//! nobody reads it.
//!
//! Data in tenant `acme.test`: company 1, currency 1, role records `sales:user` (1),
//! `sales:manager` (2) and `sales:people` (3), users Alice (1, `sales:user`), Bob (2, `sales:user`)
//! and Mia (3, `sales:manager` and `sales:people`, time zone `Asia/Tokyo`), customers Rich (1, credit limit 1000) and Tight (2,
//! credit limit 20), owned by Alice.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::middleware::from_fn;
use serde_json::{Value as Json, json};
use zn_auth::{Auth, AuthConfig};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_logic::Runtime;
use zn_runtime::PoolConfig;
use zn_server::principal::Principals;
use zn_server::state::AppState;
use zn_sql::DbConfig;
use zn_sql::admin::Admin;
use zn_sql::control::Control;
use zn_testkit::TestDb;

use super::{ACME, BETA, Result, Server, app_role, control_role, control_url, install_all};

pub const ALICE: &str = "1;sales:user";
pub const BOB: &str = "2;sales:user";
pub const MIA: &str = "3;sales:manager,sales:people";
/// A caller holding no sales role.
pub const STRANGER: &str = "1;contacts:user";
pub const RICH: i64 = 1;
pub const TIGHT: i64 = 2;
pub const CURRENCY: i64 = 1;

const EXTRA_LOGIC: &str = r#"
export function spinSchedule() {
  for (;;) {}
}
export function quickOrder(batch, params) {
  const a = params.args;
  return { ops: [
    { op: "create", model: "sales:order", tmp: "o", values: { number: a.number, customer: a.customer, currency: a.currency, salesperson: params.user } },
    { op: "create", model: "sales:order_line", values: { order: { tmp: "o" }, description: "First", quantity: "2", price: "3.5" } },
    { op: "create", model: "sales:order_line", values: { order: { tmp: "o" }, description: "Second", quantity: "1", price: "10" } },
  ], messages: ["created " + a.number] };
}
export function renameRole() {
  return { ops: [{ op: "update", model: "base:role", id: 1, values: { key: "sales:root" } }] };
}
export function noteOrder() {
  return { ops: [{ op: "create", model: "sales:order", values: { number: "N1", customer: "1", currency: "1", salesperson: "1" } }] };
}
export function expireAndMore(batch) {
  const ids = Array.from(batch.cols["id"], String);
  const ops = ids.concat(["1"]).map((id) => ({ op: "update", model: "sales:order", id, values: { state: "cancelled", cancel_reason: "Expired" } }));
  return { ops };
}
export function badOp(batch, params) {
  const order = { op: "create", model: "sales:order", tmp: "o", values: { number: "B1", customer: 1, currency: 1, salesperson: params.user } };
  const update = (values) => ({ op: "update", model: "sales:order", id: { tmp: "o" }, values });
  switch (params.args.case) {
    case "computed": return { ops: [order, update({ total: "1" })] };
    case "unknown": return { ops: [order, update({ nope: 1 })] };
    case "system": return { ops: [order, update({ version: 9 })] };
    case "empty": return { ops: [order, update({})] };
    case "label": return { ops: [update({ terms: "x" })] };
    case "hidden": return { ops: [order, update({ customer: params.args.target })] };
    case "throw": throw new Error("no stock for B1");
    default: return { ops: [] };
  }
}
export function setTerms(batch, params) {
  const values = params.args.state ? { terms: "x", state: "cancelled" } : { terms: "x" };
  return { ops: Array.from(batch.cols.id, (id) => ({ op: "update", model: "sales:order", id: String(id), values })) };
}
export function purgePage(batch) {
  return { ops: Array.from(batch.cols["id"], (id) => ({ op: "delete", model: "sales:order", id: String(id) })) };
}
export function mailNewOrder(batch, params) {
  return { ops: [
    { op: "create", model: "sales:order", tmp: "o", values: { number: "M1", customer: 1, currency: 1, salesperson: params.user } },
    { op: "send_mail", mail: "sales:quote_sent", record: { tmp: "o" } },
  ] };
}
export function setZone(batch, params) {
  return { ops: [{ op: "update", model: "base:user", id: params.args.user, values: { tz: params.args.tz } }] };
}
export function runOps(batch, params) {
  return { ops: JSON.parse(params.args.ops) };
}
export function runRange(batch, params) {
  const a = params.args;
  const values = JSON.parse(a.values);
  return { ops: Array.from({ length: Number(a.count) }, (_, i) =>
    ({ op: "update", model: "sales:order", id: String(Number(a.first) + i), values })) };
}
export function handOver(batch, params) {
  const a = params.args;
  return { ops: Array.from(batch.cols.id, (id) => ({ op: "update", model: "sales:order", id: String(id),
    values: String(id) === String(a.order) ? { salesperson: String(a.user) } : { terms: "Handed over" } })) };
}
const __pickedF = __znRecords.frozenJson("{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"picks\",\"of\":{\"field\":\"amount\"}}],\"scale\":2}");
const __pickedS = __znRecords.frozenJson("[{\"k\":\"decimal\"},{\"picks\":{\"k\":\"ref_many\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}}]");
export function picked(batch) {
  return __znRecords.formula(__pickedF, "picked", __pickedS[0], __pickedS[1], batch, __znDecimal);
}
const __partyS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"terms\":{\"k\":\"text\"}}}}");
export function partyOf(batch) {
  return __znRecords.compute((r) => {
    const t = r.order === null ? null : r.order.terms;
    return typeof t === "string" && /^[0-9]+$/.test(t) ? t : null;
  }, "party", { k: "ref" }, __partyS, batch);
}
export function hiddenCustomer(batch, params) {
  return __znRecords.defaults(() => 4, "customer", { k: "ref" }, batch, params);
}
export function missingCustomer(batch, params) {
  return __znRecords.defaults(() => 999, "customer", { k: "ref" }, batch, params);
}
const __echoS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"terms\":{\"k\":\"text\"}}},\"description\":{\"k\":\"text\"}}");
export function echo(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.terms, "echo", { k: "text" }, __echoS, batch);
}
export function slowEcho(batch) {
  if (batch.length > 5) { for (;;) {} }
  return echo(batch);
}
const __seenS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"terms\":{\"k\":\"text\"},\"lines\":{\"k\":\"children\",\"s\":{\"echo\":{\"k\":\"text\"}}}}}}");
export function seen(batch) {
  return __znRecords.compute((r) => {
    if (r.order === null) return null;
    let n = 0;
    for (const l of r.order.lines) if (l.echo === r.order.terms) n += 1;
    return n;
  }, "seen", { k: "int" }, __seenS, batch);
}
const __balanceF = __znRecords.frozenJson("{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"orders\",\"of\":{\"field\":\"total\"}}],\"scale\":2}");
const __balanceS = __znRecords.frozenJson("[{\"k\":\"decimal\"},{\"orders\":{\"k\":\"children\",\"s\":{\"total\":{\"k\":\"money\"},\"currency\":{\"k\":\"ref\"}}}},{\"terms\":{\"orders\":\"currency\"},\"money\":[\"orders.total\"],\"into\":\"decimal\"}]");
export function balance(batch) {
  return __znRecords.formula(__balanceF, "balance", __balanceS[0], __balanceS[1], batch, __znDecimal, __balanceS[2]);
}
export function jobTerms() {
  return { ops: [{ op: "update", model: "sales:order", id: "1", values: { terms: "By the job" } }] };
}
const __turnsS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"terms\":{\"k\":\"text\"},\"lines\":{\"k\":\"children\",\"s\":{\"turn\":{\"k\":\"int\"}}}}}}");
export function turns(batch) {
  return __znRecords.compute((r) => {
    let top = 0;
    if (r.order !== null) for (const l of r.order.lines) top = Math.max(top, Number(l.turn ?? 0));
    return top + 1;
  }, "turn", { k: "int" }, __turnsS, batch);
}
export function jobTermsDelete() {
  const line = (id) => ({ op: "delete", model: "sales:order_line", id });
  return { ops: jobTerms().ops.concat([line("1"), line("999999")]) };
}
export function lineFits() {
  return [];
}
const __crewS = __znRecords.frozenJson("{\"customer\":{\"k\":\"ref\",\"s\":{\"people\":{\"k\":\"children\",\"s\":{\"name\":{\"k\":\"string\"}}}}}}");
export function crewOf(batch) {
  return __znRecords.compute((r) => r.customer === null ? null : r.customer.people.length, "crew", { k: "int" }, __crewS, batch);
}
export function takeDeposit(batch, params) {
  return { ops: Array.from(batch.cols.id, (id) => ({ op: "update", model: "sales:order", id: String(id), values: { deposit: params.args.amount, terms: `Deposit ${params.args.amount}` } })) };
}
export function sales$order$compute$fee(batch) {
  return __znRecords.formula({ op: "mul", args: [{ field: "deposit" }, { field: "rate" }], scale: 2 }, "fee", { k: "money" }, { deposit: { k: "money" }, rate: { k: "decimal" } }, batch, __znDecimal);
}
const __flatS = __znRecords.frozenJson("{\"currency\":{\"k\":\"ref\"},\"terms\":{\"k\":\"text\"}}");
export function flatFee(batch) {
  return __znRecords.compute((r) => r.terms === "cents" ? "10.5" : "17", "flat", { k: "money" }, __flatS, batch);
}
const __lineCurrencyS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"currency\":{\"k\":\"ref\"}}}}");
export function lineCurrency(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.currency, "currency", { k: "ref" }, __lineCurrencyS, batch);
}
const __netS = __znRecords.frozenJson("{\"copy\":{\"k\":\"money\"},\"discount\":{\"k\":\"decimal\"}}");
export function lineNet(batch) {
  return __znRecords.compute((r) => {
    const net = Number(r.copy ?? 0) - Number(r.discount ?? 0);
    if (net < 0) throw new Error("the discount is over the copy");
    return String(net);
  }, "net", { k: "decimal" }, __netS, batch);
}
const __billedS = __znRecords.frozenJson("{\"currency\":{\"k\":\"ref\"}}");
export function billedCurrency(batch) {
  return __znRecords.compute((r) => r.currency, "billed", { k: "ref" }, __billedS, batch);
}
const __lineBilledS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"billed\":{\"k\":\"ref\"}}}}");
export function lineBilled(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.billed, "currency", { k: "ref" }, __lineBilledS, batch);
}
const __lineFlatS = __znRecords.frozenJson("{\"currency\":{\"k\":\"ref\"},\"description\":{\"k\":\"text\"}}");
export function lineFlat(batch) {
  return __znRecords.compute((r) => r.description === "cents" ? "10.5" : "17", "line_flat", { k: "money" }, __lineFlatS, batch);
}
const __lineRateS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"currency\":{\"k\":\"ref\"},\"terms\":{\"k\":\"text\"}}}}");
export function lineRate(batch) {
  const currency = __znRecords.compute((r) => r.order === null ? null : r.order.currency, "currency", { k: "ref" }, __lineRateS, batch);
  const rate = __znRecords.compute((r) => r.order !== null && r.order.terms === "double" ? "2" : "1", "rate", { k: "decimal" }, __lineRateS, batch);
  return { cols: { ...currency.cols, ...rate.cols }, valid: { ...currency.valid, ...rate.valid } };
}
export function sales$order_line$compute$fee(batch) {
  return __znRecords.formula({ op: "mul", args: [{ field: "price" }, { field: "rate" }], scale: 2 }, "fee", { k: "money" }, { price: { k: "decimal" }, rate: { k: "decimal" } }, batch, __znDecimal);
}
export function sales$order_line$compute$copy(batch) {
  return __znRecords.formula({ op: "round", args: [{ field: "price" }], scale: 2 }, "copy", { k: "money" }, { price: { k: "decimal" } }, batch, __znDecimal);
}
const __billS = __znRecords.frozenJson("{\"net\":{\"k\":\"decimal\"},\"currency\":{\"k\":\"ref\"}}");
export function lineBill(batch) {
  return __znRecords.compute((r) => {
    if (r.currency !== null && String(r.currency.id) === "1" && Number(r.net ?? 0) < 50) throw new Error("the bill is too small");
    return r.net;
  }, "bill", { k: "decimal" }, __billS, batch);
}
const __dealtS = __znRecords.frozenJson("{\"lines\":{\"k\":\"children\",\"s\":{\"copy\":{\"k\":\"money\"},\"currency\":{\"k\":\"ref\"}}}}");
export function dealt(batch) {
  return __znRecords.compute((r) => {
    const parts = [];
    for (const l of r.lines) parts.push(`${l.currency.id} ${Number(l.copy)}`);
    return parts.join(", ");
  }, "dealt", { k: "text" }, __dealtS, batch);
}
const __sizeS = __znRecords.frozenJson("{\"weight\":{\"k\":\"int\"},\"parts\":{\"k\":\"children\",\"s\":{\"whole\":{\"k\":\"int\"}}}}");
export function sizeOf(batch) {
  return __znRecords.compute((r) => {
    let size = Number(r.weight ?? 0);
    for (const p of r.parts) size += Number(p.whole ?? 0);
    return size;
  }, "size", { k: "int" }, __sizeS, batch);
}
const __wholeS = __znRecords.frozenJson("{\"size\":{\"k\":\"int\"}}");
export function wholeOf(batch) {
  return __znRecords.compute((r) => Number(r.size ?? 0), "whole", { k: "int" }, __wholeS, batch);
}
const __shareS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"whole\":{\"k\":\"int\"}}}}");
export function shareOf(batch) {
  return __znRecords.compute((r) => r.order === null ? null : Number(r.order.whole ?? 0), "share", { k: "int" }, __shareS, batch);
}
const __pathS = __znRecords.frozenJson("{\"weight\":{\"k\":\"int\"},\"parent\":{\"k\":\"ref\",\"s\":{\"path\":{\"k\":\"int\"}}}}");
export function pathOf(batch) {
  return __znRecords.compute((r) => Number(r.weight ?? 0) + (r.parent === null ? 0 : Number(r.parent.path ?? 0)), "path", { k: "int" }, __pathS, batch);
}
const __lineFailsS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"terms\":{\"k\":\"text\"}}}}");
export function lineFails(batch) {
  return __znRecords.compute((r) => {
    if (r.order !== null && r.order.terms === "both") throw new Error("the line fails");
    return null;
  }, "line_fails", { k: "text" }, __lineFailsS, batch);
}
const __orderFailsS = __znRecords.frozenJson("{\"terms\":{\"k\":\"text\"},\"total\":{\"k\":\"money\"}}");
export function orderFails(batch) {
  return __znRecords.compute((r) => {
    if (r.terms === "both") throw new Error("the order fails");
    return null;
  }, "order_fails", { k: "text" }, __orderFailsS, batch);
}
const __costsS = __znRecords.frozenJson("[{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"lines\",\"of\":{\"field\":\"cost\"}}],\"scale\":2},{\"k\":\"money\"},{\"lines\":{\"k\":\"children\",\"s\":{\"cost\":{\"k\":\"money\"},\"cost_in\":{\"k\":\"ref\"}}},\"currency\":{\"k\":\"ref\"}},{\"currency\":\"currency\",\"terms\":{\"lines\":\"cost_in\"},\"money\":[\"lines.cost\"],\"into\":\"money\"}]");
export function sales$order$compute$costs(batch) {
  return __znRecords.formula(__costsS[0], "costs", __costsS[1], __costsS[2], batch, __znDecimal, __costsS[3]);
}
const __costs_cutS = __znRecords.frozenJson("[{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"lines\",\"of\":{\"field\":\"cost\"}}],\"scale\":\"currency\"},{\"k\":\"money\"},{\"lines\":{\"k\":\"children\",\"s\":{\"cost\":{\"k\":\"money\"},\"cost_in\":{\"k\":\"ref\"}}},\"currency\":{\"k\":\"ref\",\"s\":{\"decimals\":{\"k\":\"int\"}}}},{\"decimals\":\"currency.decimals\",\"currency\":\"currency\",\"terms\":{\"lines\":\"cost_in\"},\"money\":[\"lines.cost\"],\"into\":\"money\"}]");
export function sales$order$compute$costs_cut(batch) {
  return __znRecords.formula(__costs_cutS[0], "costs_cut", __costs_cutS[1], __costs_cutS[2], batch, __znDecimal, __costs_cutS[3]);
}
const __costs_figureS = __znRecords.frozenJson("[{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"lines\",\"of\":{\"field\":\"cost\"}}],\"scale\":2},{\"k\":\"decimal\"},{\"lines\":{\"k\":\"children\",\"s\":{\"cost\":{\"k\":\"money\"},\"cost_in\":{\"k\":\"ref\"}}}},{\"terms\":{\"lines\":\"cost_in\"},\"money\":[\"lines.cost\"],\"into\":\"decimal\"}]");
export function sales$order$compute$costs_figure(batch) {
  return __znRecords.formula(__costs_figureS[0], "costs_figure", __costs_figureS[1], __costs_figureS[2], batch, __znDecimal, __costs_figureS[3]);
}
const __shared_costsS = __znRecords.frozenJson("[{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"shared\",\"of\":{\"field\":\"cost\"}}],\"scale\":2},{\"k\":\"money\"},{\"shared\":{\"k\":\"ref_many\",\"s\":{\"cost\":{\"k\":\"money\"},\"cost_in\":{\"k\":\"ref\"}}},\"currency\":{\"k\":\"ref\"}},{\"currency\":\"currency\",\"terms\":{\"shared\":\"cost_in\"},\"money\":[\"shared.cost\"],\"into\":\"money\"}]");
export function sales$order$compute$shared_costs(batch) {
  return __znRecords.formula(__shared_costsS[0], "shared_costs", __shared_costsS[1], __shared_costsS[2], batch, __znDecimal, __shared_costsS[3]);
}
const __lineCostInS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"currency\":{\"k\":\"ref\"}}}}");
export function lineCostIn(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.currency, "cost_in", { k: "ref" }, __lineCostInS, batch);
}
const __lineHalfS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"costs\":{\"k\":\"money\"},\"currency\":{\"k\":\"ref\"}}}}");
export function lineHalf(batch) {
  return __znRecords.compute((r) => r.order === null ? null : String(Number(r.order.costs ?? 0) / 2), "half", { k: "decimal" }, __lineHalfS, batch);
}
export function lineLoop(batch) {
  const costIn = __znRecords.compute((r) => r.order === null ? null : r.order.currency, "cost_in", { k: "ref" }, __lineHalfS, batch);
  const half = lineHalf(batch);
  return { cols: { ...costIn.cols, ...half.cols }, valid: { ...costIn.valid, ...half.valid } };
}
export function lineVia(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.currency, "via", { k: "ref" }, __lineHalfS, batch);
}
const __lineViaInS = __znRecords.frozenJson("{\"paid_in\":{\"k\":\"ref\"},\"via\":{\"k\":\"ref\"}}");
export function lineViaIn(batch) {
  return __znRecords.compute((r) => r.paid_in ?? r.via, "cost_in", { k: "ref" }, __lineViaInS, batch);
}
export function openSet(batch, params) {
  return JSON.parse(params.args.set);
}
export function openPage() {
  return { ops: [], open: { model: "sales:order" } };
}
const __dueS = __znRecords.frozenJson("{\"quoted_on\":{\"k\":\"date\"}}");
export function dueOn(batch) {
  return __znRecords.compute((r) => r.quoted_on === null ? null : r.quoted_on + 30, "due_on", { k: "date" }, __dueS, batch);
}
export function quotedEarly(batch, params) {
  return __znRecords.check((r) => r.quoted_on === null || r.quoted_on < 18262, "Quoted since 2020", "quoted_on", __dueS, batch, params, []);
}
export function quotedLate(batch, params) {
  return __znRecords.check((r) => r.quoted_on === null || r.quoted_on >= 18262, "Quoted before 2020", "quoted_on", __dueS, batch, params, []);
}
export function quotedInMay(batch, params) {
  return __znRecords.defaults(() => 14730, "quoted_on", { k: "date" }, batch, params);
}
export function bornConfirmed(batch, params) {
  return __znRecords.defaults(() => "confirmed", "state", { k: "enum" }, batch, params);
}
const __datedS = __znRecords.frozenJson("{\"orders\":{\"k\":\"children\",\"s\":{\"quoted_on\":{\"k\":\"date\"}}}}");
export function datedOrders(batch) {
  return __znRecords.compute((r) => {
    let n = 0;
    for (const o of r.orders) if (o.quoted_on !== null) n += 1;
    return n;
  }, "dated_orders", { k: "int" }, __datedS, batch);
}
const __parentDayS = __znRecords.frozenJson("{\"parent\":{\"k\":\"ref\",\"s\":{\"quoted_on\":{\"k\":\"date\"}}}}");
export function parentDay(batch) {
  return __znRecords.compute((r) => r.parent === null ? null : r.parent.quoted_on, "parent_day", { k: "date" }, __parentDayS, batch);
}
const __writeS = __znRecords.frozenJson("[{\"number\":{\"k\":\"string\"},\"customer\":{\"k\":\"ref\"},\"lines\":{\"k\":\"children\"},\"labels\":{\"k\":\"ref_many\"}},{\"number\":{\"k\":\"string\",\"w\":true},\"terms\":{\"k\":\"text\",\"w\":true},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"labels\":{\"k\":\"ref_many\",\"w\":true,\"t\":\"contacts:tag\"}},{\"unique\":[\"number\"]}]");
export function writeOrders(batch, params) {
  return __znRecords.action((orders, ctx) => {
    const [first, second] = orders;
    const { number } = first;
    const other = second.number;
    first.terms = "Net 30";
    const label = ctx.create("contacts:tag", { name: "Made" });
    first.labels.add(label);
    first.number = "Between";
    second.number = number;
    first.number = other;
    ctx.delete("sales:order_line", first.lines[0]);
    const code = (read) => {
      try {
        return `read ${read()}`;
      } catch (error) {
        return error.message.slice(0, 7);
      }
    };
    const refused = [() => first.customer.name, () => first.lines[0].description, () => first.labels[0].name].map(code);
    second.terms = `Labels: ${first.labels.length}, lines: ${first.lines.length}, ${refused.join(" ")}`;
    let deep = {};
    for (let i = 2; i < 123; i += 1) deep = [deep];
    const extra = { id: 5, name: "Kept", deep };
    ctx.create("contacts:contact", { name: "Made", extra, tags: [label] });
    extra.name = "Changed since";
  }, true, "sales:order", __writeS[0], __writeS[1], batch, params, __writeS[2]);
}
const __soldF = __znRecords.frozenJson("{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"lines\",\"of\":{\"field\":\"amount\"}}],\"scale\":2}");
const __soldS = __znRecords.frozenJson("[{\"k\":\"decimal\"},{\"lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}}]");
export function sold(batch) {
  return __znRecords.formula(__soldF, "sold", __soldS[0], __soldS[1], batch, __znDecimal);
}
const __partyTotalS = __znRecords.frozenJson("{\"party_lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}}");
export function partyTotal(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const l of r.party_lines) total += Number(l.amount ?? 0);
    return String(total);
  }, "party_total", { k: "decimal" }, __partyTotalS, batch);
}
const __groupTotalS = __znRecords.frozenJson("{\"people\":{\"k\":\"children\",\"s\":{\"party_lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}}}}");
export function groupTotal(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const p of r.people) for (const l of p.party_lines) total += Number(l.amount ?? 0);
    return String(total);
  }, "group_total", { k: "decimal" }, __groupTotalS, batch);
}
const __costS = __znRecords.frozenJson("{\"quantity\":{\"k\":\"decimal\"},\"product\":{\"k\":\"ref\",\"s\":{\"price\":{\"k\":\"decimal\"}}}}");
export function costOf(batch) {
  return __znRecords.compute((r) => String(r.product === null ? 0 : Number(r.quantity ?? 0) * Number(r.product.price ?? 0)), "cost", { k: "decimal" }, __costS, batch);
}
const __dutyS = __znRecords.frozenJson("{\"quantity\":{\"k\":\"decimal\"},\"product\":{\"k\":\"ref\",\"s\":{\"category\":{\"k\":\"ref\",\"s\":{\"rate\":{\"k\":\"decimal\"}}}}}}");
export function dutyOf(batch) {
  return __znRecords.compute((r) => String(r.product === null || r.product.category === null ? 0 : Number(r.quantity ?? 0) * Number(r.product.category.rate ?? 0)), "duty", { k: "decimal" }, __dutyS, batch);
}
const __alsoS = __znRecords.frozenJson("{\"also\":{\"k\":\"ref_many\",\"s\":{\"price\":{\"k\":\"decimal\"}}}}");
export function alsoCost(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const p of r.also) total += Number(p.price ?? 0);
    return String(total);
  }, "also_cost", { k: "decimal" }, __alsoS, batch);
}
export function namedProduct(batch) {
  return __znRecords.compute((r) => {
    const t = r.order === null ? null : r.order.terms;
    return typeof t === "string" && /^[0-9]+$/.test(t) ? t : null;
  }, "named", { k: "ref" }, __partyS, batch);
}
const __namedCostS = __znRecords.frozenJson("{\"named\":{\"k\":\"ref\",\"s\":{\"price\":{\"k\":\"decimal\"}}}}");
export function namedCost(batch) {
  return __znRecords.compute((r) => String(r.named === null ? 0 : Number(r.named.price ?? 0)), "named_cost", { k: "decimal" }, __namedCostS, batch);
}
const __amountShareS = __znRecords.frozenJson("{\"amount\":{\"k\":\"decimal\"},\"order\":{\"k\":\"ref\",\"s\":{\"total\":{\"k\":\"money\"}}}}");
export function amountShare(batch) {
  return __znRecords.compute((r) => {
    const total = r.order === null ? 0 : Number(r.order.total ?? 0);
    return total === 0 ? "0" : (Number(r.amount ?? 0) / total).toFixed(4);
  }, "share", { k: "decimal" }, __amountShareS, batch);
}
const __orderDayS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"quoted_on\":{\"k\":\"date\"}}}}");
export function orderDay(batch) {
  return __znRecords.compute((r) => r.order === null ? null : r.order.quoted_on, "order_day", { k: "date" }, __orderDayS, batch);
}
const __groupedS = __znRecords.frozenJson("{\"product\":{\"k\":\"ref\",\"s\":{\"second\":{\"k\":\"ref\"}}}}");
export function groupedOf(batch) {
  return __znRecords.compute((r) => r.product === null || r.product.second === null ? 0 : 1, "grouped", { k: "int" }, __groupedS, batch);
}
const __allowedS = __znRecords.frozenJson("{\"quantity\":{\"k\":\"decimal\"},\"product\":{\"k\":\"ref\",\"s\":{\"most\":{\"k\":\"decimal\"}}}}");
export function lineAllowed(batch, params) {
  return __znRecords.check((r) => r.product === null || Number(r.quantity ?? 0) <= Number(r.product.most ?? 0), "More than the product allows", "quantity", __allowedS, batch, params, []);
}
const __spentS = __znRecords.frozenJson("{\"lines\":{\"k\":\"children\",\"s\":{\"cost\":{\"k\":\"decimal\"},\"duty\":{\"k\":\"decimal\"},\"also_cost\":{\"k\":\"decimal\"},\"named_cost\":{\"k\":\"decimal\"}}}}");
export function spentOn(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const l of r.lines) total += Number(l.cost ?? 0) + Number(l.duty ?? 0) + Number(l.also_cost ?? 0) + Number(l.named_cost ?? 0);
    return String(total);
  }, "spent", { k: "decimal" }, __spentS, batch);
}
const __creditS = __znRecords.frozenJson("{\"customer\":{\"k\":\"ref\",\"s\":{\"balance\":{\"k\":\"decimal\"}}}}");
export function creditOf(batch) {
  return __znRecords.compute((r) => String(r.customer === null ? 0 : Number(r.customer.balance ?? 0)), "credit", { k: "decimal" }, __creditS, batch);
}
const __owedS = __znRecords.frozenJson("{\"orders\":{\"k\":\"children\",\"s\":{\"spent\":{\"k\":\"decimal\"}}}}");
export function owedBy(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const o of r.orders) total += Number(o.spent ?? 0);
    return String(total);
  }, "owed", { k: "decimal" }, __owedS, batch);
}
const __volumeS = __znRecords.frozenJson("{\"orders\":{\"k\":\"children\",\"s\":{\"lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}}}}");
export function volumeOf(batch) {
  return __znRecords.compute((r) => {
    let total = 0;
    for (const o of r.orders) for (const l of o.lines) total += Number(l.amount ?? 0);
    return String(total);
  }, "volume", { k: "decimal" }, __volumeS, batch);
}
const __openS = __znRecords.frozenJson("{\"order\":{\"k\":\"ref\",\"s\":{\"total\":{\"k\":\"money\"}}}}");
export function openOf(batch) {
  return __znRecords.compute((r) => String(r.order === null ? 0 : Number(r.order.total ?? 0)), "open", { k: "decimal" }, __openS, batch);
}
"#;

fn example(module: &str) -> Result<Json> {
    let path = format!(
        "{}/../../spec/examples/{module}/dist/manifest.json",
        env!("CARGO_MANIFEST_DIR")
    );
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// [`manifests`] with the sales manifest changed by `patch` last.
fn manifests_patched(patch: Patch<'_>) -> Result<(Vec<Manifest>, String)> {
    let base = example("base")?;
    let contacts = example("contacts")?;
    let mut sales = example("sales")?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    writable_number(order)?;
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .extend([
            json!({
                "name": "quick_order", "label": "Quick order", "help": "Creates an order with two lines",
                "function": "quickOrder", "ai": "auto", "records": "none", "roles": ["sales:user"],
                "params": [
                    { "name": "number", "label": "Number", "help": "Order number",
                      "type": { "kind": "string", "max": 32 }, "required": true, "pii": false },
                    { "name": "customer", "label": "Customer", "help": "Who buys",
                      "type": { "kind": "ref", "target": "contacts:contact" }, "required": true },
                    { "name": "currency", "label": "Currency", "help": "Currency of the order",
                      "type": { "kind": "ref", "target": "base:currency" }, "required": true },
                ],
            }),
            json!({
                "name": "rename_role", "label": "Rename role", "help": "Breaks the write-set rules",
                "function": "renameRole", "ai": "never", "records": "none",
            }),
            json!({
                "name": "bad_op", "label": "Bad op", "help": "Returns the write set the case names",
                "function": "badOp", "ai": "never", "records": "none", "roles": ["sales:user"],
                "params": [
                    { "name": "case", "label": "Case", "help": "Which write set",
                      "type": { "kind": "string", "max": 16 }, "required": true, "pii": false },
                    { "name": "target", "label": "Target", "help": "A plain record id",
                      "type": { "kind": "int" } },
                ],
            }),
            json!({
                "name": "mail_new_order", "label": "Mail new order", "help": "Creates an order, then asks to mail it",
                "function": "mailNewOrder", "ai": "confirm", "records": "none", "roles": ["sales:user"],
                "sends": ["sales:quote_sent"],
            }),
            json!({
                "name": "set_zone", "label": "Set zone", "help": "Sets a user's time zone",
                "function": "setZone", "ai": "never", "records": "none", "roles": ["sales:manager"],
                "params": [
                    { "name": "user", "label": "User", "help": "Whose zone",
                      "type": { "kind": "int" }, "required": true },
                    { "name": "tz", "label": "Zone", "help": "An IANA zone name",
                      "type": { "kind": "string", "max": 64 }, "required": true, "pii": false },
                ],
            }),
        ]);
    authoring_actions(order)?;
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend([
        json!("quickOrder"),
        json!("renameRole"),
        json!("badOp"),
        json!("setTerms"),
        json!("noteOrder"),
        json!("expireAndMore"),
        json!("purgePage"),
        json!("setZone"),
        json!("mailNewOrder"),
        json!("handOver"),
        json!("runOps"),
        json!("runRange"),
        json!("openSet"),
        json!("openPage"),
        json!("writeOrders"),
    ]);
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    test_access(&mut sales)?;
    test_schedules(&mut sales)?;
    shared_orders(&mut sales)?;
    patch(&mut sales)?;
    let mut manifests = Vec::new();
    for mut m in [base, contacts, sales] {
        for model in m["models"].as_array_mut().ok_or("no models")? {
            if let Some(list) = model.get_mut("constraints").and_then(Json::as_array_mut) {
                list.retain(|c| c["kind"] != "check");
            }
        }
        manifests.push(serde_json::from_value(m)?);
    }
    let bundle = std::fs::read_to_string(format!(
        "{}/../../spec/examples/sales/dist/logic.js",
        env!("CARGO_MANIFEST_DIR")
    ))?;
    Ok((manifests, format!("{bundle}{EXTRA_LOGIC}")))
}

/// The installed examples with their data. `signed`: the real auth layer with the principal reader
/// (and the auth service, to set passwords); else the `x-test-user` header layer.
pub async fn shop(signed: bool) -> Result<(Server, Option<Auth<Principals>>)> {
    let config = PoolConfig {
        threads: 2,
        ..PoolConfig::default()
    };
    shop_with(signed, config).await
}

/// [`shop`] with the logic runtime's `config` and the request pool tuned by `tune` (else the test
/// pool's).
async fn shop_pooled(
    signed: bool,
    config: PoolConfig,
    tune: Option<&(dyn Fn(&mut DbConfig) + Sync)>,
    patch: Patch<'_>,
    breached: zn_auth::BreachedFile,
) -> Result<(Server, Option<Auth<Principals>>)> {
    let db = TestDb::new("shop", "SELECT 1").await?;
    let owner = Admin::connect(db.owner_url()).await?;
    let app = app_role()?;
    let app = app.ident().as_str();
    owner
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
        ))
        .await?;
    let lists = vec![
        zn_server::migrate::control(&control_role()?)?,
        zn_auth::framework_migrations(&app_role()?)?,
        zn_sql::wave::framework_migrations(&app_role()?)?,
        zn_sql::request_key::framework_migrations(&app_role()?)?,
        // The filestore's tables, which `contacts:contact`'s `photo` references.
        vec![zn_sql::ddl::FrameworkMigration {
            id: zn_sql::files::MIGRATION,
            ops: zn_sql::files::tables(&app_role()?)?,
        }],
        // The sequences' counter table, which a numbered order draws from (decisions 7.17).
        zn_sql::sequence::framework_migrations(&app_role()?)?,
        // The delete jobs' tables, which every write checks (docs/decisions.md 2.2).
        zn_sql::cascade::framework_migrations(&app_role()?)?,
        // The check pass's value rows, which every write's settle probes (2.2 part 3b step 4).
        zn_sql::cascade::tenant_migrations(
            &app_role()?,
            &zn_sql::ddl::AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?,
        )?,
        // The money functions every write of an order's money calls (docs/decisions.md 7.20).
        zn_sql::money::framework_migrations(&app_role()?)?,
    ];
    zn_server::migrate::run(db.owner_url(), &lists).await?;
    let (manifests, bundle) = manifests_patched(patch)?;
    install_all(&owner, &manifests).await?;
    let control = Control::connect(&control_url(&db)?).await?;
    let acme = control.create_tenant("Acme").await?;
    let beta = control.create_tenant("Beta").await?;
    control.add_host(ACME, acme).await?;
    control.add_host(BETA, beta).await?;
    // A password change writes its audit record: the log and both tenants' heads.
    super::audit_log(db.owner_url()).await?;
    owner.script(&data(acme.0)).await?;
    let registry = zn_server::load_registry(&manifests, &Catalog::default(), false)?;
    let bundles = HashMap::from([("sales".to_owned(), bundle)]);
    let runtime = Arc::new(Runtime::new(config, &registry, &bundles)?);
    let pool = match tune {
        Some(tune) => {
            let mut c = DbConfig::requests(db.app_url());
            tune(&mut c);
            zn_sql::Db::connect(&c).await?
        }
        None => db.db().clone(),
    };
    let state = AppState::with_logic(
        pool,
        control,
        registry,
        Duration::from_secs(30),
        runtime,
        zn_server::admission::Holds::none(),
    );
    let deadline = TEST_DEADLINE;
    let (app, auth) = if signed {
        let source = Principals::new(state.clone()).ok_or("no principal declared")?;
        let config = AuthConfig {
            breached,
            ..AuthConfig::default()
        };
        let auth = Auth::new(db.db().clone(), source, config)?;
        state.set_passwords(Arc::new(auth.clone()));
        let app = zn_server::app(
            state.clone(),
            deadline,
            64 * 1024,
            zn_server::with_auth(&auth),
        );
        (app, Some(auth))
    } else {
        let app = zn_server::app(state.clone(), deadline, 64 * 1024, |r| {
            r.layer(from_fn(super::test_principal))
        });
        (app, None)
    };
    Ok((
        Server {
            db,
            app,
            state,
            acme,
            beta,
        },
        auth,
    ))
}

/// The example data of tenant `t`.
fn data(t: i64) -> String {
    format!(
        "INSERT INTO base_company (tenant_id, name) VALUES ({t}, 'Acme Trading'), ({t}, 'Other Trading');
         INSERT INTO base_currency (tenant_id, code) VALUES ({t}, 'EUR');
         INSERT INTO base_role (tenant_id, key, label) VALUES ({t}, 'sales:user', 'Salesperson'),
           ({t}, 'sales:manager', 'Sales manager'), ({t}, 'sales:people', 'People');
         INSERT INTO base_user (tenant_id, name, login, active, company, tz) VALUES
           ({t}, 'Alice', 'Alice@Example.org', true, 1, NULL),
           ({t}, 'Bob', 'bob@example.org', true, 1, 'Nowhere/Atlantis'),
           ({t}, 'Mia', 'mia@example.org', true, NULL, 'Asia/Tokyo');
         INSERT INTO base_user__roles (tenant_id, source, target) VALUES ({t}, 1, 1), ({t}, 2, 1), ({t}, 3, 2), ({t}, 3, 3);
         INSERT INTO base_user__companies (tenant_id, source, target) VALUES ({t}, 1, 1), ({t}, 2, 1), ({t}, 3, 1);
         INSERT INTO contacts_contact (tenant_id, name, owner, credit_limit) VALUES
           ({t}, 'Rich', 1, 1000), ({t}, 'Tight', 1, 20), ({t}, 'Elsewhere', 2, 5);
         INSERT INTO contacts_contact (tenant_id, name, company) VALUES ({t}, 'Hidden', 2);"
    )
}

/// An order of `customer` for Alice with `lines` as `(description, quantity, price)`.
pub fn order(number: &str, customer: i64, lines: &[(&str, &str, &str)]) -> Json {
    let lines: Vec<Json> = lines
        .iter()
        .map(|(d, q, p)| json!({ "description": d, "quantity": q, "price": p }))
        .collect();
    json!({
        "number": number, "customer": customer, "currency": CURRENCY, "salesperson": 1, "lines": lines,
    })
}

/// The test schedules of the module comment, the `sales:auditor` role and its rule.
fn test_schedules(sales: &mut Json) -> Result {
    sales["roles"].as_array_mut().ok_or("no roles")?.push(json!({
        "id": "sales:auditor", "label": "Auditor", "help": "Reads orders others sell", "implies": [],
    }));
    sales["rules"].as_array_mut().ok_or("no rules")?.push(json!({
        "name": "others_orders", "model": "sales:order", "roles": ["sales:auditor"],
        "filter": ["salesperson", "!=", { "$ctx": "user" }], "ops": { "read": true, "update": true },
    }));
    let draft = json!(["state", "=", "draft"]);
    let schedule = |name: &str, function: &str, role: &str, model: bool| {
        let mut s = json!({
            "name": name, "label": name, "help": "A test schedule", "cron": "0 3 * * *",
            "function": function, "run_as": role,
        });
        if model {
            s["model"] = json!("sales:order");
            s["filter"] = draft.clone();
            s["reads"] = json!(["state"]);
        }
        s
    };
    let schedules = sales["schedules"].as_array_mut().ok_or("no schedules")?;
    schedules.extend([
        schedule("audit_expire", "expireQuotations", "sales:auditor", true),
        schedule("expire_and_more", "expireAndMore", "sales:manager", true),
        schedule("note_order", "noteOrder", "sales:manager", false),
        schedule("own_expire", "expireQuotations", "sales:user", true),
        schedule("purge_drafts", "purgePage", "sales:manager", true),
        schedule("open_page", "openPage", "sales:manager", false),
    ]);
    schedules.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(())
}

/// The authoring-contract test actions of the module comment: `confirm_draft` (`confirm` again,
/// applying only to quotations: an action `when`, ZN-H427) and `set_terms` (declares `writes`, then
/// sets a field it does not list when asked to, ops.rs), then `hand_over`.
fn authoring_actions(order: &mut Json) -> Result {
    let mut confirm_draft = order["actions"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["name"] == "confirm"))
        .cloned()
        .ok_or("no confirm action")?;
    confirm_draft["name"] = json!("confirm_draft");
    confirm_draft["label"] = json!("Confirm a quotation");
    confirm_draft["when"] = json!(["state", "=", "draft"]);
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .extend([
            confirm_draft,
            json!({
                "name": "set_terms", "label": "Set terms", "help": "Sets the terms, and the state when asked",
                "function": "setTerms", "ai": "never", "records": "many", "roles": ["sales:user"],
                "params": [{ "name": "state", "label": "State", "help": "Also set the state", "type": { "kind": "bool" } }],
                "writes": ["terms"],
            }),
            json!({
                "name": "note_draft", "label": "Note a quotation", "help": "Creates another order, writing none of its records",
                "function": "noteOrder", "ai": "never", "records": "many", "roles": ["sales:user"],
                "reads": ["state"], "when": ["state", "=", "draft"],
            }),
            json!({
                "name": "purge_draft", "label": "Purge quotations", "help": "Deletes the quotations it runs on",
                "function": "purgePage", "ai": "never", "records": "many", "roles": ["sales:manager"],
                "reads": ["state"], "when": ["state", "=", "draft"],
            }),
        ]);
    hand_over_action(order)?;
    run_ops_action(order)
}

/// The `shared_orders` rule of the module comment.
fn shared_orders(sales: &mut Json) -> Result {
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "shared_orders", "model": "sales:order", "roles": ["sales:user"],
            "filter": ["number", "starts_with", "SH"], "ops": { "read": true },
        }));
    Ok(())
}

/// The `hand_over` action of the module comment: one of its records leaves the caller's update
/// scope (`own_orders`) when `order` names it, for the scope check after an action's write.
fn hand_over_action(order: &mut Json) -> Result {
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "hand_over", "label": "Hand over", "help": "Gives one order to another salesperson, notes the rest",
            "function": "handOver", "ai": "never", "records": "many", "roles": ["sales:user"],
            "params": [
                { "name": "order", "label": "Order", "help": "The order handed over",
                  "type": { "kind": "int" }, "required": true },
                { "name": "user", "label": "User", "help": "Who gets it",
                  "type": { "kind": "int" }, "required": true },
            ],
        }));
    Ok(())
}

/// The access the module comment lists: `sales:user` reads currencies and users, `sales:manager`
/// reads users and roles, `sales:people` updates and deletes users, `sales:auditor` reads and updates
/// orders.
fn test_access(sales: &mut Json) -> Result {
    // Changing users is its own role: `sales:manager` runs schedules, and a run role never manages users.
    sales["roles"].as_array_mut().ok_or("no roles")?.push(json!({
        "id": "sales:people", "label": "People", "help": "Changes users' records", "implies": [],
    }));
    sales["access"]
        .as_array_mut()
        .ok_or("no access")?
        .extend([
            json!({ "model": "base:currency", "role": "sales:user", "read": true }),
            json!({ "model": "base:user", "role": "sales:user", "read": true }),
            json!({ "model": "base:user", "role": "sales:manager", "read": true }),
            json!({ "model": "base:user", "role": "sales:people", "read": true, "update": true, "delete": true }),
            json!({ "model": "sales:order", "role": "sales:auditor", "read": true, "update": true }),
            json!({ "model": "base:role", "role": "sales:manager", "read": true }),
        ]);
    Ok(())
}

/// [`shop`] with the logic runtime's `config` (its limits, such as the input limit).
pub async fn shop_with(
    signed: bool,
    config: PoolConfig,
) -> Result<(Server, Option<Auth<Principals>>)> {
    shop_pooled(
        signed,
        config,
        None,
        &|_| Ok(()),
        zn_auth::BreachedFile::Off,
    )
    .await
}

/// [`shop`] whose request pool locks at most `lock_cap` rows per statement (`ZN_LOCK_CAP`): `1`
/// applies every write set op by op.
pub async fn shop_capped(lock_cap: u32) -> Result<Server> {
    shop_patched(lock_cap, &|_| Ok(())).await
}

/// A change to the sales manifest of a test's own fixture.
pub type Patch<'a> = &'a (dyn Fn(&mut Json) -> Result + Sync);

/// [`shop_capped`] with the sales manifest changed by `patch`.
pub async fn shop_patched(lock_cap: u32, patch: Patch<'_>) -> Result<Server> {
    let config = PoolConfig {
        threads: 2,
        ..PoolConfig::default()
    };
    let (s, _) = shop_pooled(
        false,
        config,
        Some(&|c| c.lock_cap = lock_cap),
        patch,
        zn_auth::BreachedFile::Off,
    )
    .await?;
    Ok(s)
}

/// The test action `run_ops` (`runOps`, `sales:manager`): applies the write set its `ops` argument
/// holds as JSON text, in that order, whatever records it runs on; and `run_range` (`runRange`),
/// which updates `count` orders from id `first` on with the JSON `values`, so a test writes a run
/// of any length with a small request.
fn run_ops_action(order: &mut Json) -> Result {
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "run_ops", "label": "Run ops", "help": "Applies the write set it is given",
            "function": "runOps", "ai": "never", "records": "many", "roles": ["sales:manager"],
            "params": [
                { "name": "ops", "label": "Ops", "help": "The write set as JSON text",
                  "type": { "kind": "text" }, "required": true, "pii": false },
            ],
        }));
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "run_range", "label": "Run range", "help": "Updates orders first to first + count - 1",
            "function": "runRange", "ai": "never", "records": "many", "roles": ["sales:manager"],
            "params": [
                { "name": "first", "label": "First", "help": "The first order id",
                  "type": { "kind": "int" }, "required": true },
                { "name": "count", "label": "Count", "help": "How many orders",
                  "type": { "kind": "int" }, "required": true },
                { "name": "values", "label": "Values", "help": "The values of each update as JSON text",
                  "type": { "kind": "text" }, "required": true, "pii": false },
            ],
        }));
    Ok(())
}

/// The three manifests with the test changes, and the sales bundle with the test functions.
pub fn manifests() -> Result<(Vec<Manifest>, String)> {
    manifests_patched(&|_| Ok(()))
}

/// [`shop_capped`] whose logic may return results up to `output_bytes` (`Limits::output_bytes`), for
/// a write set of many thousand ops, and whose writers bound one statement at [`WIDE_STATEMENT`].
pub async fn shop_wide(lock_cap: u32, output_bytes: usize) -> Result<Server> {
    let config = PoolConfig {
        threads: 2,
        limits: zn_runtime::Limits {
            output_bytes,
            ..zn_runtime::Limits::default()
        },
        ..PoolConfig::default()
    };
    let tune = |c: &mut DbConfig| {
        c.lock_cap = lock_cap;
        c.write.statement = WIDE_STATEMENT;
        c.write.transaction = Some(TEST_DEADLINE);
    };
    let mut bounds = DbConfig::requests(String::new());
    tune(&mut bounds);
    bounds.check_requests(TEST_DEADLINE)?;
    let (s, _) = shop_pooled(
        false,
        config,
        Some(&tune),
        &|_| Ok(()),
        zn_auth::BreachedFile::Off,
    )
    .await?;
    Ok(s)
}

/// The writers' statement bound of [`shop_wide`]: 15 s where a server's default is 5 s
/// (`ZN_DB_STATEMENT_TIMEOUT_MS`), below the test deadline ([`TEST_DEADLINE`]) as a server's must be.
/// One update of 13,107 rows that are not updated in place (a full page, nine indexes) took 600 to
/// 660 ms here, 520 of them updating index entries (docs/decisions.md 2.3 "Writes in runs", "One
/// statement's time"), and ran past 5 s once on a shared two-core CI runner (`ZN-H453`), where its
/// write-ahead log and page writes compete with every other test's database. The test proves where
/// a run is cut and what it sends, never how fast the runner is.
const WIDE_STATEMENT: Duration = Duration::from_secs(15);

/// The request deadline of every test server (`shop_pooled`), and the writers' `transaction_timeout`
/// of [`shop_wide`], which a server sets at least at its deadline.
const TEST_DEADLINE: Duration = Duration::from_secs(20);

/// A [`Patch`]: the sales manifest with the file field `sheet` on its order lines
/// (docs/decisions.md 7.8).
pub fn sheet(sales: &mut Json) -> Result {
    let line = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .ok_or("no sales:order_line")?;
    line["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "sheet", "stable_id": 6, "label": "Sheet", "help": "A data sheet",
            "type": { "kind": "file" }, "pii": false,
        }));
    Ok(())
}

/// A [`Patch`]: [`sheet`], and the file field `document` on the orders.
pub fn attachable(sales: &mut Json) -> Result {
    sheet(sales)?;
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no sales:order")?
        .push(
            json!({ "name": "document", "stable_id": 90, "label": "Document",
                      "help": "A test file", "type": { "kind": "file" }, "pii": false }),
        );
    Ok(())
}

/// [`shop`] signed, with the breached list `file` (docs/decisions.md 7.9): not yet verified, so
/// the caller decides when [`Auth::verify_breached`] runs.
pub async fn shop_breached(file: zn_auth::BreachedFile) -> Result<(Server, Auth<Principals>)> {
    let config = PoolConfig {
        threads: 2,
        ..PoolConfig::default()
    };
    let (s, auth) = shop_pooled(true, config, None, &|_| Ok(()), file).await?;
    Ok((s, auth.ok_or("no auth")?))
}

/// [`shop`] with the real auth layer and the sales manifest changed by `patch`.
pub async fn shop_signed_patched(patch: Patch<'_>) -> Result<(Server, Option<Auth<Principals>>)> {
    let config = PoolConfig {
        threads: 2,
        ..PoolConfig::default()
    };
    shop_pooled(true, config, None, patch, zn_auth::BreachedFile::Off).await
}

/// The order's `number` a plain writable field, unique through the test rule `number_unique`, until SQ1
/// draws the sequence and builds its own index (decisions 7.17).
fn writable_number(order: &mut Json) -> Result {
    for f in order["fields"].as_array_mut().ok_or("no fields")? {
        if f["name"] == "number" {
            f["readonly"] = json!(false);
            f.as_object_mut().ok_or("no number")?.remove("sequence");
        }
    }
    let rule = json!({ "kind": "unique", "name": "number_unique", "fields": ["number"],
                       "message": "Another order already has this number" });
    order["constraints"]
        .as_array_mut()
        .ok_or("no constraints")?
        .push(rule);
    Ok(())
}

// ── gapless numbering | docs/decisions.md 7.17 ──

/// A patch numbering the order's `number` as the sales example declares it, for the tests that
/// number orders; every other test keeps it the plain field [`writable_number`] makes it.
///
/// # Errors
/// The sales manifest has no order.
pub fn numbered_number(sales: &mut Json) -> Result {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    for f in order["fields"].as_array_mut().ok_or("no fields")? {
        if f["name"] == "number" {
            f["readonly"] = json!(true);
            f["sequence"] = json!({
                "kind": "gapless", "format": "ORD-{yy}{month}-{n:4}", "reset": "month",
                "scope": ["company"], "date": "quoted_on",
                "assign": { "when": { "state": ["confirmed"] } }, "start": 1,
            });
        }
    }
    order["constraints"]
        .as_array_mut()
        .ok_or("no constraints")?
        .retain(|c| c["name"] != "number_unique");
    Ok(())
}

/// [`shop_with`] with the sales manifest changed by `patch`, too (Ticket #472: a spinning schedule).
pub async fn shop_logic(config: PoolConfig, patch: Patch<'_>) -> Result<Server> {
    let (s, _) = shop_pooled(false, config, None, patch, zn_auth::BreachedFile::Off).await?;
    Ok(s)
}

/// A [`Patch`]: `sales:user` and `sales:manager` read companies, so a contact's `company` can be
/// written through the record API (the caller checks' tests, #783; the example `base` declares no
/// access).
pub fn companies_readable(sales: &mut Json) -> Result {
    sales["access"].as_array_mut().ok_or("no access")?.extend([
        json!({ "model": "base:company", "role": "sales:user", "read": true }),
        json!({ "model": "base:company", "role": "sales:manager", "read": true }),
    ]);
    Ok(())
}
