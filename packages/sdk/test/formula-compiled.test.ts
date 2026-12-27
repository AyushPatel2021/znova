// Formulas compiled once (`records.ts` `compileFormula`): one closure per formula, reused across rows and
// batches, values kept parsed between nodes and formatted once. Checked against the shared vectors
// (spec/vectors/formula.json), against the pre-compiling text evaluator over an oracle copy of the old text
// library (`fixtures/decimal-text-oracle.ts`), and against the
// rules of decisions 2.1 and 4 ("Module authoring"): null operands and zero divisors give no value, cuts
// round by the node's mode, nothing is capped.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import * as decimal from "../src/decimal.ts";
import type { Rounding } from "../src/decimal.ts";
import type { FormulaJson } from "../src/formula.ts";
import type { Batch, Nested } from "../src/logic-types.ts";
import * as records from "../src/records.ts";
import * as oracle from "./fixtures/decimal-text-oracle.ts";
import { SPEC } from "./helpers.ts";

type Text = string | null;

interface OpCase {
  readonly op: "add" | "sub" | "mul" | "div" | "round" | "sum";
  readonly args: readonly Text[];
  readonly scale?: number;
  readonly mode?: Rounding;
  readonly expect: Text;
}

interface Related {
  readonly row: Readonly<Record<string, Text>>;
  readonly related?: Readonly<Record<string, Text>>;
  readonly children?: Readonly<Record<string, readonly Related[]>>;
}

interface FormulaCase extends Related {
  readonly formula: FormulaJson;
  readonly field: { readonly kind: string; readonly precision?: number; readonly scale?: number };
  readonly expect: Text;
}

const vectors = JSON.parse(readFileSync(join(SPEC, "vectors/formula.json"), "utf8")) as { ops: readonly OpCase[]; formulas: readonly FormulaCase[] };
const where = (c: unknown): string => JSON.stringify(c, (_, v: unknown) => (typeof v === "bigint" ? `${v}n` : v)).slice(0, 300);
const MODES: readonly Rounding[] = ["half_up", "half_even", "down", "up", "floor", "ceiling"];

/** The formula an op vector exercises, over fields `a` and `b` (a sum: `items.v`). */
function opFormula(c: OpCase): FormulaJson {
  const [a, b] = [{ field: "a" }, { field: "b" }] as const;
  const cut = c.mode === undefined || c.mode === "half_up" ? {} : { mode: c.mode };
  switch (c.op) {
    case "add":
    case "sub":
      return { op: c.op, args: [a, b] };
    case "mul":
      return c.scale === undefined ? { op: "mul", args: [a, b] } : { op: "mul", args: [a, b], scale: c.scale, ...cut };
    case "div":
      return { op: "div", args: [a, b], scale: c.scale ?? -1, ...cut };
    case "round":
      return { op: "round", args: [a], scale: c.scale ?? -1, ...cut };
    case "sum":
      return { op: "sum", path: "items", of: { field: "v" } };
  }
}

/** Op vectors grouped by the formula they run, so each group shares one compiled closure. */
function groups(): Map<string, { ast: FormulaJson; cases: OpCase[] }> {
  const out = new Map<string, { ast: FormulaJson; cases: OpCase[] }>();
  for (const c of vectors.ops) {
    const ast = opFormula(c);
    const key = JSON.stringify(ast);
    const group = out.get(key) ?? { ast, cases: [] };
    group.cases.push(c);
    out.set(key, group);
  }
  return out;
}

const text = (v: readonly Text[]): Text[] => [...v];

/** A batch of the group's rows as the glue hands it to `records.formula`. */
function opBatch(cases: readonly OpCase[], sum: boolean): Batch {
  const id = (n: number): BigInt64Array => BigInt64Array.from({ length: n }, (_, i) => BigInt(i + 1));
  if (!sum) return { length: cases.length, cols: { id: id(cases.length), a: text(cases.map((c) => c.args[0] ?? null)), b: text(cases.map((c) => c.args[1] ?? null)) }, valid: {} };
  const values = cases.flatMap((c) => c.args);
  const offsets = new Uint32Array(cases.length + 1);
  cases.forEach((c, i) => {
    offsets[i + 1] = (offsets[i] ?? 0) + c.args.length;
  });
  const items: Nested = { length: values.length, offsets, cols: { id: id(values.length), v: text(values) }, valid: {} };
  return { length: cases.length, cols: { id: id(cases.length), items }, valid: {} };
}

test("every op vector through the Parsed functions, one parse per operand and one format", () => {
  const p = decimal.parseDecimal;
  for (const c of vectors.ops) {
    if (c.op !== "sum" && c.args.includes(null)) continue;
    const [a = "", b = ""] = c.args as readonly string[];
    const mode = c.mode ?? "half_up";
    let got: decimal.Parsed | null;
    switch (c.op) {
      case "add":
        got = decimal.addParsed(p(a), p(b));
        break;
      case "sub":
        got = decimal.subParsed(p(a), p(b));
        break;
      case "mul": {
        const [x, y] = [p(a), p(b)];
        got = decimal.mulParsed(x, y, c.scale ?? x.scale + y.scale, mode);
        break;
      }
      case "round":
        got = decimal.roundParsed(p(a), c.scale ?? -1, mode);
        break;
      case "sum":
        got = decimal.sumParsed(c.args.filter((v): v is string => v !== null).map((v) => p(v)));
        break;
      case "div":
        got = c.expect === null ? null : decimal.divParsed(p(a), p(b), c.scale ?? -1, mode);
        break;
    }
    assert.equal(got === null ? null : decimal.formatDecimal(got), c.expect, where(c));
  }
});

test("one compiled closure per formula gives every op vector, row after row", () => {
  let rows = 0;
  for (const { ast, cases } of groups().values()) {
    const run = records.compileFormula(ast, decimal);
    for (const c of cases) {
      const row = c.op === "sum" ? { items: c.args.map((v) => ({ v })) } : { a: c.args[0], b: c.args[1] };
      assert.equal(run(row), c.expect, where(c));
      rows += 1;
    }
    // The same closure again, backwards: nothing a row leaves behind changes the next.
    for (const c of [...cases].reverse()) {
      const row = c.op === "sum" ? { items: c.args.map((v) => ({ v })) } : { a: c.args[0], b: c.args[1] };
      assert.equal(run(row), c.expect, where(c));
    }
  }
  assert.equal(rows, vectors.ops.length);
});

test("records.formula gives every op vector as one batch per formula, a missing value as a null entry", () => {
  for (const { ast, cases } of groups().values()) {
    const sum = "op" in ast && ast.op === "sum";
    const shape = sum ? { items: { k: "children", s: { v: { k: "decimal" } } } } : { a: { k: "decimal" }, b: { k: "decimal" } };
    const out = records.formula(ast, "x", { k: "decimal" }, shape as records.Shape, opBatch(cases, sum), decimal);
    assert.deepEqual(out, { cols: { x: cases.map((c) => c.expect) } }, where(ast));
  }
});

/** A record of a vector as logic sees it: own fields, ref paths as nested records, relations as lists. */
function logicRecord(rec: Related): Record<string, unknown> {
  const out: Record<string, unknown> = { ...rec.row };
  for (const [path, value] of Object.entries(rec.related ?? {})) {
    const steps = path.split(".");
    let at = out;
    for (const step of steps.slice(0, -1)) at = (at[step] ??= {}) as Record<string, unknown>;
    at[steps[steps.length - 1] ?? ""] = value;
  }
  for (const [relation, items] of Object.entries(rec.children ?? {})) out[relation] = items.map(logicRecord);
  return out;
}

test("every formula vector compiles once and gives the same result on every run", () => {
  for (const c of vectors.formulas) {
    const run = records.compileFormula(c.formula, decimal);
    const row = logicRecord(c);
    const first = run(row);
    assert.equal(run(row), first, where(c));
    if (c.expect !== "overflow") assert.equal(first, c.expect, where(c));
    else assert.ok(first !== null && decimal.isDecimal(first), where(c));
  }
});

// ── Against the text library, operation by operation ──

/**
 * The evaluator before compiling (`records.ts` `evaluate` as it was), line for line: every operand and
 * every intermediate as text, the operations from the pre-compiling text library kept as an oracle
 * (`fixtures/decimal-text-oracle.ts`), so it shares no code with what it checks. A zero divisor is the
 * old pattern on the text, an exact product's scale the decimals the two texts write.
 */
function byText(ast: FormulaJson, row: Record<string, unknown>): Text {
  const read = (from: Record<string, unknown>, path: string): unknown => {
    let at: unknown = from;
    for (const step of path.split(".")) {
      if (at === null || at === undefined) return null;
      at = (at as Record<string, unknown>)[step];
    }
    return at;
  };
  const decimalOf = (v: unknown): Text => {
    if (v === null || v === undefined) return null;
    if (typeof v === "string") return v;
    if (typeof v === "bigint") return v.toString();
    throw new TypeError(`a formula operand is ${typeof v}, not a number`);
  };
  const scaleOf = (t: string): number => {
    const dot = t.indexOf(".");
    return dot < 0 ? 0 : t.length - dot - 1;
  };
  // The text evaluator predates the cut to the currency: these formulas cut to digits only.
  const digits = (scale: number | "currency"): number => {
    if (typeof scale !== "number") throw new TypeError("a cut to the currency is not in the text evaluator");
    return scale;
  };
  if ("field" in ast) return decimalOf(read(row, ast.field));
  if ("value" in ast) return ast.value;
  if (ast.op === "sum") {
    const items = read(row, ast.path);
    if (!Array.isArray(items)) throw new TypeError(`${ast.path} is not a list of records`);
    const present: string[] = [];
    for (const item of items as Record<string, unknown>[]) {
      const v = byText(ast.of, item);
      if (v !== null) present.push(v);
    }
    return oracle.sum(present);
  }
  if (ast.op === "round") {
    const v = byText(ast.args[0], row);
    return v === null ? null : oracle.round(v, digits(ast.scale), ast.mode ?? "half_up");
  }
  const a = byText(ast.args[0], row);
  const b = byText(ast.args[1], row);
  if (a === null || b === null) return null;
  switch (ast.op) {
    case "add":
      return oracle.add(a, b);
    case "sub":
      return oracle.sub(a, b);
    case "mul":
      return "scale" in ast ? oracle.mul(a, b, digits(ast.scale), ast.mode ?? "half_up") : oracle.mul(a, b, scaleOf(a) + scaleOf(b));
    default:
      return /^-?0(?:\.0*)?$/.test(b) ? null : oracle.div(a, b, digits(ast.scale), ast.mode ?? "half_up");
  }
}

/** A seeded generator (splitmix32), so a failure names its seed and repeats. */
function random(seed: number): (n: number) => number {
  let state = seed >>> 0;
  return (n) => {
    state = (state + 0x9e3779b9) >>> 0;
    let z = state;
    z = Math.imul(z ^ (z >>> 16), 0x85ebca6b) >>> 0;
    z = Math.imul(z ^ (z >>> 13), 0xc2b2ae35) >>> 0;
    return ((z ^ (z >>> 16)) >>> 0) % n;
  };
}

test("compiled formulas equal the pre-compiling text evaluator, on long digit strings, deep trees and malformed text", () => {
  const ZEROS = ["0", "-0", "0.000", "-0.0", "0.", "-0."] as const;
  const MALFORMED = ["1.", "x", "01", "0.", "-", "1.5.0", "+1", " 1", "1e3", ".5", ""] as const;
  const next = random(2026_12_16);
  const digits = (n: number): string => {
    let out = String(1 + next(9));
    for (let i = 1; i < n; i += 1) out += String(next(10));
    return out;
  };
  const value = (): Text => {
    const pick = next(12);
    if (pick === 0) return null;
    // Zeros, including the texts only the old zero pattern calls zero ("0.", "-0.").
    if (pick === 1) return ZEROS[next(ZEROS.length)] ?? "0";
    // Malformed text, so the error paths (which fault is reported first) are compared too; never a
    // JS number, which no batch column holds (decisions 2.1 "Values in logic").
    if (pick === 2 && next(3) === 0) return MALFORMED[next(MALFORMED.length)] ?? "x";
    const whole = pick < 4 ? "0" : digits(1 + next(pick < 8 ? 6 : 120));
    const fraction = next(3) === 0 ? "" : `.${Array.from({ length: 1 + next(pick < 8 ? 4 : 90) }, () => String(next(10))).join("")}`;
    return `${next(3) === 0 ? "-" : ""}${whole}${fraction}`;
  };
  const fields = ["a", "b", "c", "ref.d"];
  const tree = (depth: number): FormulaJson => {
    if (depth === 0 || next(4) === 0) return next(5) === 0 ? { value: value() ?? "1" } : { field: fields[next(fields.length)] ?? "a" };
    const mode = next(2) === 0 ? {} : { mode: MODES[1 + next(5)] ?? "down" };
    const [x, y] = [tree(depth - 1), tree(depth - 1)];
    switch (next(7)) {
      case 0:
        return { op: "add", args: [x, y] };
      case 1:
        return { op: "sub", args: [x, y] };
      case 2:
        return { op: "mul", args: [x, y] };
      case 3:
        return { op: "mul", args: [x, y], scale: next(40), ...mode };
      case 4:
        return { op: "div", args: [x, y], scale: next(40), ...mode };
      case 5:
        return { op: "round", args: [x], scale: next(255), ...mode };
      default:
        return { op: "sum", path: "lines", of: x };
    }
  };
  const record = (): Record<string, unknown> => ({ a: value(), b: value(), c: next(4) === 0 ? BigInt(next(1000)) - 500n : value(), ref: next(6) === 0 ? null : { d: value() }, lines: [] });
  let compared = 0;
  let refused = 0;
  for (let f = 0; f < 300; f += 1) {
    const ast = tree(1 + next(5));
    const run = records.compileFormula(ast, decimal);
    for (let r = 0; r < 6; r += 1) {
      const row = { ...record(), lines: Array.from({ length: next(4) }, record) };
      let expected: Text | Error;
      try {
        expected = byText(ast, row);
      } catch (e) {
        expected = e as Error;
      }
      if (expected instanceof Error) {
        // The same fault reported first: the same error class and message.
        const { message, constructor } = expected;
        assert.throws(() => run(row), (e: unknown) => e instanceof Error && e.constructor === constructor && e.message === message, where({ ast, row }));
        refused += 1;
      } else {
        assert.equal(run(row), expected, where({ ast, row }));
        compared += 1;
      }
    }
  }
  assert.ok(compared > 1000, `${compared}`);
  assert.ok(refused > 50, `${refused}`);
});

// ── The rules ──

test("a batch without rows compiles nothing and reads nothing", () => {
  const untouchable = new Proxy({}, {
    get() {
      throw new Error("read during an empty batch");
    },
    has() {
      throw new Error("read during an empty batch");
    },
  });
  const empty: Batch = { length: 0, cols: { id: new BigInt64Array(0) }, valid: {} };
  const out = records.formula(untouchable as FormulaJson, "x", { k: "decimal" }, untouchable as records.Shape, empty, untouchable as records.Decimal);
  assert.deepEqual(out, { cols: { x: [] } });
  // The same arguments with one row do reach them, so the empty case proves something.
  const one: Batch = { length: 1, cols: { id: BigInt64Array.from([1n]) }, valid: {} };
  assert.throws(() => records.formula(untouchable as FormulaJson, "x", { k: "decimal" }, {}, one, untouchable as records.Decimal), /read during an empty batch/);
});

test("a formula is compiled once for every batch that runs it", () => {
  let literals = 0;
  const counting: records.Decimal = {
    ...decimal,
    isDecimal: (t: string): boolean => {
      literals += 1;
      return decimal.isDecimal(t);
    },
  };
  const ast: FormulaJson = { op: "mul", args: [{ field: "a" }, { value: "1.5" }], scale: 1 };
  const shape = { a: { k: "decimal" } } as const;
  const batch = (values: Text[]): Batch => ({ length: values.length, cols: { id: BigInt64Array.from(values.map((_, i) => BigInt(i + 1))), a: values }, valid: {} });
  assert.deepEqual(records.formula(ast, "x", { k: "decimal" }, shape, batch(["2", null, "0.3"]), counting), { cols: { x: ["3.0", null, "0.5"] } });
  assert.deepEqual(records.formula(ast, "x", { k: "decimal" }, shape, batch(["-1"]), counting), { cols: { x: ["-1.5"] } });
  assert.equal(literals, 1);
});

test("a missing operand or a zero divisor gives no value; text no operation takes is never checked", () => {
  const ev = (ast: FormulaJson, row: Record<string, unknown>): Text => records.evaluate(ast, row, decimal);
  const div = (b: FormulaJson): FormulaJson => ({ op: "div", args: [{ field: "a" }, b], scale: 2 });
  for (const zero of ["0", "-0", "0.00", "-0.000"]) {
    assert.equal(ev(div({ field: "b" }), { a: "1", b: zero }), null, zero);
    assert.equal(ev(div({ value: zero }), { a: "1" }), null, zero);
  }
  assert.equal(ev(div({ field: "b" }), { a: "1", b: 0n }), null);
  // A zero computed by an operation, kept parsed, is a zero divisor too.
  assert.equal(ev(div({ op: "sub", args: [{ field: "b" }, { field: "b" }] }), { a: "1", b: "2.50" }), null);
  assert.equal(ev(div({ op: "sum", path: "lines", of: { field: "v" } }), { a: "1", lines: [] }), null);
  // A null operand ends the operation before its other operand's text is parsed.
  assert.equal(ev({ op: "add", args: [{ field: "a" }, { field: "b" }] }, { a: null, b: "not a number" }), null);
  assert.equal(ev({ op: "mul", args: [{ field: "a" }, { value: "x" }], scale: 2 }, { a: null }), null);
  assert.equal(ev({ op: "add", args: [{ field: "a" }, { field: "b" }] }, { a: "1", b: undefined }), null);
  // Text an operation takes is checked: a malformed operand or literal throws, as the library does.
  assert.throws(() => ev({ op: "add", args: [{ field: "a" }, { field: "b" }] }, { a: "1", b: "1." }), /"1\." is not a decimal string/);
  assert.throws(() => ev({ op: "add", args: [{ field: "a" }, { value: "x" }] }, { a: "1" }), /"x" is not a decimal string/);
  assert.throws(() => ev({ op: "add", args: [{ field: "a" }, { value: 5 as unknown as string }] }, { a: "1" }), /5 is not a decimal string/);
  // A divisor literal that is not text tests as its text: a number 0 is a zero divisor, any other throws.
  assert.equal(ev(div({ value: 0 as unknown as string }), { a: "1" }), null);
  assert.throws(() => ev(div({ value: 5 as unknown as string }), { a: "1" }), /5 is not a decimal string/);
  assert.throws(() => ev({ op: "add", args: [{ field: "a" }, { field: "b" }] }, { a: "1", b: 2 }), /a formula operand is number, not a number/);
  assert.throws(() => ev({ op: "sum", path: "lines", of: { field: "v" } }, { lines: "1" }), /lines is not a list of records/);
  // A field or literal alone is its text as read; an int is its digits.
  assert.equal(ev({ field: "a" }, { a: "-0.00" }), "-0.00");
  assert.equal(ev({ value: "-0" }, {}), "-0");
  assert.equal(ev({ field: "a" }, { a: -42n }), "-42");
  assert.equal(ev({ field: "a" }, { a: null }), null);
  assert.equal(ev({ field: "ref.a" }, { ref: null }), null);
});

test("cuts round by the node's mode at the scale boundaries, exact operations keep every decimal", () => {
  const ev = (ast: FormulaJson, row: Record<string, unknown>): Text => records.evaluate(ast, row, decimal);
  const table: readonly [string, readonly string[]][] = [
    ["2.5", ["3", "2", "2", "3", "2", "3"]],
    ["-2.5", ["-3", "-2", "-2", "-3", "-3", "-2"]],
    ["-0.4", ["0", "0", "0", "-1", "-1", "0"]],
  ];
  for (const [value, expected] of table) {
    MODES.forEach((mode, i) => {
      const cut = mode === "half_up" ? {} : { mode };
      assert.equal(ev({ op: "round", args: [{ field: "a" }], scale: 0, ...cut }, { a: value }), expected[i], `${value} ${mode}`);
      // The same tie reached through an intermediate kept parsed.
      assert.equal(ev({ op: "round", args: [{ op: "mul", args: [{ field: "a" }, { value: "1.000" }] }], scale: 0, ...cut }, { a: value }), expected[i], `${value} ${mode}`);
    });
  }
  const half = `0.${"0".repeat(254)}5`;
  assert.equal(ev({ op: "round", args: [{ field: "a" }], scale: 255 }, { a: half }), half.padEnd(257, "0"));
  assert.equal(ev({ op: "round", args: [{ field: "a" }], scale: 254 }, { a: half }), `0.${"0".repeat(253)}1`);
  assert.equal(ev({ op: "round", args: [{ field: "a" }], scale: 254, mode: "half_even" }, { a: half }), `0.${"0".repeat(254)}`);
  assert.equal(ev({ op: "div", args: [{ value: "2" }, { value: "3" }], scale: 255, mode: "down" }, {}), `0.${"6".repeat(255)}`);
  assert.equal(ev({ op: "div", args: [{ value: "2" }, { value: "3" }], scale: 0, mode: "ceiling" }, {}), "1");
  // An exact product's scale is the sum of its operands', up to the 16383 decimals any result may have.
  const wide = `1.${"1".repeat(8000)}`;
  const product = ev({ op: "mul", args: [{ field: "a" }, { field: "a" }] }, { a: wide });
  assert.equal(product?.split(".")[1]?.length, 16_000);
  assert.equal(product, decimal.mul(wide, wide, 16_000));
  assert.equal(ev({ op: "round", args: [{ op: "mul", args: [{ field: "a" }, { field: "a" }] }], scale: 2 }, { a: wide }), "1.23");
  assert.throws(() => ev({ op: "mul", args: [{ op: "mul", args: [{ field: "a" }, { field: "a" }] }, { field: "a" }] }, { a: wide }), /scale must be a whole number from 0 to 16383/);
});
