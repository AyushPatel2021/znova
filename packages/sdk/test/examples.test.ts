// The committed example builds (`spec/examples/*/dist`, `schema.lock.json`) are exactly what the build
// produces from their sources, built concurrently in dependency waves.

import assert from "node:assert/strict";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { build, copyExample, EXAMPLES, readJson, SPEC, withScratch } from "./helpers.ts";

test("every committed example manifest and lockfile is what the build produces, built concurrently", async () => {
  await withScratch(async (dir) => {
    const copies = EXAMPLES.map((name) => copyExample(name, dir));
    for (const copy of copies) rmSync(join(copy, "dist"), { recursive: true, force: true });
    // A module's glue is typed by its dependencies' built manifests, so the examples build in waves: every
    // module whose dependencies are built, at once. Builds share no state: a wave gives the same result as
    // one by one.
    const depends = new Map(EXAMPLES.map((name) => [name, (readJson(join(SPEC, "examples", name, "dist/manifest.json")) as { module: { depends?: string[] } }).module.depends ?? []]));
    const built = new Set<string>();
    const results = new Map<string, Awaited<ReturnType<typeof build>>>();
    let widest = 0;
    while (built.size < EXAMPLES.length) {
      const wave = EXAMPLES.filter((name) => !built.has(name) && (depends.get(name) ?? []).every((d) => built.has(d)));
      assert.ok(wave.length > 0, "the examples depend on each other in a cycle");
      widest = Math.max(widest, wave.length);
      const done = await Promise.all(wave.map((name) => build({ dir: join(dir, name), frozen: true })));
      wave.forEach((name, i) => {
        built.add(name);
        const result = done[i];
        if (result !== undefined) results.set(name, result);
      });
    }
    assert.ok(widest > 1, "some wave builds more than one module at once");
    for (const name of EXAMPLES) {
      const result = results.get(name);
      assert.ok(result !== undefined, name);
      assert.equal(result.lockChanged, false, `${name}: schema.lock.json is stale; run pnpm build:examples`);
      assert.equal(
        readFileSync(result.manifestPath, "utf8"),
        readFileSync(join(SPEC, "examples", name, "dist/manifest.json"), "utf8"),
        `${name}: dist/manifest.json is stale; run pnpm build:examples`,
      );
      const committed = join(SPEC, "examples", name, "dist/logic.js");
      assert.equal(result.logicPath !== undefined, existsSync(committed), `${name}: dist/logic.js is stale; run pnpm build:examples`);
      if (result.logicPath !== undefined) {
        assert.equal(readFileSync(result.logicPath, "utf8"), readFileSync(committed, "utf8"), `${name}: dist/logic.js is stale; run pnpm build:examples`);
      }
      const generators = join(SPEC, "examples", name, "dist/generators.json");
      assert.equal(result.generatorsPath !== undefined, existsSync(generators), `${name}: dist/generators.json is stale; run pnpm build:examples`);
      if (result.generatorsPath !== undefined) {
        assert.equal(readFileSync(result.generatorsPath, "utf8"), readFileSync(generators, "utf8"), `${name}: dist/generators.json is stale; run pnpm build:examples`);
      }
      const sources = join(SPEC, "examples", name, "dist/sources.json");
      assert.equal(result.sourcesPath !== undefined, existsSync(sources), `${name}: dist/sources.json is stale; run pnpm build:examples`);
      if (result.sourcesPath !== undefined) {
        assert.equal(readFileSync(result.sourcesPath, "utf8"), readFileSync(sources, "utf8"), `${name}: dist/sources.json is stale; run pnpm build:examples`);
      }
      const notice = join(SPEC, "examples", name, "dist/NOTICE");
      assert.equal(result.noticePath !== undefined, existsSync(notice), `${name}: dist/NOTICE is stale; run pnpm build:examples`);
      if (result.noticePath !== undefined) {
        assert.equal(readFileSync(result.noticePath, "utf8"), readFileSync(notice, "utf8"), `${name}: dist/NOTICE is stale; run pnpm build:examples`);
      }
    }
  });
});
