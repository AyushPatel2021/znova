// Recorded lambdas (decisions 4 "Module authoring"): every condition method records the filter AST the
// engine compiles (the table is also `crates/zn-engine/tests/fixtures/conditions.json`, which
// `crates/zn-engine/tests/conditions.rs` compiles, so the SDK and the engine provably agree), and an
// operator in a condition, a formula or a `uses` list is refused instead of recording a wrong rule.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { always, FIELD_METHODS, never, recordCondition, today } from "../src/condition.ts";
import { checkCondition, type FilterJson } from "../src/filter.ts";
import { formulaValue, recordFormula } from "../src/formula.ts";
import { checkRecordedLambda, MAX_LAMBDA_DEPTH, MAX_LAMBDA_SOURCE, MAX_LAMBDA_TOKENS, type RecordingGrammar } from "../src/grammar.ts";
import { recordPaths } from "../src/paths.ts";
import { REPO } from "./helpers.ts";

// The record is typed `any` on purpose: these lambdas feed the recorder what the typed API forbids
// (operators on recordings), which is what the recorder must refuse at build time.
type O = any;
type Lambda = (o: O, me: { readonly user: unknown; readonly companies: unknown }) => unknown;

const record = (lambda: Lambda): FilterJson => recordCondition("t", lambda, undefined);

/**
 * One case per condition method and combinator, on the engine fixture's `sales:order` (number, customer,
 * state, ordered_on, currency, total, lines with product and quantity).
 */
const METHOD_CASES: readonly (readonly [string, Lambda, FilterJson])[] = [
  ["is", (o) => o.state.is("draft"), ["state", "=", "draft"]],
  ["isNot", (o) => o.state.isNot("done"), ["state", "!=", "done"]],
  ["in", (o) => o.state.in(["draft", "confirmed"]), ["state", "in", ["draft", "confirmed"]]],
  ["notIn", (o) => o.state.notIn(["done"]), ["state", "not_in", ["done"]]],
  ["gt", (o) => o.total.gt("100"), ["total", ">", "100"]],
  ["gte", (o) => o.total.gte(5), ["total", ">=", 5]],
  ["lt", (o) => o.ordered_on.lt(today()), ["ordered_on", "<", { $date: "today" }]],
  ["lte", (o) => o.ordered_on.lte(today().minus(30, "days")), ["ordered_on", "<=", { $date: "today-30d" }]],
  ["contains", (o) => o.number.contains("Q"), ["number", "contains", "Q"]],
  ["icontains", (o) => o.number.icontains("q"), ["number", "icontains", "q"]],
  ["startsWith", (o) => o.number.startsWith("SO"), ["number", "starts_with", "SO"]],
  ["isSet", (o) => o.ordered_on.isSet(), ["ordered_on", "!=", null]],
  ["isEmpty", (o) => o.ordered_on.isEmpty(), ["ordered_on", "=", null]],
  ["ref is me.user", (o, me) => o.customer.owner.is(me.user), ["customer.owner", "=", { $ctx: "user" }]],
  ["ref in me.companies", (o, me) => o.customer.company.in(me.companies), ["customer.company", "in", { $ctx: "companies" }]],
  ["any", (o) => o.lines.any((l: O) => l.product.is("service")), ["lines.product", "=", "service"]],
  ["any with or", (o) => o.lines.any((l: O) => l.product.is("a").or(l.quantity.gt(2))), { or: [["lines.product", "=", "a"], ["lines.quantity", ">", 2]] }],
  ["and", (o) => o.state.is("draft").and(o.total.gt(0)), { and: [["state", "=", "draft"], ["total", ">", 0]] }],
  ["or", (o) => o.state.is("draft").or(o.state.is("confirmed")), { or: [["state", "=", "draft"], ["state", "=", "confirmed"]] }],
  ["not", (o) => o.state.is("done").not(), { not: ["state", "=", "done"] }],
];

test("every condition method records the filter AST the engine compiles", () => {
  const recorded = METHOD_CASES.map(([name, lambda, expected]) => {
    const filter = record(lambda);
    assert.deepEqual(filter, expected, name);
    return { name, filter };
  });
  const fixture = JSON.parse(readFileSync(join(REPO, "crates/zn-engine/tests/fixtures/conditions.json"), "utf8")) as unknown;
  assert.deepEqual(fixture, recorded, "conditions.json must hold exactly this table: the engine test compiles it");
});

test("any() refuses an and or a not, which the AST cannot scope to one related record", () => {
  assert.throws(() => record((o) => o.lines.any((l: O) => l.product.is("a").and(l.quantity.gt(1)))), /ZN-M048.*holds an and or a not/s);
  assert.throws(() => record((o) => o.lines.any((l: O) => l.product.is("a").not())), /ZN-M048.*holds an and or a not/s);
  assert.throws(() => record((o) => o.lines.any((l: O) => l.product.is("a").or(l.quantity.gt(1).not()))), /ZN-M048.*holds an and or a not/s);
});

// ── Operators (one case per operator) ──

const OPERATORS: readonly (readonly [string, Lambda])[] = [
  ["&&", (o) => o.state.is("draft") && o.total.gt(0)],
  ["||", (o) => o.state.is("draft") || o.total.gt(0)],
  ["??", (o) => o.state.is("draft") ?? o.total.gt(0)],
  ["?", (o) => (o.total.gt(0) ? o.state.is("draft") : o.state.is("done"))],
  ["!", (o) => o.state.is("draft").and(!o.total.gt(0))],
  ["===", (o) => o.state.is(o.number === "x")],
  ["==", (o) => o.state.is((o.number == "x"))],
  ["!==", (o) => o.state.is((o.number !== "x"))],
  ["!=", (o) => o.state.is((o.number != "x"))],
  ["<", (o) => o.state.is(((o.total) < 1))],
  ["<=", (o) => o.state.is(((o.total) <= 1))],
  [">", (o) => o.state.is(((o.total) > 1))],
  [">=", (o) => o.state.is(((o.total) >= 1))],
];

test("a condition holding an operator is refused, naming it", () => {
  for (const [operator, lambda] of OPERATORS) {
    assert.throws(() => record(lambda), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M048") && e.message.includes(`the operator ${operator},`), operator);
  }
  // Assignment operators that short-circuit are operators too.
  assert.throws(() => record((o) => { let c = o.state.is("draft"); c &&= o.total.gt(0); return c; }), /operator &&=/);
});

test("a condition built and dropped is refused", () => {
  const dropped = new Function("return (o) => { const a = o.state.is('draft'); return o.total.gt(0); }")() as Lambda;
  assert.throws(() => record(dropped), /ZN-M048.*never uses it/s);
});

test("a value used with an operator or as text is outside the grammar", () => {
  assert.throws(() => record((o) => o.state.is(`${o.number}`)), /ZN-M092.*template literal/s);
  assert.throws(() => record((o) => o.total.gt(o.total + 1)), /ZN-M092.*`\+`/s);
});

test("a formula holding an operator, or using a value as a number, is refused", () => {
  type C = O;
  const formula = (lambda: (o: C) => unknown): unknown => recordFormula("t", lambda, undefined);
  for (const [operator, lambda] of [
    ["?", (o: C) => ((o.quantity) ? o.quantity : o.price)],
    [">", (o: C) => ((o.quantity) > (o.price) ? o.quantity : o.price)],
    ["||", (o: C) => o.quantity || o.price],
    ["&&", (o: C) => o.quantity && o.price],
    ["??", (o: C) => o.quantity ?? o.price],
  ] as const) {
    assert.throws(() => formula(lambda), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M047") && e.message.includes(`the operator ${operator.slice(0, 1)}`), operator);
  }
  assert.throws(() => formula((o) => o.quantity.plus(o.price + 1)), /ZN-M092.*`\+`/s);
  assert.throws(() => formula((o) => o.quantity.plus(`${o.price}`)), /ZN-M092.*template literal/s);
});

test("a uses list holding an operator, or arithmetic on a path, is refused", () => {
  const uses = (lambda: (o: O) => unknown): string[] => recordPaths("t", lambda, undefined);
  assert.deepEqual(uses((o) => [o.total, o.lines]), ["total", "lines"]);
  for (const [operator, lambda] of [
    ["&&", (o: O) => [o.total && o.lines]],
    ["||", (o: O) => [o.total || o.lines]],
    ["??", (o: O) => [o.total ?? o.lines]],
    ["?", (o: O) => [o.total ? o.total : o.lines]],
    ["!", (o: O) => [!o.total, o.lines]],
  ] as const) {
    assert.throws(() => uses(lambda), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M049") && e.message.includes(`the operator ${operator},`), operator);
  }
  assert.throws(() => uses((o) => [o.total + 1]), /ZN-M092.*`\+`/s);
});

// ── The grammar (ZN-M092): outer code never runs with the record ──

/** What outer code ran: every helper below adds its name, so a refusal that ran one is caught. */
const ran: string[] = [];
const mark = (name: string): void => void ran.push(name);
const helpers = {
  and: (o: O): unknown => (mark("and"), o.state.is("draft")),
  pick: (): string => (mark("pick"), "draft"),
  num: (): number => (mark("num"), 1),
  field: (): string => (mark("field"), "state"),
  tag: (..._parts: unknown[]): string => (mark("tag"), "draft"),
  it: function* it(): Generator<string> {
    mark("it");
    yield "draft";
  },
  proto: new Proxy(Object.create(null) as object, {
    has: () => (mark("proto"), true),
    get: () => (mark("proto"), "today"),
  }),
};
// Helpers in the shapes the earlier reviews found: each records a wrong rule if it runs on the recording.
const draftAndPositive = (o: O): unknown => (mark("draftAndPositive"), o.state !== "draft" && o.total.gt(0));
const mineOrCompany = (o: O, m: O): unknown => (mark("mineOrCompany"), o.state === "draft" ? o.owner.is(m.user) : o.company.in(m.companies));
const draftOrMine = (o: O, m: O): unknown => (mark("draftOrMine"), o.state === "draft" || o.owner.is(m.user));
const todayLike = (o: O): unknown => (mark("todayLike"), o);
class Wrapper {
  readonly o: unknown;
  constructor(o: unknown) {
    mark("Wrapper");
    this.o = o;
  }
}
class Anything {
  static [Symbol.hasInstance](_value: unknown): boolean {
    mark("hasInstance");
    return true;
  }
}

/** `run` is refused with ZN-M092 and no helper ran: the grammar refused the source before running it. */
function refusedUnrun(name: string, run: () => unknown, message?: RegExp): void {
  ran.length = 0;
  assert.throws(run, (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M092") && (message === undefined || message.test(e.message)), name);
  assert.deepEqual(ran, [], `${name}: outer code ran`);
}
const formula = (lambda: (o: O) => unknown): unknown => recordFormula("t", lambda, undefined);
const uses = (lambda: (o: O) => unknown): string[] => recordPaths("t", lambda, undefined);

test("names have scopes: a nested parameter, a block, var and a nested function bind nothing outside", () => {
  const cases: readonly (readonly [string, () => unknown])[] = [
    // M1: a nested arrow's parameter is no root outside it.
    ["nested parameter used outside", () => record((o) => o.lines.any((helpers: O) => helpers.x.is(1)).and(helpers.and(o)))],
    ["nested destructured parameter", () => record((o) => o.lines.any(({ helpers }: O) => helpers.x.is(1)).and(helpers.and(o)))],
    ["an arrow outside any()", () => record((o) => [(helpers: O) => helpers, helpers.and(o)][1])],
    ["rebinding in a block", () => record((o) => { { const h = o; void h; } const h = helpers; return h.and(o); })],
    ["var", () => record((o) => { var h = helpers; return h.and(o); })],
    ["let", () => record((o) => { let h = o.state.is("a"); return h; })],
    ["a nested function today", () => record((o) => { function today(): unknown { return helpers.and(o); } return o.ordered_on.lt(today()); })],
    ["a const named today", () => record((o) => { const today = o.state; return today.is("a"); })],
    ["a parameter named today", () => record(((o: O, today: O) => today().and(o)) as Lambda)],
    ["a const used before it is bound", () => record(new Function("return (o) => { const a = b.is('x'); const b = o.state; return a; }")() as Lambda)],
    ["a const naming itself", () => record(new Function("return (o) => { const a = a.and(o); return a; }")() as Lambda)],
    ["three parameters", () => record(((o: O, _m: O, h: O) => h.and(o)) as Lambda)],
    ["a formula with two parameters", () => formula(((o: O, h: O) => h.plus(o)) as (o: O) => unknown)],
  ];
  for (const [name, run] of cases) refusedUnrun(name, run);
});

test("outer names used as values, not calls, are refused: object literals, templates, operators, spread", () => {
  const cases: readonly (readonly [string, () => unknown])[] = [
    // M2: each installs an outer hook that would receive the record.
    ["template toString", () => record((o) => o.state.is(`${{ r: o, toString: helpers.pick }}`))],
    ["valueOf through *", () => record((o) => o.total.gt(1 * ({ r: o, valueOf: helpers.num } as O)))],
    ["valueOf in a formula's times()", () => formula((o) => o.quantity.times(1 * ({ r: o, valueOf: helpers.num } as O)))],
    ["valueOf object in times()", () => formula((o) => o.quantity.times({ r: o, valueOf: helpers.num } as O))],
    ["globalThis", () => record((o) => o.total.gt(globalThis.Number({ r: o, valueOf: helpers.num })))],
    ["Symbol.toPrimitive on __proto__", () => record((o) => o.state.is({ __proto__: { [Symbol.toPrimitive]: helpers.pick }, r: o } as O))],
    // oxlint-disable-next-line typescript/unbound-method -- an iterator taken on purpose
    ["spread with Symbol.iterator", () => record((o) => o.state.in([...({ r: o, [Symbol.iterator]: helpers.it } as O)]))],
    ["an outer __proto__ read by valueJson", () => record((o) => o.ordered_on.lt({ __proto__: helpers.proto, r: o } as O))],
    ["a computed field name in a condition", () => record((o) => o[`${{ r: o, toString: helpers.field }}`].is(1))],
    ["a computed field name in uses", () => uses((o) => [o[`${{ r: o, toString: helpers.field }}`]])],
    ["an object getter", () => record((o) => o.state.is({ get v() { return helpers.pick(); } }.v))],
    ["a tagged template", () => record((o) => o.state.is(helpers.tag`x${o}`))],
    ["a label", () => record((o) => { outer: return o.state.is("a"); })],
    ["a regular expression", () => record((o) => o.state.is(/draft/.source))],
    ["a class expression", () => record((o) => o.state.is(new (class { constructor() { mark("class"); } })()))],
    ["a class declaration", () => record((o) => { class A { static x = mark("class"); } void A; return o.state.is("a"); })],
    ["typeof", () => record((o) => o.state.is(typeof o))],
    ["a comma", () => record((o) => (helpers.and(o), o.state.is("a")))],
    ["undefined", () => record((o) => o.state.is(undefined))],
    ["this", () => record(function (this: O, o: O) { return this.and(o); } as Lambda)],
    ["arguments", () => record(function (o: O) { return arguments[0].state.is(o); } as Lambda)],
    ["eval", () => record((o) => o.state.is(eval("1")))],
    ["Symbol", () => record((o) => o.state.is(Symbol.iterator))],
    ["an optional call", () => record((o) => o.state?.is("a"))],
    ["?. later in a chain", () => record((o) => o.customer?.owner?.is(1))],
    ["a constructor step", () => formula((o) => o.quantity.constructor.plus(1))],
    ["a field read on a built value", () => record((o) => o.state.is("a").ast)],
    ["a return then a line break", () => record(new Function("return (o) => {\n  return\n  o.state.is('a');\n}")() as Lambda)],
  ];
  for (const [name, run] of cases) refusedUnrun(name, run);
});

test("helpers with operators, aliases, wrappers, instanceof and in are refused before they run", () => {
  const cases: readonly (readonly [string, () => unknown])[] = [
    // rev40b: a helper's `!==`, ternary or `||` acts on the recording.
    ["g(o)", () => record((o) => draftAndPositive(o))],
    ["ternary helper", () => record((o, m) => mineOrCompany(o, m))],
    ["|| helper", () => record((o, m) => draftOrMine(o, m))],
    ["helper inside a method", () => record((o, m) => o.total.gt(0).and(draftOrMine(o, m)))],
    ["helper.call", () => record((o) => draftAndPositive.call(null, o))],
    ["method of an outer object", () => record((o) => ({ and: draftAndPositive }).and(o))],
    ["a builder name on an outer object", () => record((o) => helpers.and(o))],
    ["new", () => record((o) => new Wrapper(o))],
    ["computed callee", () => record((o) => [draftAndPositive][0]?.(o))],
    ["today-like helper", () => record((o) => o.ordered_on.lt(todayLike(o)))],
    // rev40c: aliases, wrappers and outer operators.
    ["const bound to an outer object", () => record((o) => { const h = helpers; return h.and(o); })],
    ["const destructured from an outer list", () => record((o) => { const [h] = [helpers]; return h.and(o); })],
    ["a method of me that is not a parameter", () => record((o) => (me as unknown as typeof helpers).and(o))],
    ["today() with a record argument", () => record((o) => o.ordered_on.lt(today().minus(o.quantity, "days")))],
    ["a method on always()", () => record((o) => always().and(o.state.is("a")))],
    ["bound", () => record(draftOrMine.bind(null) as Lambda)],
    ["native", () => record(Math.max as unknown as Lambda)],
    ["Proxy", () => record(new Proxy(draftOrMine, {}) as Lambda)],
    ["a bound lambda handed to any()", () => record((o) => o.lines.any(draftAndPositive.bind(null)))],
    ["instanceof", () => record((o) => o.state.is(o.number instanceof Anything))],
    ["in", () => record((o) => o.state.is("number" in o))],
  ];
  for (const [name, run] of cases) refusedUnrun(name, run);
});
const me = { user: { $ctx: "user" }, companies: { $ctx: "companies" } };

test("a condition that branches, loops or assigns is refused", () => {
  let saved: unknown;
  const cases: readonly (readonly [string, Lambda])[] = [
    ["if", (o) => { if (o.state) return o.state.is("a"); return o.state.is("b"); }],
    ["switch", (o) => { switch (o.state) { default: return o.state.is("a"); } }],
    ["for", (o) => { for (const c of [o.state.is("a")]) return c; return o.state.is("b"); }],
    ["assignment", (o) => { saved = o; return o.state.is("a"); }],
    ["reassignment", (o) => { let c = o.state.is("a"); c = o.state.is("b"); return c; }],
    ["expression statement", (o) => { o.state.is("draft"); return o.total.gt(0); }],
  ];
  for (const [name, lambda] of cases) refusedUnrun(name, () => record(lambda));
  assert.equal(saved, undefined, "refused before it ran");
});

test("a lambda handed to any() or sum() is written inline: a named one is refused", () => {
  const isService = (l: O): unknown => (mark("isService"), l.product.is("service"));
  refusedUnrun("any(named)", () => record((o) => o.lines.any(isService)), /`isService` as the argument of \.any\(\), which takes a lambda written inline/);
  const amount = (l: O): unknown => (mark("amount"), l.quantity.times(l.price, 2));
  refusedUnrun("sum(named)", () => formula((o) => o.lines.sum(amount)));
  refusedUnrun("a helper inside sum()", () => formula((o) => o.lines.sum((l: O) => amount(l))));
  assert.deepEqual(record((o) => o.lines.any((l: O) => l.product.is("service"))), ["lines.product", "=", "service"]);
  assert.deepEqual(record((o) => o.lines.any(function (l: O) { return l.product.is("service"); })), ["lines.product", "=", "service"]);
  assert.deepEqual(formula((o) => o.lines.sum((l: O) => l.quantity.times(l.price, 2)).round(2)), { op: "round", scale: 2, args: [{ op: "sum", path: "lines", of: { op: "mul", scale: 2, args: [{ field: "quantity" }, { field: "price" }] } }] });
  // A nested lambda has its own scope: the outer record is not in it (its paths would be read from the row).
  refusedUnrun("outer name inside sum()", () => formula((o) => o.lines.sum((l: O) => l.quantity.times(o.rate))));
});

test("what the grammar takes still records: methods, me, today(), always(), consts, literals, a lambda passed whole", () => {
  assert.deepEqual(record((o, m) => o.owner.is(m.user).or(o.company.in(m.companies))), { or: [["owner", "=", { $ctx: "user" }], ["company", "in", { $ctx: "companies" }]] });
  assert.deepEqual(record((o) => { const a = o.state.is("draft"); return a.and(o.ordered_on.gte(today().minus(30, "days"))); }), { and: [["state", "=", "draft"], ["ordered_on", ">=", { $date: "today-30d" }]] });
  assert.deepEqual(record((o) => { const d = today().plus(1, "weeks"); const s = o.state; return s.is("a").and(o.ordered_on.lt(d)); }), { and: [["state", "=", "a"], ["ordered_on", "<", { $date: "today+1w" }]] });
  assert.deepEqual(record((o) => (o.total).gte(-5).or(o.total.is(null), o.flag.is(true), o.big.is(10n), o.state.in(["a", "b",]),)), {
    or: [["total", ">=", -5], ["total", "=", null], ["flag", "=", true], ["big", "=", 10], ["state", "in", ["a", "b"]]],
  });
  assert.deepEqual(record((o) => o?.state.is("a")), ["state", "=", "a"]);
  assert.deepEqual(record(draftLike), ["state", "=", "draft"]);
  assert.deepEqual(recordCondition("t", () => always(), undefined), { and: [] });
  assert.deepEqual(record(function where(o: O) { return o.do.is(1); }), ["do", "=", 1]);
  const method = { where(o: O) { return o.state.is("x"); } };
  // oxlint-disable-next-line typescript/unbound-method -- the recorder reads the source, never calls with this
  assert.deepEqual(record(method.where), ["state", "=", "x"]);
  // Comments are not code; a parameter may be named like a contextual keyword.
  assert.deepEqual(record((type /* the record */) => type.state.is("a")), ["state", "=", "a"]);
  assert.deepEqual(uses((o) => [o.total, o.customer.blocked]), ["total", "customer.blocked"]);
  // Destructuring is not in the grammar: name the parameter.
  refusedUnrun("destructured parameter", () => record(({ state }) => state.in(["a", "b"]).not()));
});
const draftLike = (o: O): unknown => o.state.is("draft");

test("a uses lambda calls nothing", () => {
  const common = (o: O): unknown[] => (mark("common"), [o.total]);
  refusedUnrun("common(o)", () => uses((o) => common(o)));
  refusedUnrun("spread", () => uses((o) => [...common(o), o.lines]));
  refusedUnrun("a method", () => uses((o) => [o.total.is(1)]));
});

test("METHOD_CASES covers every field method", () => {
  const named = new Set(METHOD_CASES.map(([name]) => name.split(" ")[0]));
  for (const method of FIELD_METHODS) assert.ok(named.has(method), `no case for ${method}`);
});

// ── The second layer: what the SDK functions return is branded ──

test("recording runs no module code: a shadowing today, always or never is never called, the SDK's own is read", () => {
  // rev40f: `always = () => never()`, `today = () => me.user`, `today = () => "posted"`. The recorder
  // interprets the parse, so the names mean the SDK's functions whatever the module binds them to (and a
  // module file that rebinds them does not load, `scan.ts` findShadowedBuilder). No outer code runs.
  const shadows: readonly (readonly [string, string, unknown, FilterJson])[] = [
    ["always = () => never()", "() => always()", () => (mark("always"), never()), { and: [] }],
    ["never = () => always()", "() => never()", () => (mark("never"), always()), { or: [] }],
    ["today = () => me.user", "(o) => o.ordered_on.lt(today())", () => (mark("today"), { $ctx: "user" }), ["ordered_on", "<", { $date: "today" }]],
    ["today = () => \"posted\"", "(o) => o.state.is(today())", () => (mark("today"), "posted"), ["state", "=", { $date: "today" }]],
    ["today().plus on a fake", "(o) => o.ordered_on.lt(today().plus(1, 'days'))", () => (mark("today"), { plus: () => mark("plus") }), ["ordered_on", "<", { $date: "today+1d" }]],
  ];
  for (const [name, source, outer, expected] of shadows) {
    const lambda = new Function("today", "always", "never", `return ${source};`)(outer, outer, outer) as Lambda;
    ran.length = 0;
    assert.deepEqual(record(lambda), expected, name);
    assert.deepEqual(ran, [], `${name}: the shadow ran`);
  }
  // A proxy that claims to be a condition is not one: no trap runs.
  const fake = new Proxy(Object.create(null) as object, { getPrototypeOf: () => (mark("getPrototypeOf"), Object.prototype), get: () => mark("get") });
  ran.length = 0;
  assert.throws(() => always().and(fake as never), /ZN-M048/);
  assert.deepEqual(ran, []);
});

test("recording never calls the lambda: rebound globals and a patched toString change nothing", () => {
  // rev40f: a model file rebinding `globalThis.Function` made the recorder scan a fake source, and
  // rebinding `globalThis.Object` made freezing a no-op. The sandbox now locks those bindings
  // (sandbox.test.ts); here, in a realm where they are still writable, the SDK uses what it captured.
  const helper = (o: O): unknown => (mark("helper"), o.state.is("a"));
  const lambda = (o: O): unknown => helper(o);
  Object.defineProperty(lambda, "toString", { value: () => "(o) => o.state.is('a')" });
  const realFunction = globalThis.Function;
  const realObject = globalThis.Object;
  const fakeFunction = function Function(): unknown { return undefined; } as unknown as FunctionConstructor;
  Object.defineProperty(fakeFunction, "prototype", { value: { toString: () => "(o) => o.state.is('a')" } });
  const fakeObject = { ...realObject, freeze: <T,>(value: T): T => value, isFrozen: (): boolean => true, hasOwn: (): boolean => true, keys: (): string[] => [] };
  ran.length = 0;
  let filter: FilterJson | undefined;
  try {
    (globalThis as { Function: unknown }).Function = fakeFunction;
    (globalThis as { Object: unknown }).Object = fakeObject;
    assert.throws(() => record(lambda as Lambda), /ZN-M092.*a call of helper\(\)/s);
    filter = record((o) => o.state.in(["a", "b"]));
  } finally {
    (globalThis as { Function: unknown }).Function = realFunction;
    (globalThis as { Object: unknown }).Object = realObject;
  }
  assert.deepEqual(ran, []);
  assert.ok(Object.isFrozen(filter) && Object.isFrozen((filter as readonly unknown[])[2]), "the recorded AST is frozen with the captured Object.freeze");
});

test("a formula operand or scale the SDK did not make is refused without running its code", () => {
  const quantity = formulaValue({ field: "quantity" });
  const value = { valueOf: () => (mark("valueOf"), 1), toString: () => (mark("toString"), "1"), toJSON: () => (mark("toJSON"), 1) };
  ran.length = 0;
  assert.throws(() => quantity.times(value as never), /ZN-M092.*did not make/s);
  assert.throws(() => quantity.times(2, value as never), /ZN-M047.*scale is an object/s);
  assert.throws(() => quantity.plus([1] as never), /ZN-M092/);
  assert.deepEqual(ran, []);
});

// ── Limits (rule 18) ──

test("a recorded lambda is bounded in length, tokens and nesting", () => {
  const grammar: RecordingGrammar = { methods: new Set(["is"]), lambdas: new Set(), free: new Set(), shifted: new Set(), params: 1 };
  // `(o) => [1,1,...,]`: 6 tokens plus 2 per item.
  const list = (items: number, trailing: boolean): string => `(o) => [${Array.from({ length: items }, () => "1").join(",")}${trailing ? "," : ""}]`;
  assert.equal(checkRecordedLambda(list((MAX_LAMBDA_TOKENS - 6) / 2, true), grammar), undefined);
  assert.match(checkRecordedLambda(list((MAX_LAMBDA_TOKENS - 6) / 2 + 1, false), grammar)?.what ?? "", /more than 4096 tokens/);
  // `(o) => ((...(o.x)...))`: the lambda and each expression are one level.
  const nested = (levels: number): string => `(o) => ${"(".repeat(levels)}o.x${")".repeat(levels)}`;
  assert.equal(checkRecordedLambda(nested(MAX_LAMBDA_DEPTH - 2), grammar), undefined);
  assert.match(checkRecordedLambda(nested(MAX_LAMBDA_DEPTH - 1), grammar)?.what ?? "", /nesting deeper than 32/);
  // `(o) => "aaa..."`: 9 characters around the text.
  const long = (length: number): string => `(o) => "${"a".repeat(length - 9)}"`;
  assert.equal(long(MAX_LAMBDA_SOURCE).length, MAX_LAMBDA_SOURCE);
  assert.equal(checkRecordedLambda(long(MAX_LAMBDA_SOURCE), grammar), undefined);
  assert.match(checkRecordedLambda(long(MAX_LAMBDA_SOURCE + 1), grammar)?.what ?? "", /longer than 65536 characters/);
  const huge = new Function(`return (o) => o.state.is("${"a".repeat(MAX_LAMBDA_SOURCE)}");`)() as Lambda;
  assert.throws(() => record(huge), /ZN-M092.*longer than 65536/s);
});

// ── Every refusal branch of the parser (rev40e) ──

test("every refusal branch of the parser refuses, and nothing of the lambda runs", () => {
  /** `source` compiled as a lambda, with `today` bound to the SDK's own unless given. */
  const compiled = (source: string, todayFn: unknown = today): Lambda => new Function("today", "mark", `return ${source};`)(todayFn, mark) as Lambda;
  const cases: readonly (readonly [string, () => unknown, RegExp])[] = [
    ["function*", () => record(function* (o: O) { mark("generator"); yield o; } as unknown as Lambda), /a generator function/],
    ["async arrow", () => record((async (o: O) => (mark("async"), o.state.is("a"))) as unknown as Lambda), /not one function expression/],
    ["async function", () => record(async function (o: O) { mark("async"); return o.state.is("a"); } as unknown as Lambda), /not one function expression/],
    ["a hole in a list", () => record(compiled("(o) => o.state.in([1,,2])")), /a hole in a list/],
    ["a spread argument", () => record(compiled("(o) => o.state.in(...[['a']])")), /a spread \.\.\./],
    ["an escaped constructor", () => formula(compiled("(o) => o.quantity.constr\\u0075ctor.plus(1)") as (o: O) => unknown), /\.constructor, which is not a field name/],
    ["an escaped __proto__", () => record(compiled("(o) => o.\\u005f_proto__.is(1)")), /\.__proto__, which is not a field name/],
    ["an escaped today bound by const", () => record(compiled("(o) => { const tod\\u0061y = o.state; return tod\\u0061y.is('a'); }")), /a binding named today/],
    ["an escaped today as a parameter", () => record(compiled("(o, tod\\u0061y) => tod\\u0061y.is('a')")), /a binding named today/],
    ["U+2028 after return", () => record(compiled("(o) => { return\u2028o.state.is('a'); }")), /a return followed by a line break/],
    ["U+2029 after return", () => record(compiled("(o) => { return\u2029o.state.is('a'); }")), /a return followed by a line break/],
    ["a line break in a comment after return", () => record(compiled("(o) => { return /*\n*/ o.state.is('a'); }")), /a return followed by a line break/],
    ["today(o)", () => record(compiled("(o) => o.ordered_on.lt(today(o))", (...args: unknown[]) => (mark("today"), args))), /today\(\) with arguments: it takes none/],
    ["an optional call ?.(", () => record((o) => o.state.is?.("a")), /\?\.\( or \?\.\[/],
    ["an optional element access ?.[", () => record((o) => o?.["state"].is("a")), /\?\.\( or \?\.\[/],
    ["element access after a path", () => record((o) => o.state["is"]("a")), /an element access \[\.\.\.\]/],
    ["element access after a field", () => formula((o) => o.lines["0"].plus(1)), /an element access \[\.\.\.\]/],
    ["function today(o)", () => record(function today(o: O) { mark("today"); return o.state.is("a"); } as Lambda), /a binding named today/],
    ["function always(o)", () => record(function always(o: O) { mark("always"); return o.state.is("a"); } as Lambda), /a binding named always/],
    ["a function calling its own name", () => record(function where(o: O): unknown { return o.state.is("a").and(where(o)); } as Lambda), /where, the function's own name/],
    ["a function using its own name as a value", () => record(function where(o: O): unknown { return o.state.in(where); } as Lambda), /where, the function's own name/],
  ];
  for (const [name, run, message] of cases) refusedUnrun(name, run, message);
});

test("a source the recorder cannot read is refused, never accepted", () => {
  const grammar: RecordingGrammar = { methods: new Set(["is"]), lambdas: new Set(), free: new Set(), shifted: new Set(), params: 1 };
  // The catch-all: an internal throw while parsing is a refusal, not an acceptance.
  const throwing = { ...grammar, methods: { has: (): boolean => { throw new Error("boom"); } } as unknown as ReadonlySet<string> };
  assert.deepEqual(checkRecordedLambda("(o) => o.a.is(1)", throwing), { what: "a source the recorder cannot read", at: 0 });
  // Trivia the TypeScript scanner skips but JavaScript does not read as trivia.
  const refused: readonly (readonly [string, string, RegExp])[] = [
    ["a merge conflict marker", "(o) => {\n<<<<<<< HEAD\nreturn o.a.is(1)\n}", /a merge conflict marker/],
    ["a conflict separator", "(o) => {\nreturn o.a.is(1)\n=======\n}", /a merge conflict marker/],
    ["a #! line", "#!x\n(o) => o.a.is(1)", /which the recorder cannot read/],
    ["a stray # at the end", "(o) => o.a.is(1) #", /a character the recorder cannot read/],
    ["a # before a name", "(o) => o.a.is(1) #x", /`#x`/],
    ["U+200B", "(o) =>\u200Bo.a.is(1)", /does not read as whitespace/],
    ["U+0085", "(o) =>\u0085o.a.is(1)", /does not read as whitespace/],
    ["an unterminated comment", "(o) => o.a.is(1) /* x", /an unterminated comment/],
  ];
  for (const [name, source, message] of refused) assert.match(checkRecordedLambda(source, grammar)?.what ?? "accepted", message, name);
  // What JavaScript reads as whitespace or a line break stays accepted.
  for (const source of ["(o) => o.a.is(1)", "(o) =>\uFEFFo.a.is(1)", "(o) =>\u00A0o.a.is(1)", "(o) =>\u3000o.a.is(1)", "(o) =>\t\v\fo.a.is(1)", "(o) =>\u2028o.a.is(1)", "(o) => // c\n o.a.is(1)"]) {
    assert.equal(checkRecordedLambda(source, grammar), undefined, JSON.stringify(source));
  }
});

test("a formula reading a field named like a member of a formula value is refused (ZN-M093)", () => {
  const refusedM093 = (name: string, run: () => unknown): void => {
    ran.length = 0;
    assert.throws(run, (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M093"), name);
    assert.deepEqual(ran, [], `${name}: it ran`);
  };
  for (const member of ["ast", "plus", "minus", "times", "div", "round", "sum"]) {
    refusedM093(`o.customer.${member}`, () => formula(new Function(`return (o) => o.customer.${member}.plus(1)`)() as (o: O) => unknown));
    refusedM093(`o.${member}`, () => formula(new Function(`return (o) => o.${member}`)() as (o: O) => unknown));
  }
  refusedM093("inside sum()", () => formula((o) => o.lines.sum((l: O) => l.round)));
  // A read on what a method returned is the grammar's (ZN-M092), whatever its name.
  refusedUnrun("a member read on a built value", () => formula((o) => o.quantity.times(2).round), /read on what a builder method returned/);
  // Conditions and uses lists have no such members: the names are fields there.
  assert.deepEqual(record((o) => o.round.is(1)), ["round", "=", 1]);
  assert.deepEqual(uses((o) => [o.plus, o.lines.ast]), ["plus", "lines.ast"]);
});

test("$ctx companies is compared with in or not_in only, never under another operator or inside a list (ZN-M174)", () => {
  assert.deepEqual(record((o, me) => o.company.in(me.companies)), ["company", "in", { $ctx: "companies" }]);
  assert.deepEqual(record((o, me) => o.company.notIn(me.companies)), ["company", "not_in", { $ctx: "companies" }]);
  // Each other operator a field method writes: the record and caller are built as source, so no type stops them.
  const methods: readonly [string, string][] = [["is", "="], ["isNot", "!="], ["gt", ">"], ["gte", ">="], ["lt", "<"], ["lte", "<="], ["contains", "contains"], ["icontains", "icontains"], ["startsWith", "starts_with"]];
  for (const [method, op] of methods) {
    const lambda = new Function(`return (o, me) => o.company.${method}(me.companies)`)() as Lambda;
    assert.throws(() => record(lambda), new RegExp(`^DefinitionError: ZN-M174: condition on company: \\$ctx companies is a list of ids, so "${op}" cannot compare company with it\\n {2}fix: compare it with in or not_in`), method);
  }
  for (const method of ["in", "notIn"]) {
    const lambda = new Function(`return (o, me) => o.company.${method}([1, me.companies])`)() as Lambda;
    assert.throws(() => record(lambda), /^DefinitionError: ZN-M174: condition on company: \$ctx companies is a list of ids, so it cannot be an item of the list compared with company/, method);
  }
  // The filter AST's own check, under every builder (`cond` too).
  assert.throws(() => checkCondition("company", "=", { $ctx: "companies" }), /^DefinitionError: ZN-M174: /);
  assert.deepEqual(checkCondition("company", "in", { $ctx: "companies" }), { $ctx: "companies" });
});

test("a whole number past 2^53 is written as its decimal text, which the engine reads as the number", () => {
  assert.deepEqual(record((o) => o.count.gt(9007199254740993n)), ["count", ">", "9007199254740993"]);
  assert.deepEqual(record((o) => o.count.in([7n, -9223372036854775808n])), ["count", "in", [7, "-9223372036854775808"]]);
  // An id given as text stays text: the engine takes its canonical form and refuses any other (ZN-F204).
  assert.deepEqual(record((o) => o.customer.is("42")), ["customer", "=", "42"]);
});
