// Sequences (decisions 7.17 part 2): `.sequence({...})` records the declaration with every key filled and
// refuses at build what one declaration shows on its own (ZN-E430 to ZN-E437, as ZN-M047); the format
// grammar and keys of `@znova/sdk/testing` pass the shared vectors the engine passes
// (`spec/vectors/sequence.json`, `crates/zn-engine/tests/sequence.rs`); `sequenceOf` renders what a
// numbered record will read.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { f, type FieldChain, type FieldDef, model } from "../src/index.ts";
import { COUNTER_MAX, type FormatPart, parseFormat, periodKey, renderFormat, type ScopeValue, SCOPE_MAX, scopeKey, sequenceOf, showsPeriod, validDate, WHEN_MAX, widestOf } from "../src/testing.ts";
import { SPEC } from "./helpers.ts";

const HEAD = { label: "Invoice", help: "A bill" } as const;
const STATE = f.enum("State", { draft: "Draft", posted: "Posted" }).help("Where the invoice is");
const ISSUED = f.date("Issued").help("When it was issued").pii(false);
const CHANNEL = f.enum("Channel", { shop: "Shop", phone: "Phone" }).help("Where the invoice was raised");
const NUMBER = f.string("Number").help("Given when posted").pii(false).readonly().index().max(32);

function invoice(number: unknown): { readonly id: string; readonly def: object; readonly fields: Readonly<Record<string, FieldDef>> } {
  return model("t:invoice", { ...HEAD, fields: { number: number as FieldChain, state: STATE, issued: ISSUED, channel: CHANNEL } });
}

test("a sequence is recorded with every key filled", () => {
  const plain = invoice(NUMBER.sequence({ format: "INV-{n:5}" }));
  assert.deepEqual(plain.fields["number"]?.sequence, {
    kind: "gapless",
    format: "INV-{n:5}",
    reset: "never",
    scope: [],
    date: null,
    assign: "create",
    start: 1,
  });
  const full = invoice(
    NUMBER.sequence({ kind: "gapless", format: "INV-{yy}{month}-{n:4}", reset: "month", scope: ["channel"], date: "issued", assign: { when: { state: ["posted"] } }, start: 100 }),
  );
  assert.deepEqual(full.fields["number"]?.sequence, {
    kind: "gapless",
    format: "INV-{yy}{month}-{n:4}",
    reset: "month",
    scope: ["channel"],
    date: "issued",
    assign: { when: { state: ["posted"] } },
    start: 100,
  });
  assert.equal(full.fields["state"]?.sequence, undefined);
  const widest = invoice(NUMBER.sequence({ format: "{n}", scope: ["a", "b", "c", "d"], assign: { when: { state: ["a", "b", "c", "d", "e", "f", "g", "h"] } } }));
  assert.equal(widest.fields["number"]?.sequence?.scope.length, SCOPE_MAX);
  const when = widest.fields["number"]?.sequence?.assign;
  assert.equal(typeof when === "object" ? when.when["state"]?.length : 0, WHEN_MAX);
  const fast = invoice(NUMBER.sequence({ kind: "fast", format: "T{n}" }));
  assert.equal(fast.fields["number"]?.sequence?.kind, "fast");
  const unbounded = invoice(f.string("Number").help("Given when posted").pii(false).sequence({ format: "{n}" }));
  assert.equal(unbounded.fields["number"]?.type.kind, "string");
});

test("a sequence refuses what zn check would", () => {
  const bad = (options: unknown): (() => unknown) => () => invoice(NUMBER.sequence(options as never));
  const refused: [() => unknown, RegExp][] = [
    [bad(null), /ZN-M295: \.sequence\(\) is null, not an object of options/],
    [bad({ format: "{n}", copy: true }), /ZN-M295: \.sequence\(\) has an unknown option "copy"/],
    [bad({ format: "{n}", kind: "dense" }), /"dense" is not a sequence kind \(zn check ZN-E430\)/],
    [bad({ format: "{n}", start: 0 }), /start 0 is not a whole number from 1 \(zn check ZN-E430\)/],
    [bad({ format: "{n}", start: 1.5 }), /start 1\.5 is not a whole number from 1/],
    [bad({ format: "{n}", start: 2 ** 60 }), /is not a whole number from 1 \(zn check ZN-E430\)/],
    [bad({}), /a sequence needs a format \(zn check ZN-E431\)/],
    [bad({ format: "INV" }), /format "INV": the format has no counter[^]*ZN-E431/],
    [bad({ format: "{n:19}" }), /the counter width "19" is not a whole number from 1 to 18 \(zn check ZN-E431\)/],
    [bad({ format: "{n}", reset: "week" }), /"week" is not a reset period \(zn check ZN-E432\)/],
    [bad({ format: "{n}", reset: "year" }), /does not show the period a year reset starts again in[^]*ZN-E432/],
    [bad({ format: "{n}", scope: ["a", "b", "c", "d", "e"] }), /at most 4 fields \(zn check ZN-E433\)/],
    [bad({ format: "{n}", scope: ["state", "state"] }), /state is named twice in the scope \(zn check ZN-E433\)/],
    [bad({ format: "{n}", scope: ["State"] }), /scope entry "State" is not a field name \(zn check ZN-E433\)/],
    [bad({ format: "{n}", scope: ["state"], assign: { when: { state: ["posted"] } } }), /state picks the series and also numbers the record[^]*ZN-E433/],
    [bad({ format: "{n}", date: "Issued" }), /date "Issued" is not a field name \(zn check ZN-E434\)/],
    [bad({ format: "{n}", assign: "update" }), /assign "update" is neither "create" nor[^]*ZN-E435/],
    [bad({ format: "{n}", assign: { when: {} } }), /when names 0 fields; it names exactly one \(zn check ZN-E435\)/],
    [bad({ format: "{n}", assign: { when: { state: ["posted"], kind: ["a"] } } }), /when names 2 fields/],
    [bad({ format: "{n}", assign: { when: { State: ["posted"] } } }), /when field "State" is not a field name/],
    [bad({ format: "{n}", assign: { when: { state: [] } } }), /it lists 1 to 8 distinct values[^]*ZN-E435/],
    [bad({ format: "{n}", assign: { when: { state: ["posted", "posted"] } } }), /1 to 8 distinct values/],
    [bad({ format: "{n}", assign: { when: { state: ["a", "b", "c", "d", "e", "f", "g", "h", "i"] } } }), /1 to 8 distinct values/],
    [bad({ format: "{n}", assign: { when: { state: ["posted"] }, also: 1 } }), /ZN-M295: \.sequence\(\)\.assign has an unknown option "also"/],
    [bad({ format: "{n}", kind: "fast", assign: { when: { state: ["posted"] } } }), /a fast sequence draws while the write is rendered[^]*ZN-E435/],
    [() => invoice(f.string("Number").help("A number").pii(false).max(10).sequence({ format: "INV-{n}" })), /holds at most 10 characters and its widest number has 22 \(zn check ZN-E436\)/],
    [() => invoice(f.string("Number").help("A number").pii(false).sequence({ format: "INV-{n}" }).max(21)), /holds at most 21 characters[^]*ZN-E436/],
    [() => invoice(NUMBER.required().sequence({ format: "{n}" })), /also declares \.required\(\) \(zn check ZN-E437\)/],
    [() => invoice(NUMBER.default("x").sequence({ format: "{n}" })), /also declares \.default\(\)/],
    [() => invoice(NUMBER.pii({ sensitive: true, lookup: true }).sequence({ format: "{n}" })), /also declares \.pii\(\), sensitive, lookup/],
  ];
  for (const [define, message] of refused) assert.throws(define, message);
  const text = f.text("Notes").help("Notes").pii(false) as unknown as { sequence(options: unknown): unknown };
  assert.throws(() => invoice(text.sequence({ format: "{n}" })), /ZN-M047: \.sequence\(\) is for string fields, not text/);
});

test("a numbered field with a function default or a compute section is refused", () => {
  const withDefault = (): unknown =>
    model("t:invoice", { ...HEAD, fields: { number: NUMBER.sequence({ format: "{n}" }) }, defaults: { number: { get: () => "x" } } } as never);
  assert.throws(withDefault, /also declares a defaults entry \(zn check ZN-E437\)/);
  const computed = (): unknown =>
    model("t:invoice", {
      ...HEAD,
      fields: { number: NUMBER.computed().sequence({ format: "{n}" }), state: STATE },
      computes: { number: { uses: (o: { state: unknown }) => [o.state], get: () => "x" } },
    } as never);
  assert.throws(computed, /also declares \.computed\(\) \(zn check ZN-E437\)/);
});

// ── The shared vectors ──

interface Vectors {
  readonly render: readonly { readonly format: string; readonly n: string; readonly date: string; readonly text: string }[];
  readonly refused: readonly { readonly format: string; readonly error: string }[];
  readonly resets: readonly { readonly format: string; readonly reset: "never" | "year" | "month" | "day"; readonly shows: boolean }[];
  readonly widest: readonly { readonly format: string; readonly chars: number }[];
  readonly periods: readonly { readonly reset: "never" | "year" | "month" | "day"; readonly date: string; readonly key: string }[];
  readonly dates: readonly { readonly date: string; readonly valid: boolean }[];
  readonly scopes: readonly { readonly values: readonly (Readonly<Record<string, string>> | null)[]; readonly key: string }[];
}

const VECTORS = JSON.parse(readFileSync(join(SPEC, "vectors/sequence.json"), "utf8")) as Vectors;

function parts(format: string): readonly FormatPart[] {
  const parsed = parseFormat(format);
  if ("problem" in parsed) throw new Error(`${format}: ${parsed.reason}`);
  return parsed.parts;
}

test("every vector renders, refuses and keys as the engine does", () => {
  for (const c of VECTORS.render) assert.equal(renderFormat(parts(c.format), BigInt(c.n), c.date), c.text, c.format);
  for (const c of VECTORS.refused) {
    const parsed = parseFormat(c.format);
    assert.equal("problem" in parsed ? parsed.problem : "parsed", c.error, JSON.stringify(c.format));
  }
  for (const c of VECTORS.resets) assert.equal(showsPeriod(parts(c.format), c.reset), c.shows, `${c.format} ${c.reset}`);
  for (const c of VECTORS.widest) assert.equal(widestOf(parts(c.format)), c.chars, c.format);
  for (const c of VECTORS.periods) assert.equal(periodKey(c.reset, c.date), c.key, `${c.reset} ${c.date}`);
  for (const c of VECTORS.dates) assert.equal(validDate(c.date), c.valid, c.date);
  for (const c of VECTORS.scopes) {
    const values: ScopeValue[] = c.values.map((v) => {
      if (v === null) return null;
      const [[kind, text] = ["", ""]] = Object.entries(v);
      return kind === "ref" || kind === "int" ? BigInt(text) : text;
    });
    assert.equal(scopeKey(values), c.key, JSON.stringify(c.values));
  }
  assert.ok(VECTORS.render.length > 0 && VECTORS.refused.length > 0 && VECTORS.scopes.length > 0);
});

test("the renderer takes whole counters in range and real dates only", () => {
  const counter = parts("{n:3}");
  assert.equal(renderFormat(counter, 7, "2026-01-01"), "007");
  assert.equal(renderFormat(counter, COUNTER_MAX, "2026-01-01"), "999999999999999999");
  assert.throws(() => renderFormat(counter, 0, "2026-01-01"), /counter 0 is outside 1 to 999999999999999999/);
  assert.throws(() => renderFormat(counter, COUNTER_MAX + 1n, "2026-01-01"), /is outside 1 to/);
  assert.throws(() => renderFormat(counter, 1.5, "2026-01-01"), /counter 1\.5 is not a whole number; pass a bigint/);
  assert.throws(() => renderFormat(counter, 1, "2026-02-30"), /"2026-02-30" is not a YYYY-MM-DD date/);
  assert.throws(() => periodKey("year", "26-01-01"), /is not a YYYY-MM-DD date/);
  assert.equal(scopeKey([12, "a", null]), '[12, "a", null]');
  assert.throws(() => scopeKey([2 ** 60]), /is not a whole number; pass a bigint/);
});

test("sequenceOf renders what a numbered record reads", () => {
  const m = invoice(NUMBER.sequence({ format: "INV-{yy}{month}-{n:4}", reset: "month", scope: ["channel"], date: "issued", assign: { when: { state: ["posted"] } } }));
  const number = sequenceOf(m, "number");
  assert.equal(number.render({ n: 1, date: "2026-12-05" }), "INV-2612-0001");
  assert.equal(number.render({ n: 10_000n, date: "2026-12-05" }), "INV-2612-10000");
  assert.equal(number.period("2026-12-05"), "2026-12");
  assert.equal(number.scope(["shop"]), '["shop"]');
  assert.equal(number.declaration.reset, "month");
  assert.throws(() => number.scope([]), /t:invoice\.number is scoped by 1 fields \(channel\), given 0 values/);
  assert.throws(() => sequenceOf(m, "state"), /t:invoice\.state is not a numbered field/);
  assert.throws(() => sequenceOf(m, "nope"), /t:invoice\.nope is not a numbered field/);
  assert.throws(() => sequenceOf({ id: "t:bundled", def: {} }, "number"), /sequenceOf reads the field declarations of t:bundled, which zn test does not carry yet/);
});
