// The generator vectors (spec/vectors/generate.json, written by tools/generate_vectors.py from its own Python
// implementation): the one exact specification of volume generator values (decisions 7.26 part 5,
// "Determinism"). The SDK's counter-based generator, catalogue and value function give every value exactly; the
// Rust value function `zn generate` runs is held to the same file.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import * as catalogue from "../src/generate-catalogue.ts";
import { draw, mix64, rowSeed, streamKey, text64 } from "../src/generate-counter.ts";
import type { Dist } from "../src/generate-counter.ts";
import { checkRecipe, type RecipeJson } from "../src/generate-recipe.ts";
import { childCount, type GeneratedValue, generateValue, trashedAt } from "../src/generate-value.ts";
import { REPO, SPEC } from "./helpers.ts";

interface Vectors {
  readonly description: string;
  readonly catalogue: Readonly<Record<string, readonly string[] | string>>;
  readonly text64: readonly { readonly text: string; readonly hash: string }[];
  readonly mix64: readonly { readonly x: string; readonly mix: string }[];
  readonly streams: readonly {
    readonly seed: string;
    readonly model: string;
    readonly field: string;
    readonly key: string;
    readonly rows: readonly { readonly index: string; readonly seed: string; readonly draws: readonly string[] }[];
  }[];
  readonly values: readonly {
    readonly seed: string;
    readonly model: string;
    readonly field: string;
    readonly recipe: RecipeJson;
    readonly start?: string;
    readonly scale?: number;
    readonly targets?: string;
    readonly items: readonly (readonly [string, GeneratedValue])[];
  }[];
  readonly children: readonly { readonly seed: string; readonly model: string; readonly field: string; readonly min: number; readonly max: number; readonly dist: Dist; readonly items: readonly (readonly [string, string])[] }[];
  readonly trashed: readonly { readonly seed: string; readonly model: string; readonly share_bp: number; readonly items: readonly (readonly [string, boolean])[] }[];
}

const FILE = join(SPEC, "vectors/generate.json");
const vectors = JSON.parse(readFileSync(FILE, "utf8")) as Vectors;
const where = (c: unknown): string => JSON.stringify(c).slice(0, 300);

test("the committed vectors are exactly what the generator writes", () => {
  const generated = execFileSync("python3", ["-I", join(REPO, "tools/generate_vectors.py"), "--stdout"], { encoding: "utf8" });
  assert.ok(generated === readFileSync(FILE, "utf8"), "spec/vectors/generate.json differs from tools/generate_vectors.py --stdout: run python3 tools/generate_vectors.py");
});

test("the vector file covers every recipe kind, distribution and fake kind", () => {
  const kinds = new Set(vectors.values.map((c) => c.recipe.kind));
  for (const kind of ["int", "decimal", "money", "date", "instant", "enum", "bool", "text", "pick", "pattern", "fake"]) assert.ok(kinds.has(kind as RecipeJson["kind"]), kind);
  const dists = new Set(vectors.values.flatMap((c) => ("dist" in c.recipe ? [c.recipe.dist] : [])));
  assert.deepEqual([...dists].sort(), ["normal", "uniform", "zipf"]);
  const fakes = new Set(vectors.values.flatMap((c) => (c.recipe.kind === "fake" ? [c.recipe.fake] : [])));
  assert.deepEqual([...fakes].sort(), [...catalogue.FAKE_KINDS].sort());
  assert.ok(vectors.values.some((c) => c.items.some(([, v]) => v === null)), "a null share shows");
  assert.ok(vectors.streams.length >= 10 && vectors.children.length >= 3 && vectors.trashed.length >= 3);
});

test("the catalogue lists are the specification's, in order", () => {
  const lists: Readonly<Record<string, readonly string[]>> = {
    words: catalogue.WORDS,
    given: catalogue.GIVEN,
    family: catalogue.FAMILY,
    streets: catalogue.STREETS,
    street_suffixes: catalogue.STREET_SUFFIXES,
    cities: catalogue.CITIES,
    companies: catalogue.COMPANIES,
    company_suffixes: catalogue.COMPANY_SUFFIXES,
    area_codes: catalogue.AREA_CODES,
  };
  assert.deepEqual(Object.keys(vectors.catalogue).sort(), [...Object.keys(lists), "email_domain"].sort());
  for (const [name, list] of Object.entries(lists)) assert.deepEqual(list, vectors.catalogue[name], name);
  assert.equal(vectors.catalogue["email_domain"], catalogue.EMAIL_DOMAIN);
});

test("text64 and mix64 give every vector", () => {
  for (const c of vectors.text64) assert.equal(text64(c.text), BigInt(c.hash), where(c));
  for (const c of vectors.mix64) assert.equal(mix64(BigInt(c.x)), BigInt(c.mix), where(c));
});

test("stream keys, row seeds and draws give every vector", () => {
  for (const c of vectors.streams) {
    const key = streamKey(BigInt(c.seed), c.model, c.field);
    assert.equal(key, BigInt(c.key), where(c));
    for (const r of c.rows) {
      const seed = rowSeed(key, BigInt(r.index));
      assert.equal(seed, BigInt(r.seed), where(r));
      assert.deepEqual(
        r.draws.map((_, j) => draw(seed, j)),
        r.draws.map((d) => BigInt(d)),
        where(r),
      );
    }
  }
});

test("every recipe vector gives its values, and every vector recipe is a valid recipe", () => {
  for (const c of vectors.values) {
    assert.deepEqual(checkRecipe("vector", c.recipe), c.recipe, where(c));
    for (const [index, expect] of c.items) {
      const got = generateValue(c.recipe, {
        seed: BigInt(c.seed),
        model: c.model,
        field: c.field,
        index: BigInt(index),
        ...(c.start === undefined ? {} : { start: c.start }),
        ...(c.scale === undefined ? {} : { scale: c.scale }),
        ...(c.targets === undefined ? {} : { targets: BigInt(c.targets) }),
      });
      assert.equal(got, expect, `${where(c.recipe)} at ${index}`);
    }
  }
});

test("child counts and trashed shares give every vector", () => {
  for (const c of vectors.children) {
    for (const [index, expect] of c.items) assert.equal(childCount(c, BigInt(c.seed), c.model, c.field, BigInt(index)), BigInt(expect), `${where(c)} at ${index}`);
  }
  for (const c of vectors.trashed) {
    for (const [index, expect] of c.items) assert.equal(trashedAt(c.share_bp, BigInt(c.seed), c.model, BigInt(index)), expect, `${where(c)} at ${index}`);
  }
});
