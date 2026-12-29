// The module folder's layout and the rules between modules: a module.ts, one model per file under its
// name, ids in the module's namespace, and every model reached through a declared dependency (ZN-M121,
// ZN-M035).

import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { build, copyExample, MODEL_TS, MODULE_TS, SPEC, withScratch, writeModule } from "./helpers.ts";

test("module layout and cross-module rules are enforced", async () => {
  await withScratch(async (dir) => {
    const ext = `import { extend, f } from "@znova/sdk";\nexport const E = extend("contacts:contact", { fields: { x: f.int("X").help("x") } });\n`;
    const ref = `import { f, model } from "@znova/sdk";\nexport const M = model("crm:lead", { label: "L", help: "h", fields: { customer: f.ref("contacts:contact", "Customer").help("x") } });\n`;
    const param = `import { f, model } from "@znova/sdk";\nexport const M = model("crm:lead", { label: "L", help: "h", fields: { name: f.string("Name").help("x").pii(false) }, actions: { assign: { label: "Assign", help: "Assigns", ai: "never", params: { customer: f.ref("contacts:contact", "Customer").help("x") }, run() {} } } });\n`;
    // A security.ts as modules wrote it before #400: it imports names the SDK no longer has, and the refusal comes first.
    const SECURITY_TS = `import { allow, defineRole, defineSecurity, rule } from "@znova/sdk";\nimport { M } from "./models/lead.ts";\nexport const User = defineRole("crm:user", { label: "User", help: "Works leads" });\nexport default defineSecurity({ roles: [User], access: [allow(M, User, { read: true })], rules: [rule(M, { name: "hidden", ops: { read: true }, filter: { and: [] } as never })] });\n`;
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["no-module", { "models/lead.ts": MODEL_TS("crm:lead", ["name"]) }, /has no module\.ts/],
      ["bad-default", { "module.ts": "export default 1;\n" }, /module\.ts has no default export of a module definition/],
      ["file-name", { "module.ts": MODULE_TS("crm"), "models/leads.ts": MODEL_TS("crm:lead", ["name"]) }, /move it to models\/lead\.ts/],
      ["two-per-file", { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${MODEL_TS("crm:lead", ["name"])}export const N = M;\nexport const O = { ...M };\n` }, /exports 2 model definitions/],
      ["foreign-id", { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("sales:lead", ["name"]) }, /model sales:lead must be named crm:<entity>/],
      ["no-depends-ext", { "module.ts": MODULE_TS("crm"), "models/contacts_contact.ts": ext }, /extended model contacts:contact belongs to module contacts, which crm does not depend on/],
      ["no-depends-ref", { "module.ts": MODULE_TS("crm"), "models/lead.ts": ref }, /target of crm:lead\.customer contacts:contact belongs to module contacts/],
      ["no-depends-param", { "module.ts": MODULE_TS("crm"), "models/lead.ts": param }, /target of argument customer of action crm:lead\.assign contacts:contact belongs to module contacts, which crm does not depend on/],
      // Retired with defineSecurity (#400): refused, never skipped, since a skipped restrict rule would widen access.
      ["security-file", { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name"]), "security.ts": SECURITY_TS }, /ZN-M047: module crm has a security\.ts, which the build no longer reads\n {2}fix: declare the roles in roles\.ts with defineRoles/],
    ];
    for (const [name, files, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name), files) }), message, name);
    }
    // A dependency must be built beside the module or on the module path; an extension needs its owner's lockfile.
    const lonely = writeModule(join(dir, "alone", "crm"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": ext });
    await assert.rejects(() => build({ dir: lonely }), /ZN-M121: module crm depends on contacts, which is neither among the folders being built nor built on the module path/);
    mkdirSync(join(dir, "alone", "contacts", "dist"), { recursive: true });
    writeFileSync(join(dir, "alone", "contacts", "dist", "manifest.json"), readFileSync(join(SPEC, "examples", "contacts", "dist", "manifest.json")));
    await assert.rejects(() => build({ dir: lonely }), /ZN-M035: no schema\.lock\.json for module contacts/);
    copyExample("contacts", dir);
    const nobody = ext.replace("contacts:contact", "contacts:nobody");
    const missing = writeModule(join(dir, "missing"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_nobody.ts": nobody });
    await assert.rejects(() => build({ dir: missing }), /ZN-M035: contacts:nobody is not a model in .*contacts\/schema\.lock\.json/);
    const viaPath = await build({ dir: lonely, modulePath: [dir] });
    assert.deepEqual(viaPath.lock.extensions, [{ module: "contacts", model: 1, target: "contacts:contact", fields: { x: 1 }, retired_fields: [] }]);
    const ok = writeModule(join(dir, "ok"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": ext, "models/lead.ts": ref });
    const result = await build({ dir: ok });
    assert.deepEqual(result.manifest.extensions?.[0]?.fields[0]?.stable_id, 1);
  });
});
