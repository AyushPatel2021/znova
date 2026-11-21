import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { build } from "../src/build.ts";
import { copyExample, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const EXT = `import { extendModel, f } from "@znova/sdk";\nexport const E = extendModel("contacts:contact", { fields: { credit: f.int({ help: "x" }) } });\n`;

/** A contacts lockfile in which contacts:contact has stable id `id`. */
function contactsLock(id: number): string {
  return `${JSON.stringify({ format: 1, models: { "contacts:contact": { id, fields: {}, retired_fields: [] } }, retired_models: [], extensions: [] }, null, 2)}\n`;
}

test("owner lockfiles on the module path must agree, so a stale copy cannot shadow the real one", async () => {
  await withScratch(async (dir) => {
    copyExample("contacts", dir);
    const crm = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": EXT });
    mkdirSync(join(dir, "other", "contacts"), { recursive: true });

    // A second copy that agrees is fine.
    writeFileSync(join(dir, "other", "contacts", "schema.lock.json"), readFileSync(join(dir, "contacts", "schema.lock.json"), "utf8"));
    const agreed = await build({ dir: crm, modulePath: [dir, join(dir, "other")] });
    assert.deepEqual(agreed.lock.extensions[0]?.model, 1);

    // A second copy that disagrees is refused, whichever comes first.
    writeFileSync(join(dir, "other", "contacts", "schema.lock.json"), contactsLock(9));
    for (const modulePath of [
      [dir, join(dir, "other")],
      [join(dir, "other"), dir],
    ]) {
      await assert.rejects(() => build({ dir: crm, modulePath }), /ZN-M035: the module path holds disagreeing lockfiles for contacts: .*id 1.*id 9|ZN-M035: the module path holds disagreeing lockfiles for contacts: .*id 9.*id 1/);
    }
  });
});

test("relative module path entries are taken from the module folder, not the working directory", async () => {
  await withScratch(async (dir) => {
    mkdirSync(join(dir, "elsewhere", "contacts"), { recursive: true });
    writeFileSync(join(dir, "elsewhere", "contacts", "schema.lock.json"), contactsLock(4));
    const crm = writeModule(join(dir, "apps", "crm"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": EXT });
    const result = await build({ dir: crm, modulePath: ["../../elsewhere"] });
    assert.deepEqual(result.lock.extensions, [{ module: "contacts", model: 4, target: "contacts:contact", fields: { credit: 1 }, retired_fields: [] }]);
  });
});

test("the owner replacing an extended model is never silent", async () => {
  await withScratch(async (dir) => {
    mkdirSync(join(dir, "contacts"), { recursive: true });
    writeFileSync(join(dir, "contacts", "schema.lock.json"), contactsLock(1));
    const crm = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": EXT });
    await build({ dir: crm });
    writeFileSync(join(dir, "contacts", "schema.lock.json"), contactsLock(2));
    await assert.rejects(() => build({ dir: crm }), /ZN-M031: contacts:contact is now model 2 of contacts/);
  });
});
