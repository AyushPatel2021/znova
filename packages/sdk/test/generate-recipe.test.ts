// Recipe kinds (decisions 7.26 part 5, "Recipe kinds per field"): what `recipe.*` writes, and every recipe shape
// `checkRecipe` refuses, with the edges of each contract constant.

import assert from "node:assert/strict";
import { test } from "node:test";

import { DefinitionError } from "../src/errors.ts";
import { basisPoints, checkRecipe, MAX_ENUM_WEIGHTS, MAX_PATTERN_CHARS, MAX_PATTERN_WIDTH, MAX_RECIPE_DAYS, MAX_TEXT_WORDS, MAX_WEIGHT, recipe } from "../src/generate-recipe.ts";

const refused = (fn: () => unknown, message: RegExp): void => {
  assert.throws(fn, (error: unknown) => error instanceof DefinitionError && message.test(error.message), String(message));
};

test("each builder writes its recipe's JSON, frozen, with the null share in basis points", () => {
  assert.deepEqual(recipe.int(1, 100), { kind: "int", min: "1", max: "100", dist: "uniform" });
  assert.deepEqual(recipe.int(-(2n ** 63n), -(2n ** 63n) + 2n ** 62n - 1n, { dist: "zipf" }), { kind: "int", min: "-9223372036854775808", max: "-4611686018427387905", dist: "zipf" });
  assert.deepEqual(recipe.decimal("0.50", "999.99", { dist: "normal", null: 0.25 }), { kind: "decimal", min: "0.50", max: "999.99", dist: "normal", null_bp: 2500 });
  assert.deepEqual(recipe.money("-10", "10"), { kind: "money", min: "-10", max: "10", dist: "uniform" });
  assert.deepEqual(recipe.date(-365, 0), { kind: "date", from: -365, to: 0 });
  assert.deepEqual(recipe.instant(-30, 0, { null: 0.0001 }), { kind: "instant", from: -30, to: 0, null_bp: 1 });
  assert.deepEqual(recipe.enum({ draft: 3, confirmed: 5 }), { kind: "enum", weights: [["draft", 3], ["confirmed", 5]] });
  assert.deepEqual(recipe.bool(0.3), { kind: "bool", share_bp: 3000 });
  assert.deepEqual(recipe.text(3, 12), { kind: "text", min: 3, max: 12 });
  assert.deepEqual(recipe.pick({ dist: "zipf" }), { kind: "pick", dist: "zipf" });
  assert.deepEqual(recipe.pattern("SO-{n:6}"), { kind: "pattern", pattern: "SO-{n:6}" });
  assert.deepEqual(recipe.fake("email", { null: 1 }), { kind: "fake", fake: "email", null_bp: 10000 });
  assert.deepEqual(recipe.fn("makeNotes"), { kind: "fn", function: "makeNotes" });
  assert.ok(Object.isFrozen(recipe.int(1, 2)) && Object.isFrozen(recipe));
});

test("shares are fractions from 0 to 1 with at most four decimals", () => {
  assert.equal(basisPoints("s", 0), 0);
  assert.equal(basisPoints("s", 1), 10_000);
  assert.equal(basisPoints("s", 0.0525), 525);
  assert.equal(basisPoints("s", 0.0003), 3);
  refused(() => basisPoints("s", 0.00005), /more than four decimals/);
  refused(() => basisPoints("s", -0.1), /not a number from 0 to 1/);
  refused(() => basisPoints("s", 1.0001), /not a number from 0 to 1/);
  refused(() => basisPoints("s", Number.NaN), /not a number from 0 to 1/);
  refused(() => basisPoints("s", "0.5"), /not a number from 0 to 1/);
  refused(() => recipe.bool(0.12345), /more than four decimals/);
  refused(() => checkRecipe("r", { kind: "bool", share_bp: 10_001 }), /basis points/);
  refused(() => checkRecipe("r", { kind: "bool", share_bp: 1.5 }), /basis points/);
  refused(() => checkRecipe("r", { kind: "text", min: 1, max: 1, null_bp: -1 }), /null_bp/);
});

test("int ranges: whole numbers in a 64-bit integer, min at most max, spanning at most 2^62", () => {
  refused(() => recipe.int(2, 1), /above max/);
  refused(() => recipe.int(0, 2n ** 62n), /over 2\^62/);
  assert.equal(recipe.int(0, 2n ** 62n - 1n).max, "4611686018427387903");
  refused(() => recipe.int(1.5, 2), /not a whole number/);
  refused(() => recipe.int(2 ** 53, 2 ** 53 + 2), /not a whole number/);
  refused(() => checkRecipe("r", { kind: "int", min: "01", max: "2", dist: "uniform" }), /decimal text/);
  refused(() => checkRecipe("r", { kind: "int", min: "-0", max: "2", dist: "uniform" }), /decimal text/);
  refused(() => checkRecipe("r", { kind: "int", min: "9223372036854775808", max: "9223372036854775808", dist: "uniform" }), /64-bit/);
  refused(() => checkRecipe("r", { kind: "int", min: "1", max: "2", dist: "triangle" }), /distribution/);
  refused(() => checkRecipe("r", { kind: "int", min: "1", max: "2" }), /distribution/);
});

test("decimal ranges: canonical text, at most 18 digits, min at most max", () => {
  assert.equal(recipe.decimal("-0.000001", "0.000001").min, "-0.000001");
  assert.equal(recipe.decimal("999999999999999999", "999999999999999999").max, "999999999999999999");
  refused(() => recipe.decimal("1000000000000000000", "1000000000000000000"), /more than 18 digits/);
  refused(() => recipe.decimal("2.5", "2.49"), /above max/);
  for (const bad of ["1.", ".5", "+1", "1e3", "-0", "-0.00", "00.1", " 1"]) refused(() => recipe.decimal(bad, "2"), /canonical decimal/);
  refused(() => checkRecipe("r", { kind: "money", min: 1, max: "2", dist: "uniform" }), /canonical decimal/);
});

test("dates: from at most to, both within 100 years of the run's start", () => {
  assert.deepEqual(recipe.date(-MAX_RECIPE_DAYS, MAX_RECIPE_DAYS), { kind: "date", from: -MAX_RECIPE_DAYS, to: MAX_RECIPE_DAYS });
  refused(() => recipe.date(-MAX_RECIPE_DAYS - 1, 0), /from/);
  refused(() => recipe.instant(0, MAX_RECIPE_DAYS + 1), /to/);
  refused(() => recipe.date(1, 0), /after to/);
  refused(() => recipe.date(0.5, 1), /whole number/);
});

test("enum weights: whole, positive, each value once, within the limits", () => {
  refused(() => recipe.enum({}), /at least one/);
  refused(() => recipe.enum({ a: 0 }), /weights\/0/);
  refused(() => recipe.enum({ a: MAX_WEIGHT + 1 }), /weights\/0/);
  assert.equal(recipe.enum({ a: MAX_WEIGHT }).weights[0]?.[1], MAX_WEIGHT);
  refused(() => recipe.enum({ a: 1.5 }), /weights\/0/);
  const many = Object.fromEntries(Array.from({ length: MAX_ENUM_WEIGHTS + 1 }, (_, i) => [`v${i}`, 1]));
  refused(() => recipe.enum(many), /over 1000/);
  assert.equal(checkRecipe("r", { kind: "enum", weights: Object.entries(many).slice(0, MAX_ENUM_WEIGHTS) }).kind, "enum");
  refused(() => checkRecipe("r", { kind: "enum", weights: [["a", 1], ["a", 2]] }), /twice/);
  refused(() => checkRecipe("r", { kind: "enum", weights: [["a"]] }), /pair/);
  refused(() => checkRecipe("r", { kind: "enum", weights: { a: 1 } }), /at least one/);
});

test("text: a word count from 1 to the limit", () => {
  assert.equal(recipe.text(1, MAX_TEXT_WORDS).max, MAX_TEXT_WORDS);
  refused(() => recipe.text(0, 1), /min/);
  refused(() => recipe.text(1, MAX_TEXT_WORDS + 1), /max/);
  refused(() => recipe.text(5, 4), /above max/);
});

test("patterns: {n}, {n:W} with W from 1 to 20, doubled braces, within the length limit", () => {
  for (const ok of ["{n}", "SO-{n:1}", `{n:${MAX_PATTERN_WIDTH}}`, "{{literal}}", "plain", "x".repeat(MAX_PATTERN_CHARS)]) assert.equal(recipe.pattern(ok).pattern, ok);
  refused(() => recipe.pattern(""), /non-empty/);
  refused(() => recipe.pattern("x".repeat(MAX_PATTERN_CHARS + 1)), /over 500/);
  refused(() => recipe.pattern("{n:0}"), /width 0/);
  refused(() => recipe.pattern(`{n:${MAX_PATTERN_WIDTH + 1}}`), /width 21/);
  refused(() => recipe.pattern("{n:123}"), /unknown/);
  refused(() => recipe.pattern("{d}"), /unknown/);
  refused(() => recipe.pattern("{n"), /unknown/);
  refused(() => recipe.pattern("a}b"), /unpaired/);
});

test("fake, fn and pick: known kinds, function names, a distribution", () => {
  refused(() => recipe.fake("passport" as never), /fake kind/);
  refused(() => recipe.fn("not a name"), /function name/);
  refused(() => recipe.pick({ dist: "flat" as never }), /distribution/);
});

test("checkRecipe refuses what is not a recipe: kinds, unknown options, non-objects", () => {
  refused(() => checkRecipe("r", null), /must be an object/);
  refused(() => checkRecipe("r", [1]), /must be an object/);
  refused(() => checkRecipe("r", { kind: "uuid" }), /recipe kind/);
  refused(() => checkRecipe("r", { kind: "toString" }), /recipe kind/);
  refused(() => checkRecipe("r", { kind: "text", min: 1, max: 2, words: 3 }), /ZN-M295: r has an unknown option "words" of kind text/);
  refused(() => recipe.int(1, 2, { spread: 1 } as never), /ZN-M295: recipe\.int has an unknown option "spread"/);
  refused(() => recipe.text(1, 2, { dist: "zipf" } as never), /ZN-M295: recipe\.text has an unknown option "dist"\n {2}fix: use null$/);
  refused(() => recipe.text(1, 2, [] as never), /ZN-M295: recipe\.text is a list, not an object of options/);
});
