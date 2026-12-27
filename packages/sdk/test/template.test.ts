import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { EMPTY_LOCK, reconcile } from "../src/lock.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { checkManifest, currentOf, numberTemplate, readTemplate } from "../src/template.ts";
import { readJson, SPEC } from "./helpers.ts";

const header = { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads" };
const field = (name: string) => ({ name, stable_id: 0, label: name, help: "h", type: { kind: "int" } });
const template = (extra: Record<string, unknown> = {}) => ({ format: 1, module: header, models: [{ id: "crm:lead", stable_id: 0, label: "L", help: "h", fields: [field("constructor"), field("to_string")] }], ...extra });
const none = { renames: new Map<string, string>(), retires: new Set<string>() };

test("the template from the sandbox is checked before it is used", () => {
  const bad: readonly [unknown, RegExp][] = [
    [JSON.parse('{"format": 1, "module": {"name": "crm", "__proto__": {"x": 1}}}'), /ZN-M036: .*key "__proto__" at \/module\/__proto__/],
    [template({ module: { ...header, depends: ["crm"] } }), /depends on itself/],
    [template({ module: { ...header, depends: ["base", "base"] } }), /lists a module twice/],
    [template({ models: [{ id: "sales:order", fields: [] }] }), /outside crm and its dependencies/],
    [template({ models: [{ id: "crm:lead", fields: [field("a"), field("a")] }] }), /crm:lead\.a appears twice/],
    [template({ models: [{ id: "crm:lead", fields: [field("Bad")] }] }), /fields\/0\.name is "Bad"/],
    [template({ extensions: [{ target: "contacts:contact", fields: [] }] }), /outside crm and its dependencies/],
    // What a tampered sandbox could report: each is refused by the parent on its own.
    [template({ roles: [{ id: "base:admin", label: "A", help: "h" }] }), /roles\/0\.id base:admin must be named crm:<role>/],
    [template({ roles: [{ id: "crm:user", label: "U", help: "h", implies: ["base:admin"] }] }), /roles\/0\.implies\/0 base:admin is outside crm/],
    [template({ access: [{ model: "base:user", role: "crm:user", read: true }] }), /access\/0\.model base:user is outside crm/],
    [template({ access: [{ model: "crm:lead", role: "base:admin", read: true }] }), /access\/0\.role base:admin is outside crm/],
    [template({ rules: [{ name: "r", model: "base:user", filter: { and: [] }, ops: { read: true } }] }), /rules\/0\.model base:user is outside crm/],
    [template({ rules: [{ name: "r", model: "crm:lead", roles: ["sales:user"], filter: { and: [] }, ops: { read: true } }] }), /rules\/0\.roles\/0 sales:user is outside crm/],
    [template({ models: [{ id: "crm:lead", fields: [{ ...field("owner"), type: { kind: "ref", target: "base:user" } }] }] }), /type\.target base:user is outside crm/],
    [template({ models: [{ id: "crm:lead", fields: [{ ...field("tags"), type: { kind: "ref_many", target: "tags:tag" } }] }] }), /type\.target tags:tag is outside crm/],
    [template({ models: [{ id: "crm:lead", fields: [{ ...field("lines"), type: { kind: "children", target: "sales:line", inverse: "lead" } }] }] }), /type\.target sales:line is outside crm/],
    [
      template({ models: [{ id: "crm:lead", fields: [], actions: [{ name: "a", params: [{ name: "who", type: { kind: "ref", target: "base:user" } }] }] }] }),
      /models\/0\.actions\/0\.params\/0\.type\.target base:user is outside crm/,
    ],
    // Template files are the build's to read: a sandbox reporting them, or a foreign report role, is refused.
    [template({ partials: [{ id: "crm:card", source: "<z-partial of=\"crm:lead\"></z-partial>" }] }), /partials is written by the build, not by definitions/],
    [template({ patches: [] }), /patches is written by the build, not by definitions/],
    [template({ views: [{ id: "crm:lead_list", kind: "list", model: "crm:lead", group_by: ["stage"] }] }), /views is written by the build, not by definitions/],
    [template({ reports: [{ id: "crm:sheet", model: "crm:lead", roles: ["base:admin"] }] }), /reports\/0\.roles\/0 base:admin is outside crm/],
    [template({ mails: [{ id: "crm:hello", model: "crm:lead", roles: ["crm:user"], customize: ["base:admin"] }] }), /mails\/0\.customize\/0 base:admin is outside crm/],
    // A tampered `module.disabled`: unsorted, malformed, or not matching what was loaded.
    [template({ module: { ...header, disabled: ["models/b.ts", "models/a.ts"] } }), /ZN-M036: [^]*module\.disabled is not sorted/],
    [template({ module: { ...header, disabled: ["views/a.ts"] } }), /ZN-M041/],
    [template({ module: { ...header, disabled: ["models/lead.ts"] } }), /ZN-M036: [^]*crm:lead comes from a disabled file/],
    [
      template({ module: { ...header, depends: ["contacts"], disabled: ["models/contacts_contact.ts"] }, extensions: [{ target: "contacts:contact", fields: [field("rank")] }] }),
      /ZN-M036: [^]*the extension of contacts:contact comes from a disabled file/,
    ],
  ];
  for (const [value, message] of bad) {
    assert.throws(() => readTemplate(value), message);
  }
  // The same references are fine once the module depends on their owners.
  readTemplate(
    template({
      module: { ...header, depends: ["base"] },
      roles: [{ id: "crm:user", label: "U", help: "h", implies: ["base:admin"] }],
      access: [{ model: "base:user", role: "crm:user", read: true }],
    }),
  );
});

test("inherited names never stand in for stable ids", () => {
  const read = readTemplate(template());
  const { lock } = reconcile(EMPTY_LOCK, currentOf(read, new Map()), none);
  assert.deepEqual(lock.models["crm:lead"]?.fields, { constructor: 1, to_string: 2 });
  const manifest = numberTemplate(read, lock, new Map());
  assert.deepEqual(
    manifest.models?.[0]?.fields.map((f) => f.stable_id),
    [1, 2],
  );
  // A lockfile without the field must fail, not pick up Object.prototype.constructor.
  const stale = { ...lock, models: { "crm:lead": { id: 1, fields: { to_string: 2 }, retired_fields: [] } } };
  assert.throws(() => numberTemplate(readTemplate(template()), stale, new Map()), /ZN-M030: crm:lead\.constructor has no stable id/);
});

test("the finished manifest must match @znova/sdk/manifest.schema.json", () => {
  const good = readJson(join(SPEC, "examples", "sales", "dist/manifest.json")) as ManifestJson;
  checkManifest(good);
  const bad: readonly unknown[] = [
    { ...good, extra: true },
    { ...good, module: { ...good.module, constructor: "x" } },
    { ...good, models: [{ ...good.models?.[0], stable_id: 0 }] },
    { ...good, models: [{ ...good.models?.[0], fields: [{ ...field("x"), stable_id: 1, toString: 1 }] }] },
  ];
  for (const value of bad) {
    assert.throws(() => checkManifest(value as ManifestJson), /ZN-M036: the definitions produced a manifest that does not match/);
  }
});

test("a caller check is a constraint the manifest schema takes, with exactly its keys", () => {
  const contacts = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as ManifestJson;
  const contact = contacts.models?.find((m) => m.id === "contacts:contact");
  const caller = contact?.constraints?.find((c) => c.kind === "caller");
  assert.deepEqual(caller && Object.keys(caller), ["kind", "name", "filter", "message", "field"]);
  checkManifest(contacts);
  const withCaller = (c: object): ManifestJson => ({ ...contacts, models: contacts.models?.map((m) => (m === contact ? { ...m, constraints: [c] } : m)) }) as ManifestJson;
  const { field: _field, ...bare } = caller ?? {};
  checkManifest(withCaller(bare));
  for (const bad of [{ ...bare, depends: ["company"] }, { ...bare, field: 3 }, { kind: "caller", name: "x", message: "m" }]) {
    assert.throws(() => checkManifest(withCaller(bad)), /ZN-M036: the definitions produced a manifest that does not match/);
  }
});
