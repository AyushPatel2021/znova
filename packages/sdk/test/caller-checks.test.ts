// Caller checks at authoring (decisions 2.2 "Caller checks"): a `model()` check `{ caller, message, field? }`
// recorded into the manifest constraint `{ kind: "caller", name, filter, message, field? }`, and the SDK's
// refusals of what `zn check` refuses as ZN-E540 to ZN-E542 (ZN-M200 to ZN-M202).

import assert from "node:assert/strict";
import { test } from "node:test";

import { CALLER_KEYS } from "../src/caller.ts";
import { extend, f, model, today } from "../src/index.ts";
import type { Condition, Me, Where } from "../src/condition.ts";
import type { ConstraintJson } from "../src/manifest.ts";
import type { LooseModel } from "../src/rows.ts";

const HEAD = { label: "Order", help: "An order", display: "number" } as const;

/** The fields every case shares: own stored fields of each kind, a list of records, two computed fields, and a readonly and a numbered one. */
const FIELDS = {
  number: f.string("Number").help("Reference").pii(false),
  state: f.enum("Status", { draft: "Draft", done: "Done" }).help("Where it is"),
  due: f.date("Due").help("When it is due").pii(false),
  company: f.ref("t:company", "Company").help("Company the order belongs to"),
  owner: f.ref("t:user", "Owner").help("Who sells"),
  tags: f.refMany("t:tag", "Tags").help("Tags"),
  lines: f.children("t:line", "Lines").help("What is sold").inverse("order"),
  total: f.decimal("Total", 16, 2).help("Sum of the lines").computed(),
  kept: f.decimal("Kept", 16, 2).help("A stored copy of the total").computed({ store: true }),
  ref_no: f.string("Their reference").help("The customer's reference, set once").pii(false).readonly(),
  code: f.string("Code").help("Numbered by the framework").pii(false).max(32).sequence({ format: "ORD-{n:4}" }),
};
const COMPUTES = { total: { uses: (o: Own) => [o.number], get: () => "0" }, kept: { formula: (o: Own) => o.total } } as never;

/** The constraints of an order model holding `checks`. */
function constraints(checks: Record<string, unknown>): readonly ConstraintJson[] {
  const m = model("t:order", { ...HEAD, fields: FIELDS, computes: COMPUTES, checks: checks as never });
  return (m.options.constraints ?? []).map((c) => c.json);
}

/** The one refusal of an order model holding the caller check `caller` (and `field`). */
function refusal(caller: unknown, field?: unknown): RegExp | string {
  try {
    constraints({ mine: { caller, message: "Not yours", ...(field === undefined ? {} : { field }) } });
  } catch (error) {
    return (error as Error).message;
  }
  return "no refusal";
}

test("a caller check records its condition as the manifest constraint kind caller, field only when given", () => {
  const got = constraints({
    own_company: { caller: (o: Own, me: Ctx) => o.company.isEmpty().or(o.company.in(me.companies)), message: "Pick one of your companies", field: "company" },
    mine: { caller: (o: Own, me: Ctx) => o.owner.is(me.user), message: "Only your own orders" },
    here: { caller: (o: Own, me: Ctx) => o.company.is(me.company).and(o.state.isNot("done")), message: "In your current company" },
    by_me: { caller: (o: Own, me: Ctx) => o.created_by.is(me.user), message: "Made by you" },
  });
  assert.deepEqual(got, [
    { kind: "caller", name: "own_company", filter: { or: [["company", "=", null], ["company", "in", { $ctx: "companies" }]] }, message: "Pick one of your companies", field: "company" },
    { kind: "caller", name: "mine", filter: ["owner", "=", { $ctx: "user" }], message: "Only your own orders" },
    { kind: "caller", name: "here", filter: { and: [["company", "=", { $ctx: "company" }], ["state", "!=", "done"]] }, message: "In your current company" },
    { kind: "caller", name: "by_me", filter: ["created_by", "=", { $ctx: "user" }], message: "Made by you" },
  ]);
  // The manifest's key order, as the engine writes it: kind, name, filter, message, field.
  assert.deepEqual(Object.keys(got[0] ?? {}), ["kind", "name", "filter", "message", "field"]);
  assert.deepEqual(CALLER_KEYS, ["user", "company", "companies"]);
});

test("a caller check reading past the written row is ZN-M200: another model, a ref_many or children field, a computed field", () => {
  const cases: readonly [string, (o: Own, me: Ctx) => unknown, RegExp][] = [
    ["a path through a ref", (o, me) => o.owner.is(me.user).and(o.company.name.is("Acme")), /ZN-M200: caller check mine of t:order reads company\.name, a field of another model through company/],
    ["a system column's path", (o, me) => o.created_by.name.is("A").or(o.owner.is(me.user)), /ZN-M200: .* reads created_by\.name, a field of another model through created_by/],
    ["a ref_many field", (o, me) => o.tags.isEmpty().or(o.owner.is(me.user)), /ZN-M200: caller check mine of t:order reads tags, a ref_many field/],
    ["any() over children", (o, me) => o.lines.any((l: Own) => l.state.is("x")).and(o.owner.is(me.user)), /ZN-M200: caller check mine of t:order reads lines, a children field/],
    ["a computed field", (o, me) => o.total.gt(0).and(o.owner.is(me.user)), /ZN-M200: caller check mine of t:order reads total, a computed field/],
    ["a stored computed field", (o, me) => o.kept.gt(0).and(o.owner.is(me.user)), /ZN-M200: caller check mine of t:order reads kept, a computed field/],
  ];
  for (const [what, caller, want] of cases) assert.match(refusal(caller) as string, want, what);
  // The fix says what to write instead.
  assert.match(refusal(cases[0]?.[1]) as string, /fix: a caller check reads the written row's own stored fields and system columns/);
});

test("a caller check that never names the caller, or names the tenant anywhere, is ZN-M201", () => {
  const cases: readonly [string, (o: Own, me: Ctx) => unknown][] = [
    ["the row alone", (o) => o.state.is("draft")],
    ["today() alone", (o) => o.due.gte(today())],
  ];
  for (const [what, caller] of cases) {
    assert.match(refusal(caller) as string, /ZN-M201: caller check mine of t:order names neither me\.user, me\.company nor me\.companies\n {2}fix: a caller check compares the written row with the caller/, what);
  }
  // The tenant is never a key: refused alone, beside a branch that names the caller, and inside a list.
  for (const caller of [(o: Own, me: Ctx) => o.owner.is(me.tenant), (o: Own, me: Ctx) => o.owner.is(me.user).or(o.company.is(me.tenant)), (o: Own, me: Ctx) => o.owner.is(me.user).or(o.number.in([me.tenant]))]) {
    assert.match(refusal(caller) as string, /ZN-M201: caller check mine of t:order names me\.tenant, which is never a key of a caller check\n {2}fix: every statement is filtered by the tenant already/);
  }
  // One branch naming the caller is enough.
  assert.equal(refusal((o: Own, me: Ctx) => o.due.gte(today()).or(o.owner.is(me.user))), "no refusal");
});

test("a caller check's field must be an editable field its condition names (ZN-M202)", () => {
  const caller = (o: Own, me: Ctx): unknown => o.owner.is(me.user).or(o.state.is("draft"));
  assert.equal(refusal(caller, "state"), "no refusal");
  assert.match(refusal(caller, "number") as string, /ZN-M202: caller check mine of t:order points at number, which its condition does not name\n {2}fix: point at an editable field the condition names: owner, state/);
  assert.match(refusal(caller, "nope") as string, /ZN-M202: .* points at nope, which is not a field of the model/);
  assert.match(refusal(caller, 3) as string, /ZN-M202: .* points at a number, not a field name/);
  // Named by the condition and still no field a user can change: a system column, a readonly or a numbered field.
  const named = (o: Own, me: Ctx): unknown => o.created_by.is(me.user).or(o.ref_no.is("A")).or(o.code.is("ORD-0001"));
  assert.match(refusal(named, "created_by") as string, /ZN-M202: caller check mine of t:order points at created_by, a system column\n {2}fix: the condition names no editable field: leave field out/);
  assert.match(refusal(named, "ref_no") as string, /ZN-M202: .* points at ref_no, a readonly field/);
  assert.match(refusal(named, "code") as string, /ZN-M202: .* points at code, a numbered field/);
  // A computed field is refused as a field before the condition is asked (it cannot name one, ZN-M200).
  assert.match(refusal(caller, "total") as string, /ZN-M202: .* points at total, a computed field\n {2}fix: point at an editable field the condition names: owner, state/);
  assert.match(refusal(caller, "kept") as string, /ZN-M202: .* points at kept, a computed field/);
});

test("a caller check is one form of a check, a recorded lambda, and an extension switches it off by name", () => {
  const caller = (o: Own, me: Ctx): unknown => o.owner.is(me.user);
  assert.throws(() => constraints({ mine: { caller, where: caller, message: "x" } }), /ZN-M047: check mine of t:order has where and caller\n {2}fix: give exactly one of unique, where, caller, test or batch/);
  assert.throws(() => constraints({ mine: { caller: "owner = me", message: "x" } }), /ZN-M048: caller check mine of t:order is not a condition lambda/);
  assert.throws(() => constraints({ mine: { caller: (o: Own) => o.nope.is(1), message: "x" } }), /ZN-M048: caller check mine of t:order names nope, which is not a field of the model/);
  assert.throws(() => constraints({ mine: { caller, message: " " } }), /message of check mine of t:order must be a non-empty string/);
  // Operators are refused as in every condition.
  assert.throws(() => constraints({ mine: { caller: (o: Own, me: Ctx) => o.owner.is(me.user) && o.state.is("draft"), message: "x" } }), /ZN-M048/);
  assert.deepEqual(extend("t:order", { checks: { own_company: false } }).disable, ["own_company"]);
});

/** The record and caller as the recorder hands them to a lambda, loosely typed for the refusals above. */
type Node = Where<LooseModel>[string] & { readonly name: Node; any(test: (row: Own) => Condition): Condition };
type Own = { readonly [K in "number" | "state" | "due" | "company" | "owner" | "tags" | "lines" | "total" | "kept" | "ref_no" | "code" | "created_by" | "nope"]: Node };
type Ctx = Me;
