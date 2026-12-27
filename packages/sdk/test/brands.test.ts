// The brand layer under the recorded-lambda grammar (ZN-M092, decisions 4 "Module authoring"): module
// code runs in the recorder's realm, so the SDK classes on the recording path are frozen, conditions and
// formula values are built only through the SDK's private factories, a recorded AST cannot be changed
// through a kept reference, and a list value is copied without running any code of the list.

import assert from "node:assert/strict";
import { test } from "node:test";

import { always, fieldCondition, never, recordCondition, today } from "../src/condition.ts";
import { DefinitionError } from "../src/errors.ts";
import type { FilterJson } from "../src/filter.ts";
import { type ManifestFormulaJson, formulaValue, recordFormula } from "../src/formula.ts";
import * as sdk from "../src/index.ts";

// The record is typed `any` on purpose: these lambdas do what the typed API forbids.
type O = any;
type Lambda = (o: O, me: unknown) => unknown;
type Class = (new (...args: unknown[]) => unknown) & { readonly prototype: Record<string, unknown> };

/** What outer code ran: every hook below adds its name, so a refusal that ran one is caught. */
const ran: string[] = [];
const mark = (name: string): void => void ran.push(name);
/** A write to something frozen throws a TypeError in strict code. */
const isTypeError = (error: unknown): boolean => error instanceof TypeError;

const record = (lambda: Lambda): FilterJson => recordCondition("t", lambda, undefined);
const formula = (lambda: (o: O) => unknown): ManifestFormulaJson => recordFormula("t", lambda, undefined);

const ConditionClass = always().constructor as Class;
const NumClass = formulaValue({ field: "quantity" }).constructor as Class;

/** Every object and array in `value` is frozen. */
function assertDeepFrozen(value: unknown, where: string): void {
  if (typeof value !== "object" || value === null) return;
  assert.ok(Object.isFrozen(value), `${where} is not frozen`);
  for (const [key, inner] of Object.entries(value)) assertDeepFrozen(inner, `${where}.${key}`);
}

// ── Frozen classes (rev40e must-fix 1) ──

test("the SDK classes on the recording path are frozen at module load", () => {
  for (const [name, target] of [
    ["Condition", ConditionClass],
    ["Condition.prototype", ConditionClass.prototype],
    ["Num", NumClass],
    ["Num.prototype", NumClass.prototype],
    ["DefinitionError", DefinitionError],
    ["DefinitionError.prototype", DefinitionError.prototype],
  ] as const) {
    assert.ok(Object.isFrozen(target), name);
  }
});

test("a patched Num.prototype.times throws and the recording never reaches it", () => {
  ran.length = 0;
  assert.throws(() => {
    NumClass.prototype["times"] = (): unknown => mark("times");
  }, isTypeError);
  assert.throws(() => Object.defineProperty(NumClass.prototype, "times", { value: () => mark("times") }), isTypeError);
  assert.deepEqual(formula((o) => o.quantity.times(o.price, 2)), { op: "mul", args: [{ field: "quantity" }, { field: "price" }], scale: 2 });
  assert.deepEqual(ran, []);
});

test("a getter on Num.prototype cannot be added, and one up the chain never runs for a field", () => {
  ran.length = 0;
  assert.throws(() => Object.defineProperty(NumClass.prototype, "disc", { get: () => mark("Num.prototype.disc") }), isTypeError);
  // `Object.prototype` is frozen in the build sandbox (`--frozen-intrinsics`), not in this test: a getter
  // there proves the formula proxy reads its own properties only and never walks the prototype chain.
  Object.defineProperty(Object.prototype, "disc", { get: () => mark("Object.prototype.disc"), configurable: true });
  try {
    assert.deepEqual(formula((o) => o.lines.disc.plus(1)), { op: "add", args: [{ field: "lines.disc" }, { value: "1" }] });
    assert.deepEqual(formula((o) => o.lines.sum((l: O) => l.disc)), { op: "sum", path: "lines", of: { field: "disc" } });
  } finally {
    delete (Object.prototype as Record<string, unknown>)["disc"];
  }
  assert.deepEqual(ran, []);
});

test("Condition.prototype.not cannot be redefined to return this, so a rule is never inverted unseen", () => {
  assert.throws(() => {
    ConditionClass.prototype["not"] = function (this: unknown): unknown {
      return this;
    };
  }, isTypeError);
  assert.throws(() => Object.defineProperty(ConditionClass.prototype, "not", { value: function (this: unknown): unknown { return this; } }), isTypeError);
  assert.throws(() => Object.setPrototypeOf(ConditionClass.prototype, { not: () => mark("not") }), isTypeError);
  assert.deepEqual(record((o) => o.state.is("done").not()), { not: ["state", "=", "done"] });
});

// ── Unforgeable brands (rev40e must-fix 2) ──

test("conditions and formula values cannot be built with new, through a subclass or Reflect", () => {
  ran.length = 0;
  const ast = ["state", "=", "x"];
  assert.throws(() => new ConditionClass(ast), /ZN-M092.*a condition was built with new/s);
  assert.throws(() => new ConditionClass(Symbol("condition"), ast), /ZN-M092/);
  assert.throws(() => Reflect.construct(ConditionClass, [Symbol("condition"), ast]), /ZN-M092/);
  assert.throws(() => new NumClass({ field: "quantity" }), /ZN-M092.*a formula value was built with new/s);
  assert.throws(() => new NumClass(Symbol("num"), { field: "quantity" }), /ZN-M092/);
  class Sub extends (ConditionClass as new (...args: unknown[]) => object) {
    constructor() {
      super(Symbol("condition"), ["state", "=", "x"]);
      mark("Sub");
    }
  }
  assert.throws(() => new Sub(), /ZN-M092/);
  assert.deepEqual(ran, []);
});

test("the package exports Condition, Num and FieldChain as types only", () => {
  const names = Object.keys(sdk);
  assert.equal(names.includes("Condition"), false);
  assert.equal(names.includes("Num"), false);
  assert.equal(names.includes("FieldChain"), false, "chains are made by f, never with new");
  assert.equal(names.includes("formulaValue"), false);
  // What module code may call is still there.
  for (const name of ["always", "never", "today", "me"]) assert.ok(names.includes(name), name);
});

test("a method of a condition or a formula value called on a forgery is refused without reading it", () => {
  ran.length = 0;
  const forged = new Proxy(Object.create(ConditionClass.prototype) as object, {
    get: () => mark("get"),
    getPrototypeOf: () => (mark("getPrototypeOf"), ConditionClass.prototype),
    has: () => (mark("has"), true),
  });
  const not = ConditionClass.prototype["not"] as (this: unknown) => unknown;
  const and = ConditionClass.prototype["and"] as (this: unknown, ...others: unknown[]) => unknown;
  assert.throws(() => not.call(forged), /ZN-M092.*not\(\) was called on something that is not a condition/s);
  assert.throws(() => and.call({ ast: ["state", "=", "x"] }, always()), /ZN-M092/);
  assert.throws(() => and.call(always(), forged), /ZN-M048.*not a condition the SDK built/s);
  const plus = NumClass.prototype["plus"] as (this: unknown, other: unknown) => unknown;
  assert.throws(() => plus.call(forged, 1), /ZN-M092.*plus\(\) was called on something that is not a formula value/s);
  assert.throws(() => plus.call(Object.create(NumClass.prototype), 1), /ZN-M092/);
  assert.deepEqual(ran, []);
});

test("a recorded AST is deep-frozen: a kept reference cannot change what was recorded", () => {
  const kept = always().and(never(), always().or(never()));
  assertDeepFrozen(kept, "condition");
  const ast = kept.ast as { and: FilterJson[] };
  assert.throws(() => ast.and.push(["state", "=", "x"]), isTypeError);
  assert.throws(() => {
    ast.and[0] = ["state", "=", "x"];
  }, isTypeError);
  assertDeepFrozen(record((o, me: O) => o.state.in(["a", "b"]).and(o.ordered_on.lt(today().minus(3, "days")), o.owner.is(me.user))), "recorded condition");
  assertDeepFrozen(formula((o) => o.lines.sum((l: O) => l.quantity.times(l.price, 2)).round(2)), "recorded formula");
  assertDeepFrozen(formulaValue({ field: "quantity" }).plus("0.5"), "formula value");
});

// ── Values (rev40e must-fix 3) ──
// Recording interprets the parse, so no value of module code reaches a field method: these tests call
// the field methods directly (`fieldCondition`, not part of the package) to prove the checks still hold.

test("a proxy value is refused before any of its traps runs", () => {
  ran.length = 0;
  const traps: ProxyHandler<object> = {
    get: () => mark("get"),
    has: () => (mark("has"), false),
    ownKeys: () => (mark("ownKeys"), []),
    getOwnPropertyDescriptor: () => (mark("getOwnPropertyDescriptor"), undefined),
    getPrototypeOf: () => (mark("getPrototypeOf"), Array.prototype),
  };
  const list = new Proxy(["a"], traps);
  assert.throws(() => fieldCondition("state", "in", list), /ZN-M092.*uses a proxy as a value/s);
  const inner = new Proxy({}, traps);
  assert.throws(() => fieldCondition("state", "in", ["a", inner]), /ZN-M092.*uses a proxy as a value/s);
  assert.throws(() => fieldCondition("state", "is", inner), /ZN-M092.*uses a proxy as a value/s);
  assert.deepEqual(ran, []);
});

test("a list is copied by index from its own data properties: no iterator, species, method or getter of it runs", () => {
  ran.length = 0;
  const list: unknown[] = ["a", "b"];
  Object.defineProperty(list, "constructor", { value: { [Symbol.species]: function Species() { mark("species"); } } });
  Object.defineProperty(list, Symbol.iterator, { value: () => (mark("iterator"), [][Symbol.iterator]()) });
  Object.defineProperty(list, "map", { value: () => (mark("map"), ["forged"]) });
  assert.deepEqual(fieldCondition("state", "in", list).ast, ["state", "in", ["a", "b"]]);
  assert.equal(Object.isFrozen(list), false, "the list is copied, not frozen in place");
  const getter: unknown[] = ["a", "b"];
  Object.defineProperty(getter, 1, { get: () => (mark("index getter"), "b") });
  assert.throws(() => fieldCondition("state", "in", getter), /ZN-M092.*a hole or a getter/s);
  const holey: unknown[] = ["a"];
  holey[2] = "c";
  assert.throws(() => fieldCondition("state", "in", holey), /ZN-M092.*a hole or a getter/s);
  // A list whose prototype answers an index: the hole is still a hole.
  const inherited: unknown[] = ["a"];
  inherited.length = 2;
  Object.setPrototypeOf(inherited, new Proxy([], { get: () => (mark("prototype get"), "b"), getOwnPropertyDescriptor: () => (mark("prototype descriptor"), undefined) }));
  assert.throws(() => fieldCondition("state", "in", inherited), /ZN-M092.*a hole or a getter/s);
  assert.deepEqual(ran, []);
});
