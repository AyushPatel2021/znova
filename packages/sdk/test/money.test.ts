// Money and languages in the manifest (decisions 7.20): the currency capability, a module's source
// language, where the principal's language is read, and the cut to the currency's decimals in a formula,
// each recorded in its manifest form and refused where `zn check` would refuse it (ZN-E470 to ZN-E479).

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { resultScale } from "../src/arithmetic.ts";
import { CURRENCY_SCALE, hasCurrencyCut, type ManifestFormulaJson, recordFormula } from "../src/formula.ts";
import { currencyOf, glue, visibleFields, withCurrencyDepends } from "../src/glue.ts";
import { f } from "../src/index.ts";
import { chainDef, type FieldChain } from "../src/chain.ts";
import { defineModel, unique } from "../src/model.ts";
import type { ManifestJson } from "../src/manifest.ts";
import type { Batch } from "../src/logic-types.ts";
import * as decimal from "../src/decimal.ts";
import * as records from "../src/records.ts";
import type { FormulaMoney } from "../src/records.ts";
import { defineModule, MAX_LANGUAGE_TAG } from "../src/module.ts";
import { build, buildMany, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

// The record is typed `any` on purpose: these lambdas are about the recorded form, not the typed API.
type O = any;

const formula = (lambda: (o: O) => unknown): ManifestFormulaJson => recordFormula("t", lambda, undefined);

test("a cut to the currency is recorded as the scale currency", () => {
  assert.deepEqual(formula((o) => o.q.round("currency")), { op: "round", args: [{ field: "q" }], scale: "currency" });
  assert.deepEqual(formula((o) => o.q.times(o.p, "currency", "half_even")), {
    op: "mul",
    args: [{ field: "q" }, { field: "p" }],
    scale: "currency",
    mode: "half_even",
  });
  assert.throws(() => formula((o) => o.q.round("dollars")), /ZN-M047: a formula scale is "dollars"/);
  assert.throws(() => formula((o) => o.q.round("Currency")), /use a whole number of digits from 0 to 255, or "currency"/);
});

test("a formula with a currency cut is told apart from one of digits only", () => {
  const cut = formula((o) => o.q.plus(o.p.round("currency")).round(2));
  assert.equal(hasCurrencyCut(cut), true);
  const summed = formula((o) => o.lines.sum((l: O) => l.amount.round("currency")));
  assert.equal(hasCurrencyCut(summed), true);
  const digits = formula((o) => o.q.times(o.p, 4).round(2));
  assert.equal(hasCurrencyCut(digits), false);
  assert.equal(hasCurrencyCut({ field: "q" }), false);
  assert.equal(hasCurrencyCut({ value: "1" }), false);
});

test("the result scale knows the target's currency", () => {
  const input = (path: string) => (path === "fee" ? CURRENCY_SCALE : path === "rate" ? 4 : path === "quantity" ? 0 : undefined);
  const scale = (lambda: (o: O) => unknown) => resultScale(formula(lambda), input);
  assert.equal(scale((o) => o.fee), "currency");
  assert.equal(scale((o) => o.fee.plus(o.fee)), "currency");
  assert.equal(scale((o) => o.fee.minus(o.quantity)), "currency");
  assert.equal(scale((o) => o.fee.times(o.quantity)), "currency");
  assert.equal(scale((o) => o.quantity.times(o.fee)), "currency");
  assert.equal(scale((o) => o.fee.times(o.rate)), undefined);
  assert.equal(scale((o) => o.fee.times(o.fee)), undefined);
  assert.equal(scale((o) => o.fee.plus(o.rate)), undefined);
  assert.equal(scale((o) => o.fee.div(o.quantity, 6)), 6);
  assert.equal(scale((o) => o.other), undefined);
  assert.equal(scale((o) => o.other.round("currency")), "currency");
  assert.equal(scale((o) => o.rate.plus(o.quantity)), 4);
});

test("a cut to the currency reads the decimals in the bundle, and its formula depends on them", () => {
  const fieldOf = (name: string, type: unknown, compute?: unknown): unknown => ({ name, stable_id: 1, label: name, help: name, type, ...(compute === undefined ? {} : { compute }) });
  const cut = formula((o) => o.q.round("currency"));
  const currencies = { id: "b:currency", stable_id: 1, label: "C", help: "C", fields: [fieldOf("code", { kind: "string" }), fieldOf("decimals", { kind: "int" })], capabilities: { currency: { code: "code", decimals: "decimals" } } };
  const base = { format: 1, module: { name: "b", version: "0.1.0", framework: "^0.1", label: "B", summary: "B" }, models: [currencies] } as unknown as ManifestJson;
  const order = (currencyType: unknown, totalType: unknown = { kind: "money", currency: "currency" }) => ({
    format: 1,
    module: { name: "t", version: "0.1.0", framework: "^0.1", label: "T", summary: "T", depends: ["b"] },
    models: [{ id: "t:order", stable_id: 1, label: "O", help: "O", fields: [fieldOf("currency", currencyType), fieldOf("q", { kind: "decimal", precision: 12, scale: 4 }), fieldOf("total", totalType, { function: "f", depends: ["q"], formula: cut })] }],
  }) as unknown as ManifestJson;
  const good = order({ kind: "ref", target: "b:currency" });
  const entry = { entries: [{ kind: "formula" as const, model: "t:order", name: "total", formula: cut }] };
  const text = glue(good, entry, visibleFields(good, [base]), currencyOf([base, good]));
  // The money context is the glue's last argument, and the decimals path is in the shape the batch loads.
  assert.match(text, /__znRecords\.formula\(__znS\[\d+\], "total", __znS\[\d+\], __znS\[\d+\], batch, __znDecimal, __znS\[\d+\]\);/);
  const data = JSON.parse(JSON.parse(/frozenJson\(("(?:[^"\\]|\\.)*")\)/.exec(text)?.[1] ?? '""') as string) as unknown[];
  assert.deepEqual(data.at(-1), { decimals: "currency.decimals" });
  assert.ok(data.some((d) => JSON.stringify(d) === JSON.stringify({ q: { k: "decimal" }, currency: { k: "ref", s: { decimals: { k: "int" } }, a: ["code"] } })), JSON.stringify(data));
  // The build's derived depends: the decimals path last, once; a manifest without a cut is returned as it is.
  const derived = withCurrencyDepends(good, [base]);
  assert.deepEqual(derived.models?.[0]?.fields[2]?.compute?.depends, ["q", "currency.decimals"]);
  assert.deepEqual(withCurrencyDepends(derived, [base]).models?.[0]?.fields[2]?.compute?.depends, ["q", "currency.decimals"]);
  assert.equal(withCurrencyDepends(base, []), base);
  // ZN-E473: no model declares the capability, or the reference reaches another model; ZN-M047: the target is no money field.
  assert.throws(() => glue(good, entry, visibleFields(good, []), currencyOf([good])), /ZN-E473: computes\.total of t:order cuts to the currency's decimals, but no model this module sees declares the currency capability/);
  const other = order({ kind: "ref", target: "b:other" });
  assert.throws(() => withCurrencyDepends(other, [base]), /ZN-E473: computes\.total of t:order cuts to the currency's decimals, but t:order\.currency is not a reference to b:currency/);
  const decimalTarget = order({ kind: "ref", target: "b:currency" }, { kind: "decimal", precision: 12, scale: 2 });
  assert.throws(() => glue(decimalTarget, entry, visibleFields(decimalTarget, [base]), currencyOf([base])), /ZN-M047: computes\.total of t:order cuts to the currency's decimals, but total is a decimal, not money/);
  // Two models that declare the capability (zn check's ZN-E474) are named, never read as none.
  const coins = { ...currencies, id: "t:coin" };
  const twice = { ...good, models: [...(good.models ?? []), coins] } as unknown as ManifestJson;
  assert.throws(() => withCurrencyDepends(twice, [base]), /ZN-E473: computes\.total of t:order cuts to the currency's decimals, but more than one model declares the currency capability: b:currency, t:coin/);
  // A field an extension adds whose formula cuts to the currency depends on the decimals too.
  const sites = { id: "b:site", stable_id: 2, label: "P", help: "P", fields: [fieldOf("currency", { kind: "ref", target: "b:currency" })] };
  const withSites = { ...base, models: [currencies, sites] } as unknown as ManifestJson;
  const extending = {
    format: 1,
    module: { name: "x", version: "0.1.0", framework: "^0.1", label: "X", summary: "X", depends: ["b"] },
    extensions: [{ target: "b:site", fields: [fieldOf("q", { kind: "decimal", precision: 12, scale: 4 }), fieldOf("credit", { kind: "money", currency: "currency" }, { function: "f", depends: ["q"], formula: cut })] }],
  } as unknown as ManifestJson;
  assert.deepEqual(withCurrencyDepends(extending, [withSites]).extensions?.[0]?.fields[1]?.compute?.depends, ["q", "currency.decimals"]);
});

test("a module's source language is a tag other than en", () => {
  const def = (language: unknown) => ({ name: "crm", version: "0.1.0", framework: "^0.1", label: "L", summary: "S", language }) as Parameters<typeof defineModule>[0];
  for (const tag of ["fr", "pt-BR", "sr-Latn", "es-419", "de-CH-1996", "haw"]) {
    assert.equal(defineModule(def(tag)).language, tag, tag);
  }
  assert.equal("language" in defineModule({ name: "crm", version: "0.1.0", framework: "^0.1", label: "L", summary: "S" }), false);
  assert.throws(() => defineModule(def("en")), /ZN-M047: language of crm is "en", the default/);
  const long = `de-${Array(6).fill("abcde").join("-")}`;
  assert.ok(long.length > MAX_LANGUAGE_TAG);
  for (const tag of ["EN", "pt_BR", "pt-br", "sr-latn", "fr-", "de-1", long, 7]) {
    assert.throws(() => defineModule(def(tag)), /ZN-M047: language of crm is .*, not a BCP 47 language tag/, String(tag));
  }
});

test("a module that declares its source language builds, and its manifest holds it (#979)", async () => {
  await withScratch(async (dir) => {
    const french = MODULE_TS("crm").replace('"name":"crm"', '"name":"crm","language":"fr"');
    assert.match(french, /"language":"fr"/);
    const built = await build({ dir: writeModule(join(dir, "crm"), { "module.ts": french, "models/lead.ts": MODEL_TS("crm:lead", ["name"]) }) });
    assert.equal(built.manifest.module.language, "fr");
  });
});

// `defineModel` and `unique`, internal since #400, are what `model()` builds on; they take manifest fields.
const field = (chain: FieldChain): ReturnType<typeof chainDef> => chainDef("base:user", "field", chain);
const userFields = {
  login: field(f.email("Login").help("Login").pii(true).required()),
  active: field(f.bool("Active").help("Active")),
  roles: field(f.refMany("base:role", "Roles").help("Roles")),
  company: field(f.ref("base:company", "Company").help("Company")),
  companies: field(f.refMany("base:company", "Companies").help("Companies")),
};
const principal = { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies" } as const;

test("the principal names where a user's language is read", () => {
  const constraints = [unique<typeof userFields>("login_unique", ["login"], "Once")];
  const user = (language: unknown) =>
    defineModel("base:user", { label: "User", help: "Signs in", fields: userFields }, { constraints, principal: { ...principal, language } as typeof principal });
  const language = { model: "base:preference", user: "user", path: "language.code" };
  assert.deepEqual((user(language).options.principal as { language?: unknown }).language, language);
  for (const path of ["code", "language.parent.code"]) {
    assert.equal((user({ ...language, path }).options.principal as { language?: { path: string } }).language?.path, path);
  }
  const cases: readonly [unknown, RegExp][] = [
    ["base:preference", /principal language of base:user is "base:preference"/],
    [null, /principal language of base:user is null/],
    [{ model: "base:preference", user: "user" }, /principal language of base:user has the options model, user/],
    [{ ...language, extra: 1 }, /has the options extra, model, path, user/],
    [{ ...language, model: "preference" }, /is not a model id/],
    [{ ...language, user: "User" }, /is not snake_case/],
    [{ ...language, path: "language.parent.root.code" }, /principal language path of base:user is "language\.parent\.root\.code"/],
    [{ ...language, path: "language..code" }, /principal language path/],
    [{ ...language, path: 3 }, /principal language path of base:user is 3/],
  ];
  for (const [value, message] of cases) assert.throws(() => user(value), message, JSON.stringify(value));
});

const CURRENCY = (id: string, currency = '{ code: "code", decimals: "decimals" }') => `import { f, model } from "@znova/sdk";
export const M = model(${JSON.stringify(id)}, {
  label: "Currency",
  help: "Amounts are kept in it",
  display: "code",
  capabilities: { currency: ${currency} },
  fields: {
    code: f.string("Code").help("ISO 4217 code").pii(false).required().max(3),
    decimals: f.int("Decimals").help("Decimals an amount keeps").required().default(2),
    sign: f.string("Sign").help("Printed before an amount").pii(false),
  },
  checks: { code_unique: { unique: ["code"], message: "Once" } },
});
`;

test("one model of a module holds the currencies, naming its own fields", async () => {
  await withScratch(async (dir) => {
    const module = (files: Record<string, string>) => ({ "module.ts": MODULE_TS("crm"), "models/currency.ts": CURRENCY("crm:currency"), ...files });
    const built = await build({ dir: writeModule(join(dir, "ok"), module({})) });
    const capabilities = (m: typeof built.manifest) => m.models?.find((x) => x.id === "crm:currency")?.capabilities;
    assert.deepEqual(capabilities(built.manifest)?.currency, { code: "code", decimals: "decimals" });
    const signed = await build({ dir: writeModule(join(dir, "signed"), module({ "models/currency.ts": CURRENCY("crm:currency", '{ code: "code", decimals: "decimals", symbol: "sign" }') })) });
    assert.deepEqual(capabilities(signed.manifest)?.currency, { code: "code", decimals: "decimals", symbol: "sign" });
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["two holders", { "models/coin.ts": CURRENCY("crm:coin") }, /capabilities\.currency is declared on crm:co.* and crm:cu.*: currencies live in one model/],
      ["unknown option", { "models/currency.ts": CURRENCY("crm:currency", '{ code: "code", decimals: "decimals", rate: "sign" }') }, /ZN-M047: currency of crm:currency has the options code, decimals, rate/],
      ["no decimals", { "models/currency.ts": CURRENCY("crm:currency", '{ code: "code" }') }, /ZN-M047: currency of crm:currency has the options code/],
      ["not an object", { "models/currency.ts": CURRENCY("crm:currency", '"code"') }, /ZN-M047: currency of crm:currency is "code"/],
      ["unknown field", { "models/currency.ts": CURRENCY("crm:currency", '{ code: "iso", decimals: "decimals" }') }, /ZN-M047: currency\.code of crm:currency is "iso", no field of the model/],
    ];
    for (const [name, change, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name.replaceAll(" ", "_")), module(change)) }), message, name);
    }
  });
});

test("a module whose formula cuts to the currency builds: its depends end with the decimals, its bundle passes them", async () => {
  await withScratch(async (dir) => {
    const ORDER = `import { f, model } from "@znova/sdk";
export const O = model("crm:order", {
  label: "Order",
  help: "Something sold",
  fields: {
    currency: f.ref("crm:currency", "Currency").help("Currency of the amounts").required(),
    q: f.decimal("Quantity", 12, 4).help("How many"),
    total: f.money("Total").help("The quantity cut to the currency").computed(),
  },
  computes: { total: { formula: (o) => o.q.round("currency", "half_even") } },
});
`;
    const root = writeModule(join(dir, "cut"), { "module.ts": MODULE_TS("crm"), "models/currency.ts": CURRENCY("crm:currency"), "models/order.ts": ORDER });
    const built = await build({ dir: root });
    const total = built.manifest.models?.find((m) => m.id === "crm:order")?.fields.find((x) => x.name === "total");
    assert.deepEqual(total?.compute?.depends, ["q", "currency.decimals"]);
    assert.deepEqual(total?.compute?.formula, { op: "round", args: [{ field: "q" }], scale: "currency", mode: "half_even" });
    const logic = readFileSync(join(root, "dist", "logic.js"), "utf8");
    assert.match(logic, /__znRecords\.formula\(__znS\[\d+\], "total", __znS\[\d+\], __znS\[\d+\], batch, __znDecimal, __znS\[\d+\]\);/);
    assert.ok(logic.includes(String.raw`{\"decimals\":\"currency.decimals\"}`), "the money context in the glue's data");
  });
});

test("the bundle's evaluator cuts to the record's own decimals, also inside a sum over rows in another currency, and through the batch path", () => {
  const money: FormulaMoney = { decimals: "currency.decimals" };
  // A cut inside a sum's term over rows whose currency (with other decimals) is not the record's: the term reads
  // no money, so nothing mixes, and every cut takes the record's 2 decimals, never a row's 4.
  const ast = formula((o) => o.lines.sum((l: O) => l.weight.round("currency")));
  const row = { currency: { id: "7", decimals: "2" }, lines: [{ weight: "1.005", currency: { id: "9", decimals: "4" } }, { weight: "2.125", currency: { id: "9", decimals: "4" } }] };
  assert.equal(records.evaluate(ast, row, decimal, money), "3.14");
  // Without the context a cut to the currency is an internal error; a formula without one needs none.
  assert.throws(() => records.evaluate(ast, row, decimal), /^Error: ZN-S360: /);
  assert.equal(records.evaluate(formula((o) => o.q.round(2)), { q: "1.005" }, decimal), "1.01");
  // The decimals as the server loads an int (a bigint), and their bounds.
  const cut = formula((o) => o.q.round("currency"));
  assert.equal(records.evaluate(cut, { q: "1.5", currency: { decimals: 0n } }, decimal, money), "2");
  assert.equal(records.evaluate(cut, { q: "1.5", currency: { decimals: 18n } }, decimal, money), "1.500000000000000000");
  for (const d of [19n, -1n, "2.0", "x", 2.5]) assert.throws(() => records.evaluate(cut, { q: "1.5", currency: { decimals: d } }, decimal, money), /^Error: ZN-S363: /, String(d));
  assert.throws(() => records.evaluate(cut, { q: "1.5", currency: null }, decimal, money), /^Error: ZN-H411: /);
  // The batch path: the decimals through the currency reference the shape loads.
  const shape = { q: { k: "decimal" }, currency: { k: "ref", s: { decimals: { k: "int" } } } } as const;
  const currency = { length: 1, offsets: Uint32Array.from([0, 1]), cols: { id: BigInt64Array.from([7n]), decimals: BigInt64Array.from([1n]) }, valid: {} };
  const batch = { length: 1, cols: { id: BigInt64Array.from([1n]), q: ["1.25"], currency }, valid: {} } as unknown as Batch;
  assert.deepEqual(records.formula(cut, "total", { k: "money" }, shape, batch, decimal, money), { cols: { total: ["1.3"] } });
});

// ── A sum of money in more than one currency (decisions 7.20 part 5 "Mixing, at run time") | #996 ──

/** A module `crm` whose lines hold money and a decimal, and whose order has `fields` computed by `computes`. */
const TOTALS = (fields: string, computes: string, line = "crm:line"): Record<string, string> => ({
  "module.ts": MODULE_TS("crm", line === "crm:line" ? [] : ["stock"]),
  ...(line === "crm:line" ? { "models/currency.ts": CURRENCY("crm:currency"), "models/line.ts": LINE("crm:line", "crm:currency") } : {}),
  "models/order.ts": `import { f, model } from "@znova/sdk";
export const O = model("crm:order", {
  label: "Order",
  help: "Something sold",
  fields: {
    currency: f.ref(${JSON.stringify(line === "crm:line" ? "crm:currency" : "stock:currency")}, "Currency").help("Currency of the amounts").required(),
    lines: f.refMany(${JSON.stringify(line)}, "Lines").help("What is sold"),
    ${fields}
  },
  computes: { ${computes} },
});
`,
});
const LINE = (id: string, currency: string): string => `import { f, model } from "@znova/sdk";
export const L = model(${JSON.stringify(id)}, {
  label: "Line",
  help: "One thing sold",
  fields: {
    money_in: f.ref(${JSON.stringify(currency)}, "Currency").help("Currency of the amount").required(),
    amount: f.money("Amount").help("What it costs").currency("money_in"),
    weight: f.decimal("Weight", 10, 3).help("What it weighs"),
  },
});
`;
const MONEY_TOTAL = 'total: f.money("Total").help("The sum").computed(),';
const DECIMAL_TOTAL = 'total: f.decimal("Total", 14, 2).help("The sum").computed(),';

/** The `depends` of `crm:order.total`, and its formula's glue line with each `__znS[i]` written out from the glue's data. */
function totalOf(root: string, manifest: ManifestJson): { readonly depends: readonly string[] | undefined; readonly line: string } {
  const depends = manifest.models?.find((m) => m.id === "crm:order")?.fields.find((x) => x.name === "total")?.compute?.depends;
  const logic = readFileSync(join(root, "dist", "logic.js"), "utf8");
  const data = JSON.parse(JSON.parse(/frozenJson\(("(?:[^"\\]|\\.)*")\)/.exec(logic)?.[1] ?? '""') as string) as unknown[];
  const line = /return __znRecords\.formula\((.*)\);/.exec(logic)?.[1] ?? "";
  return { depends, line: line.replace(/__znS\[(\d+)\]/g, (_, i: string) => JSON.stringify(data[Number(i)])) };
}

test("a stored sum of its rows' money gets its context and depends, a sum of a decimal gets none", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, string, string, readonly string[], string][] = [
      ["money", MONEY_TOTAL, "o.lines.sum((l) => l.amount)", ["lines.amount", "lines.money_in", "currency"], '{"currency":"currency","terms":{"lines":"money_in"},"money":["lines.amount"],"into":"money"}'],
      ["cut", MONEY_TOTAL, 'o.lines.sum((l) => l.amount.times(l.weight)).round("currency")', ["lines.amount", "lines.weight", "lines.money_in", "currency", "currency.decimals"], '{"decimals":"currency.decimals","currency":"currency","terms":{"lines":"money_in"},"money":["lines.amount"],"into":"money"}'],
      ["decimal", DECIMAL_TOTAL, "o.lines.sum((l) => l.amount).round(2)", ["lines.amount", "lines.money_in"], '{"terms":{"lines":"money_in"},"money":["lines.amount"],"into":"decimal"}'],
      ["weight", MONEY_TOTAL, 'o.lines.sum((l) => l.weight).round("currency")', ["lines.weight", "currency.decimals"], '{"decimals":"currency.decimals"}'],
      ["plain", DECIMAL_TOTAL, "o.lines.sum((l) => l.weight).round(2)", ["lines.weight"], ""],
      // Not stored: nothing runs it yet (a compute on read is refused when it is asked for).
      ["read", DECIMAL_TOTAL.replace("computed()", "computed({ store: false })"), "o.lines.sum((l) => l.amount).round(2)", ["lines.amount"], ""],
    ];
    for (const [name, fields, lambda, depends, context] of cases) {
      const root = writeModule(join(dir, name), TOTALS(fields, `total: { formula: (o) => ${lambda} }`));
      const found = totalOf(root, (await build({ dir: root })).manifest);
      assert.deepEqual(found.depends, depends, name);
      assert.equal(found.line.split(", batch, __znDecimal")[1], context === "" ? "" : `, ${context}`, name);
      // The batch loads what the check compares.
      if (context.includes("money_in")) assert.match(found.line, /"money_in":\{"k":"ref"/, name);
    }
  });
});

test("a sum over rows of a dependency's model finds their currency in the dependency's manifest", async () => {
  await withScratch(async (dir) => {
    const stock = writeModule(join(dir, "stock"), { "module.ts": MODULE_TS("stock"), "models/currency.ts": CURRENCY("stock:currency"), "models/line.ts": LINE("stock:line", "stock:currency") });
    const crm = writeModule(join(dir, "crm"), TOTALS(MONEY_TOTAL, "total: { formula: (o) => o.lines.sum((l) => l.amount) }", "stock:line"));
    const built = await buildMany({ dirs: [stock, crm] });
    const manifest = built.find((r) => r.manifest.module.name === "crm")?.manifest;
    assert.ok(manifest !== undefined);
    assert.deepEqual(totalOf(crm, manifest).depends, ["lines.amount", "lines.money_in", "currency"]);
  });
});

test("the derived context refuses a total over two currencies, through the batch path", () => {
  const sum = formula((o) => o.lines.sum((l: O) => l.amount));
  const shape = { currency: { k: "ref" }, lines: { k: "ref_many", s: { amount: { k: "money" }, money_in: { k: "ref" } } } } as const;
  const batch = (rows: readonly bigint[]): Batch =>
    ({ length: 1, valid: {}, cols: { id: BigInt64Array.from([1n]), currency: BigInt64Array.from([7n]), lines: { length: rows.length, offsets: Uint32Array.from([0, rows.length]), valid: {}, cols: { id: BigInt64Array.from(rows.map((_, i) => BigInt(i))), amount: rows.map(() => "100"), money_in: BigInt64Array.from(rows) } } } }) as unknown as Batch;
  const into = (money: FormulaMoney) => (rows: readonly bigint[]) => records.formula(sum, "total", { k: "money" }, shape, batch(rows), decimal, money);
  const total = into({ currency: "currency", terms: { lines: "money_in" }, money: ["lines.amount"], into: "money" });
  assert.deepEqual(total([7n, 7n]), { cols: { total: ["200"] } });
  assert.throws(() => total([7n, 9n]), /ZN-H871/);
  assert.throws(() => total([9n, 9n]), /ZN-H871/);
  // Into a decimal the record has no currency of its own to compare: the rows share one.
  const plain = into({ terms: { lines: "money_in" }, money: ["lines.amount"], into: "decimal" });
  assert.deepEqual(plain([9n, 9n]), { cols: { total: ["200"] } });
  assert.throws(() => plain([7n, 9n]), /ZN-H871/);
});
