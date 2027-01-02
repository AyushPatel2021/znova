// Generator definitions (decisions 7.26 part 5): `generator` and `extendGenerator` check every recipe and write
// the JSON `dist/generators.json` keeps, sealed like every definition; and the value function's own refusals.

import assert from "node:assert/strict";
import { test } from "node:test";

import { DefinitionError } from "../src/errors.ts";
import { draws } from "../src/generate-counter.ts";
import { recipe } from "../src/generate-recipe.ts";
import { childCount, decimalText, generators, generateValue, patternText, rowSeedOf, trashedAt } from "../src/generate-value.ts";
import { extendGenerator, generator } from "../src/generator.ts";
import { isSealed, viewOf } from "../src/snapshot.ts";

const refused = (fn: () => unknown, message: RegExp): void => {
  assert.throws(fn, (error: unknown) => error instanceof DefinitionError && message.test(error.message), String(message));
};

test("generator writes the model, its recipes, the children counts and the trashed share", () => {
  const g = generator("sales:order", {
    fields: {
      customer: recipe.pick({ dist: "zipf" }),
      state: recipe.enum({ draft: 3, confirmed: 5 }),
      ordered_at: recipe.instant(-365, 0),
      terms: recipe.text(5, 30, { null: 0.4 }),
    },
    children: { lines: { min: 1, max: 20, dist: "normal" } },
    trashed: 0.05,
  });
  assert.equal(g.kind, "generator");
  assert.deepEqual(g.json, {
    model: "sales:order",
    fields: {
      customer: { kind: "pick", dist: "zipf" },
      state: { kind: "enum", weights: [["draft", 3], ["confirmed", 5]] },
      ordered_at: { kind: "instant", from: -365, to: 0 },
      terms: { kind: "text", min: 5, max: 30, null_bp: 4000 },
    },
    children: { lines: { min: 1, max: 20, dist: "normal" } },
    trashed_bp: 500,
  });
  assert.ok(isSealed(g) && Object.isFrozen(g.json));
  assert.deepEqual(viewOf(g, "generator sales:order"), JSON.parse(JSON.stringify(g)));
});

test("hand-written recipes are checked like built ones; a children count defaults to uniform", () => {
  const g = generator("sales:order", { fields: { number: { kind: "pattern", pattern: "SO-{n:6}" } }, children: { lines: { min: 0, max: 3 } } });
  assert.deepEqual(g.json, { model: "sales:order", fields: { number: { kind: "pattern", pattern: "SO-{n:6}" } }, children: { lines: { min: 0, max: 3, dist: "uniform" } } });
  refused(() => generator("sales:order", { fields: { number: { kind: "pattern", pattern: "{x}" } } }), /field number: pattern part/);
});

test("extendGenerator refines fields and children of a model another module owns, never its trash share", () => {
  const g = extendGenerator("contacts:contact", { fields: { loyalty: recipe.int(0, 5, { dist: "zipf" }) } });
  assert.equal(g.kind, "extend_generator");
  assert.deepEqual(g.json, { model: "contacts:contact", fields: { loyalty: { kind: "int", min: "0", max: "5", dist: "zipf" } } });
  refused(() => extendGenerator("contacts:contact", { fields: { loyalty: recipe.int(0, 5) }, trashed: 0.1 } as never), /ZN-M295: .*unknown option "trashed"/);
});

test("malformed definitions are refused with the place and a fix", () => {
  refused(() => generator("Sales:Order", { fields: { a: recipe.int(1, 2) } }), /not a model id/);
  refused(() => generator("sales:order", { fields: { a: recipe.int(1, 2) }, rows: 5 } as never), /ZN-M295: .*unknown option "rows"/);
  refused(() => generator("sales:order", { fields: [] as never }), /ZN-M295: generator sales:order\.fields is a list, not an object with one entry per name/);
  refused(() => generator("sales:order", { fields: {} }), /gives no recipe/);
  refused(() => generator("sales:order", { fields: { Bad: recipe.int(1, 2) } as never }), /not snake_case/);
  refused(() => generator("sales:order", { fields: { a__b: recipe.int(1, 2) } as never }), /contains "__"/);
  refused(() => generator("sales:order", { fields: { lines: recipe.int(1, 2) }, children: { lines: { min: 1, max: 2 } } }), /both a recipe and a children count/);
  refused(() => generator("sales:order", { fields: {}, children: { lines: { min: 2, max: 1 } } }), /max 1/);
  refused(() => generator("sales:order", { fields: {}, children: { lines: { min: -1, max: 1 } } }), /min -1/);
  refused(() => generator("sales:order", { fields: {}, children: { lines: { min: 0, max: 1, dist: "flat" } } } as never), /distribution/);
  refused(() => generator("sales:order", { fields: {}, children: { lines: { min: 0, max: 1, each: 2 } } } as never), /ZN-M295: generator sales:order\.children\.lines has an unknown option "each"/);
  refused(() => generator("sales:order", { fields: {}, children: { lines: 3 } } as never), /ZN-M295: generator sales:order\.children\.lines is 3, not an object of options/);
  refused(() => generator("sales:order", { fields: { a: recipe.int(1, 2) }, trashed: 0.00001 }), /trashed: share/);
  assert.equal(generator("sales:order", { fields: {}, children: { lines: { min: 0, max: Number.MAX_SAFE_INTEGER } } }).json.children?.["lines"]?.max, Number.MAX_SAFE_INTEGER);
});

test("the input is copied before it is checked: a getter or a bigint never reaches the build", () => {
  const sneaky = {
    get fields(): object {
      return { a: recipe.int(1, 2) };
    },
  };
  assert.throws(() => generator("sales:order", sneaky as never), /getter/);
  assert.throws(() => generator("sales:order", { fields: { a: { kind: "int", min: 1n, max: 2n, dist: "uniform" } } } as never), /bigint/);
});

test("the value function refuses what it cannot draw: fn recipes, a missing start, scale or target count", () => {
  const at = { seed: 1n, model: "sales:1", field: "sales:2", index: 0n } as const;
  assert.throws(() => generateValue(recipe.fn("makeNotes"), at), /logic sandbox/);
  assert.throws(() => generateValue(recipe.date(-1, 0), at), /not an instant/);
  for (const start of ["2026-01-01", "2026-02-30T00:00:00Z", "1899-12-31T23:59:59Z", "2201-01-01T00:00:00Z", "2026-01-01T00:00:00.000Z"]) {
    assert.throws(() => generateValue(recipe.instant(-1, 0), { ...at, start }), /not an instant/, start);
  }
  assert.equal(generateValue(recipe.instant(0, 0), { ...at, start: "2200-12-31T23:59:59Z" }), "2200-12-31T23:59:59Z");
  assert.equal(generateValue(recipe.date(0, 0), { ...at, start: "1900-01-01T00:00:00Z" }), "1900-01-01");
  assert.throws(() => generateValue(recipe.decimal("1", "2"), at), /scale/);
  assert.throws(() => generateValue(recipe.decimal("1.005", "2"), { ...at, scale: 2 }), /more decimals than scale 2/);
  assert.throws(() => generateValue(recipe.decimal("0", "999999999999999999"), { ...at, scale: 2 }), /outside 1 to 2\^62/);
  assert.throws(() => generateValue(recipe.pick(), at), /number of targets/);
  assert.throws(() => generateValue(recipe.pick(), { ...at, targets: 0n }), /empty/);
});

test("the value function's helpers: canonical decimals, patterns, and the fn helper on the same generator", () => {
  assert.equal(decimalText(0n, 2), "0.00");
  assert.equal(decimalText(-5n, 3), "-0.005");
  assert.equal(decimalText(1234n, 0), "1234");
  assert.equal(patternText("{{n}}-{n}-{n:4}", 42n), "{n}-42-0042");
  const seed = rowSeedOf(3n, "sales:1", "sales:2", 5n);
  assert.equal(generators.rowSeed(3n, "sales:1", "sales:2", 5n), seed);
  assert.equal(generators.draws(seed).int(1n, 100n), draws(seed).int(1n, 100n));
  assert.equal(generators.value(recipe.int(1, 100), { seed: 3n, model: "sales:1", field: "sales:2", index: 5n }), String(draws(seed).int(1n, 100n)));
  assert.equal(generators.childCount, childCount);
  assert.equal(generators.trashed, trashedAt);
  assert.ok(Object.isFrozen(generators));
});

test("a null share never changes the values that stay", () => {
  const at = { seed: 8n, model: "sales:1", field: "sales:4" } as const;
  let nulls = 0;
  for (let i = 0n; i < 2_000n; i++) {
    const plain = generateValue(recipe.int(1, 1_000_000), { ...at, index: i });
    const nullable = generateValue(recipe.int(1, 1_000_000, { null: 0.3 }), { ...at, index: i });
    if (nullable === null) nulls += 1;
    else assert.equal(nullable, plain);
  }
  assert.ok(nulls > 500 && nulls < 700, `${nulls} nulls of 2000 at a share of 0.3`);
});
