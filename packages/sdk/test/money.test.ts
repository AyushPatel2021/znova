// Money and languages in the manifest (decisions 7.20): the currency capability, a module's source
// language, where the principal's language is read, and the cut to the currency's decimals in a formula,
// each recorded in its manifest form and refused where `zn check` would refuse it (ZN-E470 to ZN-E479).

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { resultScale } from "../src/arithmetic.ts";
import { CURRENCY_SCALE, digitsOnly, hasCurrencyCut, type ManifestFormulaJson, recordFormula } from "../src/formula.ts";
import { glue, visibleFields } from "../src/glue.ts";
import { defineModel, f, unique } from "../src/index.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { defineModule, MAX_LANGUAGE_TAG } from "../src/module.ts";
import { build, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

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
  assert.equal(digitsOnly(cut), undefined);
  const summed = formula((o) => o.lines.sum((l: O) => l.amount.round("currency")));
  assert.equal(hasCurrencyCut(summed), true);
  const digits = formula((o) => o.q.times(o.p, 4).round(2));
  assert.equal(hasCurrencyCut(digits), false);
  assert.deepEqual(digitsOnly(digits), digits);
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

test("a logic bundle refuses a formula it cannot evaluate yet", () => {
  const manifest = { format: 1, module: { name: "t", version: "0.1.0", framework: "^0.1", label: "T", summary: "T" }, models: [] } as unknown as ManifestJson;
  const entry = (ast: ManifestFormulaJson) => ({ entries: [{ kind: "formula" as const, model: "t:order", name: "total", formula: ast }] });
  assert.throws(
    () => glue(manifest, entry(formula((o) => o.q.round("currency"))), visibleFields(manifest, [])),
    /ZN-M047: computes\.total of t:order cuts to the currency's decimals, which a logic bundle cannot evaluate yet/,
  );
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

const userFields = {
  login: f.email({ help: "Login", pii: true, required: true }),
  active: f.bool({ help: "Active" }),
  roles: f.refMany({ help: "Roles", target: "base:role" }),
  company: f.ref({ help: "Company", target: "base:company" }),
  companies: f.refMany({ help: "Companies", target: "base:company" }),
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
