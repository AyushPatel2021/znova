// `disabled` in module.ts: switched-off files are not evaluated, keep their lockfile entries, and
// nothing enabled may refer to what they define.

import assert from "node:assert/strict";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { requireDisabled, requireNoDisabledReferences } from "../src/disabled.ts";
import { requireModelFiles } from "../src/load.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { defineModule } from "../src/module.ts";
import { build, copyExample, MODEL_TS, withScratch, writeModule } from "./helpers.ts";

const MODULE_OFF = (name: string, disabled: readonly string[], depends: readonly string[] = []): string =>
  `import { defineModule } from "@znova/sdk";\nexport default defineModule(${JSON.stringify({
    name,
    version: "0.1.0",
    framework: "^0.1",
    label: name,
    summary: `${name} test module`,
    depends,
    disabled,
  })});\n`;

const BROKEN = 'throw new Error("this file is being debugged");\n';

/** `crm:lead` referring to `crm:note` when `ref` is set. */
const LEAD = (ref: boolean): string =>
  `import { f, model } from "@znova/sdk";\nexport const M = model("crm:lead", { label: "L", help: "h", fields: { name: f.string("Name").help("x").pii(false)${
    ref ? ', note: f.ref("crm:note", "Note").help("Latest note")' : ""
  } } });\n`;

test("defineModule checks the disabled entries and sorts them", () => {
  const def = { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads" };
  assert.deepEqual(defineModule(def).disabled, []);
  assert.deepEqual(defineModule({ ...def, disabled: ["models/lead.ts", "logic/lead.ts"] }).disabled, ["logic/lead.ts", "models/lead.ts"]);
  assert.throws(() => defineModule({ ...def, disabled: ["reports/sheet.ts"] }), /ZN-M041: disabled of crm names "reports\/sheet\.ts", but reports\/ is not a folder the build loads/);
  assert.throws(() => defineModule({ ...def, disabled: ["models/Lead.ts"] }), /ZN-M041: [^]*not a snake_case \.ts file in models\/ or logic\/, or a view's \.vue file in views\//);
  // A view (decisions 4.2 part 11.3): views/<name>.vue, its name a view's file name, up to 70 bytes for a generated view's.
  assert.deepEqual(defineModule({ ...def, disabled: ["views/lead_board.vue"] }).disabled, ["views/lead_board.vue"]);
  assert.deepEqual(defineModule({ ...def, disabled: [`views/${"a".repeat(63)}_search.vue`] }).disabled, [`views/${"a".repeat(63)}_search.vue`]);
  for (const entry of ["views/order.ts", "views/Lead.vue", `views/${"a".repeat(64)}.vue`, `views/${"a".repeat(64)}_search.vue`, "views/lead__board.vue", "views/a/b.vue"]) {
    assert.throws(() => defineModule({ ...def, disabled: [entry] }), /ZN-M041: [^]*a view's \.vue file in views\//, entry);
  }
  assert.throws(() => defineModule({ ...def, disabled: ["models/../lead.ts"] }), /ZN-M041/);
  assert.throws(() => defineModule({ ...def, disabled: ["models/lead.ts", "models/lead.ts"] }), /ZN-M041: disabled of crm lists a file twice/);
  assert.throws(() => requireDisabled("crm", "models/lead.ts"), /ZN-M041: disabled of crm must be a list/);
  assert.throws(() => requireDisabled("crm", [3]), /ZN-M041: disabled of crm holds 3/);
});

test("a disabled model file is not evaluated and keeps its lockfile entry", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", []),
      "models/lead.ts": LEAD(false),
      "models/note.ts": MODEL_TS("crm:note", ["body", "author"]),
    });
    const first = await build({ dir: root });
    const lockText = readFileSync(first.lockPath, "utf8");

    writeFileSync(join(root, "models/note.ts"), BROKEN);
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["models/note.ts"]));
    const off = await build({ dir: root, frozen: true });
    assert.equal(off.lockChanged, false, "nothing the disabled file defined is retired");
    assert.equal(readFileSync(off.lockPath, "utf8"), lockText);
    assert.deepEqual(
      off.manifest.models?.map((m) => m.id),
      ["crm:lead"],
    );
    assert.deepEqual(off.manifest.module.disabled, ["models/note.ts"]);

    writeFileSync(join(root, "models/note.ts"), MODEL_TS("crm:note", ["body", "author"]));
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", []));
    const back = await build({ dir: root, frozen: true });
    assert.deepEqual(back.manifest, first.manifest, "re-enabled, the manifest is what it was");
  });
});

test("a typo in disabled names the files that exist", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", ["models/noet.ts"]),
      "models/lead.ts": LEAD(false),
      "models/note.ts": MODEL_TS("crm:note", ["body"]),
    });
    await assert.rejects(() => build({ dir: root }), /ZN-M041: disabled of crm names models\/noet\.ts, which is not a file of the module[^]*name one of: models\/lead\.ts, models\/note\.ts/);
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["logic/lead.ts"]));
    await assert.rejects(() => build({ dir: root }), /ZN-M041: [^]*\(no files in logic\/\)/);
  });
});

test("enabled definitions may not refer to a disabled model", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", []),
      "models/lead.ts": LEAD(true),
      "models/note.ts": MODEL_TS("crm:note", ["body"]),
    });
    await build({ dir: root });
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["models/note.ts"]));
    await assert.rejects(
      () => build({ dir: root }),
      /ZN-M042: enabled definitions of crm refer to what disabled files define:\n {2}- crm:lead\.note refers to crm:note[^]*take the file off disabled in module\.ts \(now: models\/note\.ts\)/,
    );
    const argument = `import { f, model } from "@znova/sdk";\nexport const M = model("crm:lead", { label: "L", help: "h", fields: { name: f.string("Name").help("x").pii(false) }, actions: { attach: { label: "Attach", help: "Attaches a note", ai: "never", params: { note: f.ref("crm:note", "Note").help("Note") }, run() {} } } });\n`;
    writeModule(root, { "models/lead.ts": argument });
    await assert.rejects(() => build({ dir: root }), /ZN-M042: [^]*argument note of action crm:lead\.attach refers to crm:note/);
  });
});

test("a disabled extension keeps its lockfile scope, and nothing enabled may use its fields", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"]) copyExample(name, dir);
    const sales = copyExample("sales", dir);
    const lockBefore = readFileSync(join(sales, "schema.lock.json"), "utf8");
    const moduleTs = readFileSync(join(sales, "module.ts"), "utf8");
    writeFileSync(join(sales, "module.ts"), moduleTs.replace('depends: ["base", "contacts"],', 'depends: ["base", "contacts"],\n  disabled: ["models/contacts_contact.ts"],'));
    writeFileSync(join(sales, "models/contacts_contact.ts"), BROKEN);
    // The order check reads customer.credit_limit, which only the switched-off file declares.
    await assert.rejects(() => build({ dir: sales }), /ZN-M049: checks\.within_credit_limit of sales:order \(through customer\) uses credit_limit/);

    const orderTs = readFileSync(join(sales, "models/order.ts"), "utf8");
    const check = /    \/\*\* The total may not exceed[^]*?message: "The total stays within the customer's credit limit",\n    \},\n/;
    assert.match(orderTs, check);
    writeFileSync(join(sales, "models/order.ts"), orderTs.replace(check, ""));
    // Its generator refers to the switched-off extension too (ZN-E509, as an enabled definition would, ZN-M042).
    await assert.rejects(() => build({ dir: sales }), /ZN-E509: extendGenerator contacts:contact: sales does not extend contacts:contact \(a file module\.ts disables extends nothing\)/);
    rmSync(join(sales, "generators/contacts_contact.ts"), { force: true });
    const off = await build({ dir: sales, frozen: true });
    assert.equal(off.manifest.extensions, undefined);
    assert.equal(readFileSync(join(sales, "schema.lock.json"), "utf8"), lockBefore);

    const withRule = readFileSync(join(sales, "models/order.ts"), "utf8").replace(
      "    rules: {\n",
      "    rules: {\n      big_customers: { roles: [\"user\"], ops: [\"read\"], where: (o) => o.customer.credit_limit.gt(0) },\n",
    );
    writeFileSync(join(sales, "models/order.ts"), withRule);
    await assert.rejects(() => build({ dir: sales }), /ZN-M042: [^]*record rule big_customers uses contacts:contact\.credit_limit/);
  });
});

test("a disabled logic file is not bundled; what enabled code needs from it must still exist", async () => {
  await withScratch(async (dir) => {
    // Since #400 only a schedule names a function of logic/.
    const roles = `import { defineRoles } from "@znova/sdk";\nexport default defineRoles({ user: { label: "User", help: "Works leads" } });\n`;
    const schedules = `import { defineSchedule } from "@znova/sdk";\nexport const s = defineSchedule({ name: "rescore", label: "Rescore", help: "Scores leads", cron: "0 2 * * *", function: "score", runAs: "crm:user" });\n`;
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", ["logic/scratch.ts"]),
      "models/lead.ts": MODEL_TS("crm:lead", ["name"]),
      "roles.ts": roles,
      "schedules.ts": schedules,
      "logic/lead.ts": "export function score(batch: { length: number }) {\n  return { cols: { score: new BigInt64Array(batch.length) } };\n}\n",
      "logic/scratch.ts": "enum Broken { A }\n",
    });
    const ok = await build({ dir: root });
    assert.deepEqual(ok.manifest.logic?.files, [{ path: "logic/lead.ts", line: 1 }]);
    assert.equal(readFileSync(join(root, "dist/logic.js"), "utf8").includes("Broken"), false, "a disabled logic file is not bundled");

    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["logic/lead.ts", "logic/scratch.ts"]));
    await assert.rejects(
      () => build({ dir: root }),
      /ZN-M039: crm names logic functions but has no logic\/\*\.ts files: score[^]*take their file off disabled in module\.ts \(now: logic\/lead\.ts, logic\/scratch\.ts\)/,
    );

    writeFileSync(join(root, "logic/lead.ts"), 'import { helper } from "./scratch.ts";\nexport function score() {\n  return helper();\n}\n');
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["logic/scratch.ts"]));
    await assert.rejects(() => build({ dir: root }), /ZN-M038: logic\/lead\.ts:1 imports from logic\/scratch\.ts, which module\.ts disables/);
  });
});

test("an import of a disabled file is refused, so the file is never evaluated", async () => {
  await withScratch(async (dir) => {
    copyExample("base", dir);
    const contacts = copyExample("contacts", dir);
    const moduleTs = readFileSync(join(contacts, "module.ts"), "utf8");
    writeFileSync(join(contacts, "module.ts"), moduleTs.replace('depends: ["base"],', 'depends: ["base"],\n  disabled: ["models/tag.ts"],'));
    writeFileSync(join(contacts, "models/tag.ts"), BROKEN);
    const schedules = (spelling: string): string =>
      `import { defineSchedule } from "@znova/sdk";\nimport { Tag } from ${JSON.stringify(spelling)};\n` +
      'export const tidy = defineSchedule({ name: "tidy_tags", label: "Tidy tags", help: "Tidies the tags", cron: "0 3 * * *", function: "tidy", runAs: "contacts:manager", model: Tag });\n';
    writeFileSync(join(contacts, "schedules.ts"), schedules("./models/tag.ts"));
    await assert.rejects(
      () => build({ dir: contacts }),
      /ZN-M042: schedules\.ts imports models\/tag\.ts, which module\.ts disables[^]*take models\/tag\.ts off disabled in module\.ts, or remove the import while it is off/,
    );
    // However the import is spelled, the resolved file decides.
    for (const spelling of ["./models/tag.ts?x", "./models//tag.ts", "./models/./tag.ts#y"]) {
      writeFileSync(join(contacts, "schedules.ts"), schedules(spelling));
      await assert.rejects(() => build({ dir: contacts }), /ZN-M042: schedules\.ts imports models\/tag\.ts, which module\.ts disables/, spelling);
    }
  });
});

test("definitions cannot empty the disabled list to have a disabled model retired", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", []),
      "models/lead.ts": LEAD(false),
      "models/note.ts": MODEL_TS("crm:note", ["body"]),
    });
    const first = await build({ dir: root });
    const lockText = readFileSync(first.lockPath, "utf8");
    writeFileSync(join(root, "module.ts"), MODULE_OFF("crm", ["models/note.ts"]));
    writeFileSync(join(root, "models/note.ts"), BROKEN);
    writeFileSync(join(root, "models/lead.ts"), `import m from "../module.ts";\n(m.disabled as string[]).length = 0;\n${LEAD(false)}`);
    await assert.rejects(() => build({ dir: root }), /ZN-M036/);
    assert.equal(readFileSync(join(root, "schema.lock.json"), "utf8"), lockText, "the lockfile is untouched");
  });
});

test("the parent refuses a template that lost a model file which is not disabled", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "models/lead.ts": "", "models/note.ts": "", "models/contacts_contact.ts": "", "tests/models/lead.test.ts": "" });
    const template = { name: "crm", models: [{ id: "crm:lead" }], extensions: [{ target: "contacts:contact" }], disabled: [] as string[] };
    assert.throws(() => requireModelFiles(root, template), /ZN-M036: the sandbox reported no definition for models\/note\.ts, which module\.ts does not disable/);
    requireModelFiles(root, { ...template, disabled: ["models/note.ts"] });
    requireModelFiles(join(dir, "empty"), template);
  });
});

test("a disabled extension follows its owner's rename through the owner's stable key", async () => {
  await withScratch(async (dir) => {
    const crm = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_OFF("crm", []),
      "models/lead.ts": MODEL_TS("crm:lead", ["name"]),
    });
    await build({ dir: crm });
    const extension = (target: string): string =>
      `import { extend, f } from "@znova/sdk";\nexport const E = extend(${JSON.stringify(target)}, { fields: { note: f.string("Note").help("x").pii(false), memo: f.string("Memo").help("x").pii(false) } });\n`;
    const ext = writeModule(join(dir, "ext"), {
      "module.ts": MODULE_OFF("ext", [], ["crm"]),
      "models/crm_lead.ts": extension("crm:lead"),
    });
    const first = await build({ dir: ext });
    assert.deepEqual(first.lock.extensions[0]?.fields, { note: 1, memo: 2 });

    // The owner renames its model; the extending module renames its file along and switches it off.
    rmSync(join(crm, "models/lead.ts"), { recursive: true, force: true });
    writeModule(crm, { "models/deal.ts": MODEL_TS("crm:deal", ["name"]) });
    await build({ dir: crm, decisions: { renames: new Map([["crm:lead", "crm:deal"]]), retires: new Set() } });
    rmSync(join(ext, "models/crm_lead.ts"), { recursive: true, force: true });
    writeModule(ext, { "models/crm_deal.ts": BROKEN, "module.ts": MODULE_OFF("ext", ["models/crm_deal.ts"], ["crm"]) });
    const off = await build({ dir: ext });
    assert.deepEqual(
      off.lock.extensions.map((e) => ({ target: e.target, fields: e.fields, retired: e.retired_fields })),
      [{ target: "crm:deal", fields: { note: 1, memo: 2 }, retired: [] }],
      "kept, not retired, and its informative target follows the owner",
    );
    assert.equal(off.manifest.extensions, undefined);

    // Switched back on under the new name: the same ids, nothing renumbered.
    writeModule(ext, { "models/crm_deal.ts": extension("crm:deal"), "module.ts": MODULE_OFF("ext", [], ["crm"]) });
    const back = await build({ dir: ext, frozen: true });
    assert.deepEqual(back.manifest.extensions?.[0]?.fields.map((f) => [f.name, f.stable_id]), [["note", 1], ["memo", 2]]);
  });
});

test("a caller check reaching a disabled extension's field is refused like a where check", () => {
  // A hand-built manifest: model() refuses a path through a reference in a caller check first (ZN-M200), so
  // only a manifest built another way reaches this, and the refusal must hold there too.
  const field = (name: string, type: object): object => ({ name, stable_id: 1, label: name, help: "h", type });
  const manifest = (filter: unknown): ManifestJson =>
    ({
      format: 1,
      module: { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads", depends: ["contacts"] },
      models: [
        {
          id: "crm:lead",
          stable_id: 1,
          label: "Lead",
          help: "h",
          fields: [field("contact", { kind: "ref", target: "contacts:contact" }), field("owner", { kind: "int" })],
          constraints: [{ kind: "caller", name: "mine", filter, message: "Not yours" }],
        },
      ],
    }) as ManifestJson;
  const kept = { models: [], extensions: [{ module: "contacts", model: 1, target: "contacts:contact", fields: ["rank"] }] };
  assert.throws(
    () => requireNoDisabledReferences(manifest({ or: [["contact.rank", "=", 1], ["owner", "=", { $ctx: "user" }]] }), ["models/contacts_contact.ts"], kept),
    /ZN-M042: [^]*caller check mine of crm:lead uses contacts:contact\.rank/,
  );
  // A caller check on the row's own fields reaches nothing switched off.
  requireNoDisabledReferences(manifest(["owner", "=", { $ctx: "user" }]), ["models/contacts_contact.ts"], kept);
});
