// Recording interprets the parse (`interpret.ts`): the rule each form records, asserted exactly, so the
// interpreter is held to what JavaScript would have built had the lambda run on the recording.

import assert from "node:assert/strict";
import { test } from "node:test";

import { recordCondition, today } from "../src/condition.ts";
import type { FilterJson } from "../src/filter.ts";
import { type ManifestFormulaJson, recordFormula } from "../src/formula.ts";
import { recordPaths } from "../src/paths.ts";

// The record is typed `any` on purpose: the forms here are about the source, not the typed API.
type O = any;
type Lambda = (o: O, me: O) => unknown;

const record = (lambda: Lambda): FilterJson => recordCondition("t", lambda, undefined);
const formula = (lambda: (o: O) => unknown): ManifestFormulaJson => recordFormula("t", lambda, undefined);
const uses = (lambda: (o: O) => unknown): string[] => recordPaths("t", lambda, undefined);
/** A lambda compiled from `source`, for forms the test file itself cannot spell. */
const compiled = (source: string): Lambda => new Function(`return ${source};`)() as Lambda;

test("numbers as JavaScript reads them: hex, separators, exponents, bigints beyond 2^53 and negative", () => {
  assert.deepEqual(record((o) => o.n.in([0x10, 1_000, 1e3, 2.5e-1, -7])), ["n", "in", [16, 1000, 1000, 0.25, -7]]);
  assert.deepEqual(record((o) => o.n.is(9007199254740991)), ["n", "=", 9007199254740991]);
  // A bigint beyond 2^53 is kept exact, as text; a small one is a number.
  assert.deepEqual(record((o) => o.big.is(9007199254740993n)), ["big", "=", "9007199254740993"]);
  assert.deepEqual(record((o) => o.big.is(-9007199254740993n)), ["big", "=", "-9007199254740993"]);
  assert.deepEqual(record((o) => o.big.is(-5n)), ["big", "=", -5]);
});

test("a number JavaScript would round or overflow is refused, never truncated (ZN-M092)", () => {
  assert.throws(() => record(compiled("(o) => o.n.is(1e400)")), /ZN-M092.*the number 1e400, which is not finite/s);
  assert.throws(() => record(compiled("(o) => o.n.is(9007199254740993)")), /ZN-M092.*beyond 2\^53.*9007199254740993n/s);
  assert.throws(() => formula(compiled("(o) => o.q.times(12345678901234567890)") as (o: O) => unknown), /ZN-M092.*beyond 2\^53/s);
});

test("strings are cooked: escapes resolved as JavaScript resolves them", () => {
  assert.deepEqual(record((o) => o.s.is("ab\t\x41\u{1F600}")), ["s", "=", "ab\tA\u{1F600}"]);
  assert.deepEqual(record((o) => o.s.is('it\'s')), ["s", "=", "it's"]);
});

test("an anonymous function, a named one and a method all record the same", () => {
  const expected = ["state", "=", "a"];
  assert.deepEqual(record(function (o: O) { return o.state.is("a"); }), expected);
  assert.deepEqual(record(function named(o: O) { return o.state.is("a"); }), expected);
  // oxlint-disable-next-line typescript/unbound-method -- the recorder reads the source, never calls with this
  assert.deepEqual(record({ where(o: O) { return o.state.is("a"); } }.where), expected);
});

test("any inside any and sum inside sum record nested paths", () => {
  assert.deepEqual(record((o) => o.lines.any((l: O) => l.tags.any((t: O) => t.name.is("x")))), ["lines.tags.name", "=", "x"]);
  assert.deepEqual(formula((o) => o.lines.sum((l: O) => l.parts.sum((p: O) => p.cost))), { op: "sum", path: "lines", of: { op: "sum", path: "parts", of: { field: "cost" } } });
});

test("consts and ?. in a formula and in a uses list", () => {
  assert.deepEqual(
    formula((o) => {
      const q = o?.quantity;
      const r = "0.5";
      return q.times(r).plus(o.extra);
    }),
    { op: "add", args: [{ op: "mul", args: [{ field: "quantity" }, { value: "0.5" }] }, { field: "extra" }] },
  );
  assert.deepEqual(
    uses((o) => {
      const c = o?.customer;
      return [c.blocked, o.total, c.blocked];
    }),
    ["customer.blocked", "total"],
  );
});

test("today() inside a list is the SDK's date", () => {
  assert.deepEqual(record((o) => o.d.in([today(), today().minus(1, "days")])), ["d", "in", [{ $date: "today" }, { $date: "today-1d" }]]);
});

test("a nested lambda sees me and the outer values, never an outer path or condition", () => {
  assert.deepEqual(record((o, me) => o.lines.any((l: O) => l.owner.is(me.user))), ["lines.owner", "=", { $ctx: "user" }]);
  assert.deepEqual(
    record((o) => {
      const s = "a";
      return o.lines.any((l: O) => l.state.is(s));
    }),
    ["lines.state", "=", "a"],
  );
  assert.deepEqual(
    record((o, me) => {
      const u = me.user;
      return o.lines.any((l: O) => l.owner.is(u).or(l.owner.in(me.companies)));
    }),
    { or: [["lines.owner", "=", { $ctx: "user" }], ["lines.owner", "in", { $ctx: "companies" }]] },
  );
  assert.deepEqual(
    formula((o) => {
      const r = 2;
      return o.lines.sum((l: O) => l.amount.times(r));
    }),
    { op: "sum", path: "lines", of: { op: "mul", args: [{ field: "amount" }, { value: "2" }] } },
  );
  assert.throws(() => record((o) => o.lines.any((l: O) => l.x.is(o.y))), /ZN-M092.*the name o/s);
  assert.throws(
    () =>
      record((o) => {
        const c = o.state.is("a");
        return o.lines.any(() => c);
      }),
    /ZN-M092.*the name c/s,
  );
  assert.throws(
    () =>
      record((o) => {
        const p = o.customer;
        return o.lines.any((l: O) => l.x.is(p));
      }),
    /ZN-M092.*the name p/s,
  );
});
