import assert from "node:assert/strict";
import { test } from "node:test";

import { allow, and, check, cond, ctx, defineModel, defineModule, defineRole, defineSecurity, extendModel, f, type Fields, modelRef, not, rule, unique } from "../src/index.ts";

test("field builders write the manifest type and only the options that were set", () => {
  assert.deepEqual(f.string({ help: "Name", pii: true, max: 80, required: true }), {
    type: { kind: "string", max: 80 },
    help: "Name",
    required: true,
    pii: true,
  });
  assert.deepEqual(f.ref({ help: "Owner", target: "base:user", onDelete: "restrict" }).type, { kind: "ref", target: "base:user" });
  assert.deepEqual(f.ref({ help: "Owner", target: "base:user", onDelete: "cascade" }).type, { kind: "ref", target: "base:user", on_delete: "cascade" });
  assert.deepEqual(f.file({ help: "Scan", pii: false, mime: [] }).type, { kind: "file" });
  assert.deepEqual(f.enum({ help: "State", values: { new: "New", won: "Won" } }).type, {
    kind: "enum",
    values: [
      { key: "new", label: "New" },
      { key: "won", label: "Won" },
    ],
  });
  assert.deepEqual(f.int({ help: "Count", required: false, compute: { function: "count", depends: [] } }), {
    type: { kind: "int" },
    help: "Count",
    compute: { function: "count", depends: [] },
  });
});

test("field builders reject what the engine would refuse", () => {
  const cases: readonly [() => unknown, RegExp][] = [
    [() => f.string({ help: " ", pii: false }), /field help must be a non-empty string/],
    [() => f.string({ help: "x", pii: false, max: 0 }), /string max must be a whole number/],
    [() => f.decimal({ help: "x", precision: 10, scale: 11 }), /decimal scale must be from 0 to the precision/],
    [() => f.decimal({ help: "x", precision: 10, scale: 2, default: "1,5" }), /does not fit a field of kind decimal/],
    [() => f.int({ help: "x", default: 1.5 }), /does not fit a field of kind int/],
    [() => f.date({ help: "x", pii: false, default: "31/01/2026" }), /does not fit a field of kind date/],
    [() => f.json({ help: "x", pii: false, default: null }), /null means no default/],
    [() => f.enum({ help: "x", values: { "Bad Key": "B" } }), /enum key "Bad Key" is not snake_case/],
    [() => f.enum({ help: "x", values: {} }), /at least one value/],
    [() => f.ref({ help: "x", target: "contact" }), /is not a model id/],
    [() => f.children({ help: "x", target: "a:b", inverse: "Parent" }), /not snake_case/],
  ];
  for (const [fn, message] of cases) {
    assert.throws(fn, message);
  }
});

test("defineModel checks names, money currencies and the options against its fields", () => {
  const fields = { name: f.string({ help: "x", pii: false }) };
  const any = defineModel as unknown as (id: string, def: object, options?: object) => unknown;
  const cases: readonly [() => unknown, RegExp][] = [
    [() => any("crm", { label: "L", help: "h", fields }), /is not a model id/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { id: f.int({ help: "x" }) } }), /uses a system column name/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { Name: f.int({ help: "x" }) } }), /not snake_case/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { fee: f.money({ help: "x", currency: "currency" }) } }), /not a reference field of crm:lead/],
    [() => any("crm:lead", { label: "L", help: "h", fields }, { display: "title" }), /display of crm:lead names unknown field "title"/],
    [() => any("crm:lead", { label: "L", help: "h", fields }, { capabilities: { embed: ["owner.name"] } }), /unknown field "owner"/],
    [
      () => any("crm:lead", { label: "L", help: "h", fields }, { constraints: [unique("u", ["name"], "m"), unique("u", ["name"], "m")] }),
      /declares constraint u twice/,
    ],
    [() => extendModel("contacts:contact", { fields: {} }), /adds no fields/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { fee__amount: f.int({ help: "x" }) } }), /field of crm:lead "fee__amount" contains "__"/],
    [() => any("crm:lead__line", { label: "L", help: "h", fields }), /model id "crm:lead__line" contains "__"/],
    [() => f.ref({ help: "x", target: "base:user__role" }), /reference target "base:user__role" contains "__"/],
    [() => f.children({ help: "x", target: "a:b", inverse: "lead__x" }), /children inverse "lead__x" contains "__"/],
    [() => f.money({ help: "x", currency: "cur__rency" }), /contains "__"/],
    [() => check("via_ref", cond<Fields, "owner.name", "=">("owner.name", "=", "x"), "m"), /check constraint via_ref reads owner\.name through a reference/],
    [() => check("nested", and(cond<Fields, "name", "=">("name", "=", "x"), not(cond<Fields, "a.b", "=">("a.b", "=", 1))), "m"), /reads a\.b through a reference/],
  ];
  for (const [fn, message] of cases) {
    assert.throws(fn, message);
  }
  const model = defineModel("crm:lead", { label: "Lead", help: "h", fields }, { constraints: [check("named", cond("name", "!=", null), "Needs a name")] });
  assert.deepEqual(model.options.constraints?.[0]?.json, { kind: "check", name: "named", filter: ["name", "!=", null], message: "Needs a name" });
});

test("defineModule validates its header", () => {
  const base = { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads" };
  assert.deepEqual(defineModule(base).depends, []);
  assert.throws(() => defineModule({ ...base, version: "1.0" }), /is not semver/);
  assert.throws(() => defineModule({ ...base, depends: ["base", "base"] }), /lists a module twice/);
  assert.throws(() => defineModule({ ...base, depends: ["crm"] }), /or the module itself/);
  assert.throws(() => defineModule({ ...base, bridge: true, depends: ["sales"] }), /must depend on at least two modules/);
});

test("security writes access and rules in manifest form", () => {
  const Lead = defineModel("crm:lead", { label: "Lead", help: "h", fields: { owner: f.ref({ help: "x", target: "base:user" }) } });
  const User = defineRole("crm:user", { label: "User", help: "Uses CRM", implies: ["base:employee"] });
  const security = defineSecurity({
    roles: [User],
    access: [allow(Lead, User, { read: true, update: false })],
    rules: [
      rule(Lead, { name: "own", roles: [User], ops: { read: true }, filter: cond("owner", "=", ctx("user")) }),
      rule(modelRef("contacts:contact"), { name: "everyone", ops: { delete: true }, filter: cond("company.name", "!=", null) }),
    ],
  });
  assert.deepEqual(security.roles[0]?.implies, ["base:employee"]);
  assert.deepEqual(security.access[0]?.json, { model: "crm:lead", role: "crm:user", read: true });
  assert.deepEqual(security.rules[0]?.json, { name: "own", model: "crm:lead", roles: ["crm:user"], filter: ["owner", "=", { $ctx: "user" }], ops: { read: true } });
  assert.deepEqual(security.rules[1]?.json, { name: "everyone", model: "contacts:contact", filter: ["company.name", "!=", null], ops: { delete: true } });
  assert.throws(() => allow(Lead, User, {}), /allows no operation/);
  assert.throws(() => defineSecurity({ roles: [User, User] }), /role crm:user is declared twice/);
  assert.throws(() => defineRole("user", { label: "U", help: "h" }), /is not a model id/);
});
