// The node:test and node:assert/strict stand-ins `zn test` runs in the engine (src/test-engine.ts),
// checked here in Node.js against what the real modules do.

import assert from "node:assert/strict";
import { test } from "node:test";

import { AssertionError, createAssert, createHarness, deepEqual, show } from "../src/test-engine.ts";

test("show renders values shortly and deterministically", () => {
  assert.equal(show(1n), "1n");
  assert.equal(show("a"), '"a"');
  assert.equal(show(function named() {}), "[Function named]");
  assert.equal(show(() => 1), "[Function (anonymous)]");
  assert.equal(show(Symbol("s")), "Symbol(s)");
  assert.equal(show(null), "null");
  assert.equal(show(undefined), "undefined");
  assert.equal(show(new Uint8Array([1, 2])), "Uint8Array(2) [1, 2]");
  assert.equal(show([1, [2]]), "[1, [2]]");
  assert.equal(show(new Map([["k", 1]])), 'Map(1) {"k" => 1}');
  assert.equal(show(new Set([1])), "Set(1) {1}");
  assert.equal(show(new TypeError("bad")), "TypeError: bad");
  assert.equal(show({ a: 1, b: { c: "x" } }), '{a: 1, b: {c: "x"}}');
  assert.equal(show([[[[[[1]]]]]]), "[[[[[[Array]]]]]]");
  assert.equal(show({ a: { b: { c: { d: { e: { f: 1 } } } } } }), "{a: {b: {c: {d: {e: [Object]}}}}}");
});

test("deepEqual agrees with deepStrictEqual on the values logic uses", () => {
  const cases: [unknown, unknown][] = [
    [1, 1],
    [NaN, NaN],
    [0, -0],
    [1, "1"],
    [null, {}],
    [{ a: [1, 2] }, { a: [1, 2] }],
    [{ a: 1 }, { a: 1, b: 2 }],
    [{ a: 1, c: 2 }, { a: 1, b: 2 }],
    [{ a: 1 }, { a: 2 }],
    [[1], { 0: 1 }],
    [new Uint8Array([1, 2]), new Uint8Array([1, 2])],
    [new Uint8Array([1, 2]), new Uint8Array([1, 3])],
    [new Uint8Array([1]), new Uint8Array([1, 2])],
    [new Map([["a", 1]]), new Map([["a", 1]])],
    [new Map([["a", 1]]), new Map([["a", 2]])],
    [new Map([["a", 1]]), new Map([["b", 1]])],
    [new Map([["a", 1]]), new Map()],
    [new Set([1, 2]), new Set([2, 1])],
    [new Set([1]), new Set([2])],
    [new Set([1]), new Set()],
    [new Error("a"), new Error("a")],
    [new Error("a"), new Error("b")],
    [10n, 10n],
  ];
  for (const [a, b] of cases) {
    let expected = true;
    try {
      assert.deepEqual(a, b);
    } catch {
      expected = false;
    }
    assert.equal(deepEqual(a, b), expected, `${show(a)} vs ${show(b)}`);
  }
  const loop: Record<string, unknown> = {};
  loop["self"] = loop;
  const other: Record<string, unknown> = {};
  other["self"] = other;
  assert.equal(deepEqual(loop, other), true, "cycles end");
});

test("the assertions pass and fail like node:assert/strict", () => {
  const a = createAssert();
  a(true);
  a.ok(1);
  a.equal(1, 1);
  a.strictEqual(NaN, NaN);
  a.notEqual(1, 2);
  a.deepEqual({ a: 1 }, { a: 1 });
  a.deepStrictEqual([1], [1]);
  a.notDeepEqual({ a: 1 }, { a: 2 });
  a.match("abc", /b/);
  a.doesNotMatch("abc", /z/);
  a.doesNotThrow(() => 1);
  a.throws(() => {
    throw new TypeError("bad input");
  });
  a.throws(() => {
    throw new TypeError("bad input");
  }, TypeError);
  a.throws(() => {
    throw new TypeError("bad input");
  }, /bad/);
  a.throws(() => {
    throw new TypeError("bad input");
  }, { name: "TypeError", message: /input/ });
  a.throws(() => {
    throw new TypeError("bad input");
  }, (e: unknown) => e instanceof TypeError);
  a.throws(() => {
    throw "text";
  }, /text/);
  assert.equal(a.strict, a);
  assert.equal(a.AssertionError, AssertionError);

  const fails: [() => void, RegExp][] = [
    [() => a(false), /falsy value: false/],
    [() => a.ok(0, "custom"), /^custom$/],
    [() => a.equal(1, 2), /strictly equal:\n {2}actual: {3}1\n {2}expected: 2/],
    [() => a.notEqual(1, 1), /strictly unequal/],
    [() => a.deepEqual({ a: 1 }, { a: 2 }), /strictly deep-equal/],
    [() => a.notDeepEqual([1], [1]), /not to be strictly deep-equal/],
    [() => a.match("abc", /z/), /did not match/],
    [() => a.doesNotMatch("abc", /b/), /expected not to match/],
    [() => a.doesNotThrow(() => { throw new Error("x"); }), /unwanted exception: Error: x/],
    [() => a.throws(() => 1), /Missing expected exception/],
    [() => a.throws(() => 1, "said"), /^said$/],
    [() => a.throws(() => { throw new Error("x"); }, RangeError), /does not match/],
    [() => a.throws(() => { throw new Error("x"); }, /y/), /does not match/],
    [() => a.throws(() => { throw new Error("x"); }, { message: "y" }), /does not match/],
    [() => a.throws(() => { throw "x"; }, { message: "x" }), /does not match/],
    [() => a.throws(() => { throw new Error("x"); }, () => false), /does not match/],
    [() => a.fail(), /^Failed$/],
    [() => a.fail("stop"), /^stop$/],
  ];
  for (const [fn, message] of fails) {
    assert.throws(fn, (e: unknown) => e instanceof AssertionError && e.name === "AssertionError" && message.test(e.message));
  }
  const own = new RangeError("mine");
  assert.throws(() => a.equal(1, 2, own), (e: unknown) => e === own);
});

test("the harness registers, names, skips and runs cases", () => {
  const h = createHarness();
  const listed = h.load([
    [
      "logic/a.test.ts",
      ({ nodeTest: { test: t, describe, it } }) => {
        t("passes", () => undefined);
        t("fails", () => {
          throw new AssertionError("no");
        });
        t("throws a value", () => {
          throw 7;
        });
        t("returns a promise", () => Promise.resolve());
        t("skipped", { skip: true }, () => undefined);
        t("todo", { todo: "later" }, () => undefined);
        t("no body");
        t.skip("skip form", () => undefined);
        t.todo("todo form");
        t(function named() {});
        t(() => undefined);
        describe("group", () => {
          it("inner", () => undefined);
          describe("deeper", () => {
            it("innermost", (c) => {
              if (c.name !== "group > deeper > innermost") throw new Error(c.name);
            });
          });
        });
        describe.skip("skipped group", () => {
          throw new Error("never runs");
        });
      },
    ],
    [
      "logic/b.test.ts",
      () => {
        throw new Error("top level broke");
      },
    ],
  ]);
  assert.deepEqual(
    listed.map((c) => [c.file, c.name, c.skip]),
    [
      ["logic/a.test.ts", "passes", false],
      ["logic/a.test.ts", "fails", false],
      ["logic/a.test.ts", "throws a value", false],
      ["logic/a.test.ts", "returns a promise", false],
      ["logic/a.test.ts", "skipped", true],
      ["logic/a.test.ts", "todo", true],
      ["logic/a.test.ts", "no body", true],
      ["logic/a.test.ts", "skip form", true],
      ["logic/a.test.ts", "todo form", true],
      ["logic/a.test.ts", "named", false],
      ["logic/a.test.ts", "<anonymous>", false],
      ["logic/a.test.ts", "group > inner", false],
      ["logic/a.test.ts", "group > deeper > innermost", false],
      ["logic/a.test.ts", "skipped group", true],
      ["logic/b.test.ts", "<file>", false],
    ],
  );
  const results = listed.map((_, i) => h.run(i));
  assert.deepEqual(results[0], { ok: true, skip: false });
  assert.equal(results[1]?.ok, false);
  assert.equal(results[1]?.message, "AssertionError: no");
  assert.match(results[1]?.stack ?? "", /AssertionError/);
  assert.deepEqual(results[2], { ok: false, skip: false, message: "thrown: 7" });
  assert.match(results[3]?.message ?? "", /returned a promise/);
  for (const i of [4, 5, 6, 7, 8, 13]) assert.deepEqual(results[i], { ok: true, skip: true }, String(i));
  for (const i of [9, 10, 11, 12]) assert.deepEqual(results[i], { ok: true, skip: false }, String(i));
  assert.equal(results[14]?.message, "Error: top level broke");
  assert.deepEqual(h.run(99), { ok: false, skip: false, message: "no test 99" });
});
