// The SDK ships the JSON schemas it checks every manifest against in its own `schema/` folder (decisions 4
// "Modules", #340): copies of the repository's `spec/*.schema.json`, the source both sides read (zn-engine's
// contract test reads spec/). These tests fail when a copy differs from its source, so the two never drift;
// `tools/check_repo.py` holds the same rule for the files staged in a commit.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { checkManifest, SCHEMAS } from "../src/template.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { readJson, REPO, SPEC } from "./helpers.ts";

const schemaNames = (dir: string): string[] => readdirSync(dir).filter((n) => n.endsWith(".schema.json")).sort();

test("the SDK's schema/ holds exactly spec/'s JSON schemas, byte for byte", () => {
  assert.equal(SCHEMAS, `${join(REPO, "packages", "sdk", "schema")}/`, "the build reads the SDK's own folder");
  assert.equal(fileURLToPath(import.meta.resolve("@znova/sdk/manifest.schema.json")), join(SCHEMAS, "manifest.schema.json"), "the package exports it");
  const names = schemaNames(SPEC);
  assert.ok(names.includes("manifest.schema.json") && names.includes("filter-ast.schema.json"), names.join(", "));
  assert.deepEqual(schemaNames(SCHEMAS), names, "copy every spec/*.schema.json into packages/sdk/schema/, and no other schema");
  assert.deepEqual(readdirSync(SCHEMAS).sort(), names, "packages/sdk/schema/ holds the schemas only");
  for (const name of names) {
    assert.ok(readFileSync(join(SCHEMAS, name), "utf8") === readFileSync(join(SPEC, name), "utf8"), `packages/sdk/schema/${name} differs from spec/${name}: copy it again (cp spec/${name} packages/sdk/schema/)`);
  }
});

test("the build checks a manifest against the bundled schemas", () => {
  const manifest = readJson(join(SPEC, "examples", "sales", "dist", "manifest.json")) as ManifestJson;
  checkManifest(manifest);
  assert.throws(() => checkManifest({ ...manifest, unknown_key: 1 } as unknown as ManifestJson), /ZN-M\d+: the definitions produced a manifest that does not match @znova\/sdk\/manifest\.schema\.json/);
});
