// The lockfile a build writes (`schema.lock.json`, decisions 5): a first build writes it, `--frozen`
// refuses to change it, and a rename needs a decision that keeps the stable id.

import assert from "node:assert/strict";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { parseArgs } from "../src/cli/build.ts";
import { build, MODEL_TS, MODULE_TS, readJson, withScratch, writeModule } from "./helpers.ts";

test("a first build writes the lockfile; --frozen refuses to", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name"]) });
    await assert.rejects(() => build({ dir: root, frozen: true }), /ZN-M030: schema\.lock\.json of crm is out of date: new crm:lead/);
    const first = await build({ dir: root });
    assert.equal(first.lockChanged, true);
    assert.deepEqual(readJson(first.lockPath), first.lock);
    const second = await build({ dir: root, frozen: true });
    assert.equal(second.lockChanged, false);
  });
});

test("a rename needs a decision, and the decision keeps the stable id", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name", "fee"]) });
    await build({ dir: root });
    writeFileSync(join(root, "models/lead.ts"), MODEL_TS("crm:lead", ["name", "amount"]));
    await assert.rejects(() => build({ dir: root }), /ZN-M031: [^]*--rename crm:lead\.fee=crm:lead\.amount/);
    const args = parseArgs([root, "--rename", "crm:lead.fee=amount"]);
    assert.ok(args !== undefined);
    const result = await build({ dir: root, decisions: args.decisions });
    const fields = result.manifest.models?.[0]?.fields.map((field) => [field.name, field.stable_id]);
    assert.deepEqual(fields, [
      ["name", 1],
      ["amount", 2],
    ]);
  });
});
