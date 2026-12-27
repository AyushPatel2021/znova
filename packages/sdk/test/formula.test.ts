// Formula rounding modes (decisions 4 "Module authoring"): `times`, `div` and `round` take a mode after the
// scale, recorded from the parse like every other formula form and written only when it is not the
// default, so every manifest without one keeps its bytes. Malformed forms are refused at record time
// (ZN-M047), when the sandbox's output is read back (`behaviour.ts`), and by the schema.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { readFormula } from "../src/behaviour.ts";
import { type ManifestFormulaJson, MAX_FORMULA_SCALE, recordFormula, ROUNDINGS } from "../src/formula.ts";
import { SchemaSet } from "../src/json-schema.ts";
import { readJson, SPEC } from "./helpers.ts";

interface Manifest {
  readonly models: readonly { readonly fields: { compute?: { formula?: unknown } }[] }[];
}

// The record is typed `any` on purpose: these lambdas are about the recorded form, not the typed API.
type O = any;

const formula = (lambda: (o: O) => unknown): ManifestFormulaJson => recordFormula("t", lambda, undefined);
/** A lambda compiled from `source`, for forms the test file itself cannot spell. */
const compiled = (source: string): ((o: O) => unknown) => new Function(`return ${source};`)() as (o: O) => unknown;
const qp = [{ field: "q" }, { field: "p" }] as const;

test("a mode after the scale is recorded for times, div and round", () => {
  assert.deepEqual(formula((o) => o.q.times(o.p, 2, "half_even")), { op: "mul", args: qp, scale: 2, mode: "half_even" });
  assert.deepEqual(formula((o) => o.q.div(o.p, 3, "floor")), { op: "div", args: qp, scale: 3, mode: "floor" });
  assert.deepEqual(formula((o) => o.q.round(0, "ceiling")), { op: "round", args: [{ field: "q" }], scale: 0, mode: "ceiling" });
  for (const mode of ROUNDINGS.filter((m) => m !== "half_up")) {
    assert.deepEqual(formula(compiled(`(o) => o.q.round(2, ${JSON.stringify(mode)})`)), { op: "round", args: [{ field: "q" }], scale: 2, mode }, mode);
  }
  // A const holding the mode is a literal too.
  assert.deepEqual(
    formula((o) => {
      const mode = "down";
      return o.q.times(o.p, 2, mode);
    }),
    { op: "mul", args: qp, scale: 2, mode: "down" },
  );
});

test("the default mode is never written, so manifests without one keep their bytes", () => {
  const plain = JSON.stringify({ op: "round", args: [{ op: "mul", args: qp, scale: 4 }], scale: 2 });
  assert.equal(JSON.stringify(formula((o) => o.q.times(o.p, 4).round(2))), plain);
  assert.equal(JSON.stringify(formula((o) => o.q.times(o.p, 4, "half_up").round(2, "half_up"))), plain);
  assert.equal(JSON.stringify(formula((o) => o.q.div(o.p, 2, "half_up"))), JSON.stringify({ op: "div", args: qp, scale: 2 }));
});

test("a mode where it does not apply, or an unknown one, is refused (ZN-M047)", () => {
  assert.throws(() => formula(compiled('(o) => o.q.times(o.p, undefined, "half_even")')), /ZN-M092/);
  assert.throws(() => formula(compiled('(o) => o.q.times(o.p, null, "half_even")')), /ZN-M047.*a formula scale is null/s);
  assert.throws(() => formula(compiled('(o) => o.q.round(2, "nearest")')), /ZN-M047.*a formula rounding mode is "nearest".*half_up, half_even, down, up, floor, ceiling/s);
  assert.throws(() => formula(compiled('(o) => o.q.div(o.p, 2, "HALF_UP")')), /ZN-M047.*rounding mode is "HALF_UP"/s);
  assert.throws(() => formula(compiled("(o) => o.q.round(2, 1)")), /ZN-M047.*rounding mode is 1/s);
  assert.throws(() => formula(compiled("(o) => o.q.round(2, null)")), /ZN-M047.*rounding mode is null/s);
  // A mode before the scale is a scale that is not a number.
  assert.throws(() => formula(compiled('(o) => o.q.round("half_even", 2)')), /ZN-M047.*a formula scale is "half_even"/s);
});

test("one argument more or less than a method takes is refused, never ignored", () => {
  for (const [source, method, given, takes] of [
    ['(o) => o.q.round(2, "down", 1)', "round", 3, "1 to 2"],
    ["(o) => o.q.round()", "round", 0, "1 to 2"],
    ['(o) => o.q.times(o.p, 2, "down", 1)', "times", 4, "1 to 3"],
    ["(o) => o.q.div(o.p)", "div", 1, "2 to 3"],
    ["(o) => o.q.plus(o.p, 2)", "plus", 2, "1"],
    ["(o) => o.q.minus()", "minus", 0, "1"],
  ] as const) {
    const plural = given === 1 ? "" : "s";
    assert.throws(() => formula(compiled(source)), new RegExp(`ZN-M047.*calls \\.${method}\\(\\) with ${given} argument${plural}; it takes ${takes}`, "s"), source);
  }
  // After a lambda the grammar itself takes nothing more.
  assert.throws(() => formula(compiled("(o) => o.lines.sum((l) => l.a, 2)")), /ZN-M092/);
  assert.throws(() => formula(compiled("(o) => o.lines.sum()")), /ZN-M092.*as the argument of \.sum\(\)/s);
});

test(`a formula scale is at most ${MAX_FORMULA_SCALE} (rule 18: the limit and one above)`, () => {
  assert.deepEqual(formula((o) => o.q.round(255)), { op: "round", args: [{ field: "q" }], scale: 255 });
  assert.deepEqual(formula((o) => o.q.times(o.p, 255, "up")), { op: "mul", args: qp, scale: 255, mode: "up" });
  assert.throws(() => formula((o) => o.q.round(256)), /ZN-M047.*a formula scale is 256.*from 0 to 255/s);
  assert.throws(() => formula((o) => o.q.div(o.p, 256)), /ZN-M047.*a formula scale is 256/s);
  assert.throws(() => formula((o) => o.q.times(o.p, 256, "down")), /ZN-M047.*a formula scale is 256/s);
});

test("the sandbox's formula output is read back with its mode, and a malformed one is refused", () => {
  const bad = (why: string): never => {
    throw new Error(why);
  };
  const read = (value: unknown): ManifestFormulaJson => readFormula(value, "f", bad);
  const ok: readonly ManifestFormulaJson[] = [
    { op: "mul", args: qp, scale: 2, mode: "half_even" },
    { op: "div", args: qp, scale: 255, mode: "ceiling" },
    { op: "round", args: [{ field: "q" }], scale: 0, mode: "down" },
    { op: "mul", args: qp },
  ];
  for (const value of ok) assert.deepEqual(read(value), value);
  for (const value of [
    { op: "add", args: qp, mode: "down" },
    { op: "mul", args: qp, mode: "down" },
    { op: "round", args: [{ field: "q" }], scale: 2, mode: "nearest" },
    // Written only when not the default: an explicit half_up did not come from the SDK.
    { op: "round", args: [{ field: "q" }], scale: 2, mode: "half_up" },
    { op: "round", args: [{ field: "q" }], scale: 256 },
    { op: "sum", path: "lines", of: { field: "a" }, mode: "down" },
  ]) {
    assert.throws(() => read(value), /^Error: f/, JSON.stringify(value));
  }
});

test("the schema takes a mode other than half_up only on mul with a scale, div and round, and a scale up to 255", () => {
  const schemas = new SchemaSet(SPEC);
  const sales = readJson(join(SPEC, "examples", "sales", "dist/manifest.json")) as Manifest;
  // The sales example's first formula, replaced by `formulaJson`.
  const check = (formulaJson: unknown): string[] => {
    const copy = JSON.parse(JSON.stringify(sales)) as Manifest;
    const field = copy.models.flatMap((m) => m.fields).find((f) => f.compute?.formula !== undefined);
    assert.ok(field?.compute !== undefined);
    field.compute.formula = formulaJson;
    return schemas.validate("manifest.schema.json", copy);
  };
  for (const value of [
    { op: "mul", args: qp, scale: 2, mode: "half_even" },
    { op: "div", args: qp, scale: 255, mode: "floor" },
    { op: "round", args: [{ field: "q" }], scale: 0, mode: "up" },
    { op: "mul", args: qp },
    { op: "add", args: qp },
  ]) {
    assert.deepEqual(check(value), [], JSON.stringify(value));
  }
  for (const value of [
    { op: "add", args: qp, mode: "down" },
    { op: "sub", args: qp, scale: 2 },
    { op: "mul", args: qp, mode: "down" },
    { op: "div", args: qp },
    { op: "div", args: qp, scale: 2, mode: "nearest" },
    // The default is never written: one form per formula.
    { op: "round", args: [{ field: "q" }], scale: 2, mode: "half_up" },
    { op: "round", args: [{ field: "q" }], scale: 256 },
    { op: "round", args: qp, scale: 2 },
    { op: "add", args: [{ field: "q" }] },
    { op: "sum", path: "lines", of: { field: "a" }, mode: "down" },
  ]) {
    assert.notEqual(check(value).length, 0, JSON.stringify(value));
  }
});
