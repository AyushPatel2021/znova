import assert from "node:assert/strict";
import { test } from "node:test";

import { and, cond, defineModule, defineRoles, f, type Fields, not } from "../src/index.ts";
import { extend, model } from "../src/index.ts";
import { chainDef, type FieldChain } from "../src/chain.ts";
import { check, defineModel, extendModel, unique } from "../src/model.ts";
import type { Batch, Params } from "../src/logic-types.ts";
import { MAX_FIELD_NAME_BYTES, PG_SYSTEM_COLUMNS, RECORD_MEMBERS, SYSTEM_COLUMNS } from "../src/model.ts";
import { rolesOf } from "../src/roles.ts";
import * as records from "../src/records.ts";
import { BLANK } from "../src/errors.ts";

/** The manifest field of `chain` (`defineModel` and `extendModel`, internal since #400, take manifest fields). */
const def = (chain: FieldChain): ReturnType<typeof chainDef> => chainDef("crm:lead", "field", chain);
/** A text field that holds no personal data. */
const text = (): ReturnType<typeof chainDef> => def(f.string("Value").help("x").pii(false));

test("field chains write the manifest type and only the options that were set", () => {
  assert.deepEqual(def(f.string("Name").help("Name").pii(true).max(80).required()), {
    type: { kind: "string", max: 80 },
    label: "Name",
    help: "Name",
    required: true,
    pii: true,
  });
  assert.deepEqual(def(f.ref("base:user", "Owner").help("Owner").onDelete("restrict")).type, { kind: "ref", target: "base:user" });
  assert.deepEqual(def(f.ref("base:user", "Owner").help("Owner").onDelete("cascade")).type, { kind: "ref", target: "base:user", on_delete: "cascade" });
  assert.deepEqual(def(f.file("Scan").help("Scan").pii(false)).type, { kind: "file" });
  assert.deepEqual(def(f.enum("State", { new: "New", won: "Won" }).help("State")).type, {
    kind: "enum",
    values: [
      { key: "new", label: "New" },
      { key: "won", label: "Won" },
    ],
  });
});

test("blank text is Unicode White_Space, as zn check reads it", () => {
  for (const text of ["", " ", "\t\n", "\u0085", "\u00A0", "\u2028", "\u3000"]) assert.ok(BLANK.test(text), JSON.stringify(text));
  // Not White_Space, so text on both sides: U+FEFF (which JavaScript's trim() strips) and U+200B.
  for (const text of ["x", "\uFEFF", "\u200B", " x "]) assert.ok(!BLANK.test(text), JSON.stringify(text));
  assert.equal(def(f.string("Name").help("\uFEFF").pii(false)).help, "\uFEFF");
});

test("field chains reject what the engine would refuse", () => {
  const cases: readonly [() => unknown, RegExp][] = [
    [() => def(f.string("Name").help(" ").pii(false)), /field help must be a non-empty string/],
    // Blank is Unicode White_Space, the set zn check's ZN-E119 trims: U+0085 and U+2028 are blank too.
    [() => def(f.string("Name").help("\u0085").pii(false)), /field help must be a non-empty string/],
    [() => def(f.string("Name").help(" \u2028\u3000").pii(false)), /field help must be a non-empty string/],
    [() => f.string("Name").help("x").pii(false).max(0), /max must be a whole number/],
    [() => f.decimal("Amount", 10, 11), /decimal scale must be from 0 to the precision/],
    [() => def(f.decimal("Amount", 10, 2).help("x").default("1,5")), /does not fit a field of kind decimal/],
    [() => def(f.int("Count").help("x").default(1.5)), /does not fit a field of kind int/],
    [() => def(f.date("Day").help("x").pii(false).default("31/01/2026")), /does not fit a field of kind date/],
    [() => f.enum("State", { "Bad Key": "B" }), /enum key "Bad Key" is not snake_case/],
    [() => f.enum("State", {}), /at least one value/],
    [() => f.ref("contact", "Contact"), /is not a model id/],
    [() => f.children("a:b", "Lines").inverse("Parent"), /not snake_case/],
  ];
  for (const [fn, message] of cases) {
    assert.throws(fn, message);
  }
});

test("defineModel checks names, money currencies and the options against its fields", () => {
  const fields = { name: text() };
  const any = defineModel as unknown as (id: string, def: object, options?: object) => unknown;
  const cases: readonly [() => unknown, RegExp][] = [
    [() => any("crm", { label: "L", help: "h", fields }), /is not a model id/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { id: def(f.int("Id").help("x")) } }), /uses a system column name/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { Name: def(f.int("Name").help("x")) } }), /not snake_case/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { fee: def(f.money("Fee").help("x")) } }), /not a reference field of crm:lead/],
    [() => any("crm:lead", { label: "L", help: "h", fields }, { display: "title" }), /display of crm:lead names unknown field "title"/],
    [() => any("crm:lead", { label: "L", help: "h", fields }, { capabilities: { embed: ["owner.name"] } }), /unknown field "owner"/],
    [
      () => any("crm:lead", { label: "L", help: "h", fields }, { constraints: [unique("u", ["name"], "m"), unique("u", ["name"], "m")] }),
      /declares constraint u twice/,
    ],
    [() => extendModel("contacts:contact", { fields: {} }), /adds no fields/],
    [() => any("crm:lead", { label: "L", help: "h", fields: { fee__amount: def(f.int("Fee").help("x")) } }), /field of crm:lead "fee__amount" contains "__"/],
    [() => any("crm:lead__line", { label: "L", help: "h", fields }), /model id "crm:lead__line" contains "__"/],
    [() => f.ref("base:user__role", "User"), /reference target "base:user__role" contains "__"/],
    [() => f.children("a:b", "Lines").inverse("lead__x"), /inverse "lead__x" contains "__"/],
    [() => f.money("Fee").currency("cur__rency"), /contains "__"/],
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

test("the access section and defineRoles write access, rules and roles in manifest form", () => {
  const Lead = model("crm:lead", {
    label: "Lead",
    help: "h",
    fields: { owner: f.ref("base:user", "Owner").help("x") },
    access: {
      can: { user: ["read"] },
      rules: {
        own: { roles: ["user"], ops: ["read"], where: (l, me) => l.owner.is(me.user) },
        everyone: { restrict: true, ops: ["delete"], where: (l) => l.owner.isSet() },
      },
    },
  });
  assert.deepEqual(Lead.authored.access, [{ model: "crm:lead", role: "crm:user", read: true }]);
  assert.deepEqual(Lead.authored.rules, [
    { name: "own", model: "crm:lead", roles: ["crm:user"], filter: ["owner", "=", { $ctx: "user" }], ops: { read: true } },
    { name: "everyone", model: "crm:lead", filter: ["owner", "!=", null], ops: { delete: true } },
  ]);
  const roles = rolesOf("crm", defineRoles({ user: { label: "User", help: "Uses CRM", implies: ["base:employee"] } }));
  assert.deepEqual(roles, [{ kind: "role", id: "crm:user", label: "User", help: "Uses CRM", implies: ["base:employee"] }]);
});

// ── Field names that records and drafts keep for their own members ──

test("a field named like a record or draft member is refused at authoring with ZN-M146, in every form", () => {
  assert.deepEqual(RECORD_MEMBERS, ["set", "constructor"]);
  const head = { label: "L", help: "h" } as const;
  const any = defineModel as unknown as (id: string, def: object) => unknown;
  for (const name of RECORD_MEMBERS) {
    const reason = new RegExp(`ZN-M146: field (crm:lead|contacts:contact)\\.${name} takes the name of a member every record or action draft has, so the field and the member would collide\\n  fix: rename it; reserved: set, constructor$`);
    const field = text();
    assert.throws(() => any("crm:lead", { ...head, fields: { title: field, [name]: field } }), (e: unknown) => e instanceof Error && reason.test(e.message) && (e as { code?: string }).code === "ZN-M146");
    assert.throws(() => extendModel("contacts:contact", { fields: { [name]: field } }), reason);
    const chain = f.string("Value").help("A value").pii(false);
    assert.throws(() => model("crm:lead", { ...head, display: "title", fields: { title: chain, [name]: chain } }), reason);
    assert.throws(() => extend("contacts:contact", { fields: { [name]: chain } }), reason);
  }
  // Names that only contain a member name are fields like any other.
  const honest = defineModel("crm:lead", { ...head, fields: { setting: text(), set_on: def(f.date("Set on").help("x").pii(false)), constructor_name: text() } });
  assert.deepEqual(Object.keys(honest.fields), ["setting", "set_on", "constructor_name"]);
});

/** Every snake_case name a record of this prototype answers that is not one of `fields`, up its chain. */
function memberNames(proto: object, fields: readonly string[]): string[] {
  const names = new Set<string>();
  for (let at: object | null = proto; at !== null; at = Object.getPrototypeOf(at) as object | null) {
    for (const key of Object.getOwnPropertyNames(at)) {
      if (/^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/.test(key) && !fields.includes(key)) names.add(key);
    }
  }
  return [...names].sort();
}

test("the reserved names cover every member the record and draft prototypes define", () => {
  const reserved = [...SYSTEM_COLUMNS, ...RECORD_MEMBERS];
  // One field of each kind whose accessor differs: a value, a reference with fields of its own, a list of
  // references and children.
  const shape = { title: { k: "string" }, customer: { k: "ref", s: { name: { k: "string" } } }, tags: { k: "ref_many" }, lines: { k: "children" } } as const;
  const names = Object.keys(shape);
  const Row = records.rowClass(shape);
  const rowMembers = memberNames(Row.prototype as object, names);
  const nested = (cols: object): unknown => ({ length: 0, offsets: Uint32Array.from([0, 0]), cols: { id: new BigInt64Array(0), ...cols }, valid: {} });
  const customer = { length: 1, cols: { id: BigInt64Array.from([5n]), name: ["C"] }, valid: {} };
  const batch = { length: 1, cols: { id: BigInt64Array.from([1n]), title: ["T"], customer, tags: nested({}), lines: nested({}) }, valid: {} } as unknown as Batch;
  const params = { now: 0, today: "2024-01-31", user: "7", company: "3", companies: ["3"], tenant: "1", args: {} } as unknown as Params;
  const fields = { title: { k: "string", w: true }, customer: { k: "ref", t: "crm:customer", w: true }, tags: { k: "ref_many", t: "crm:tag", w: true }, lines: { k: "children", t: "crm:line", inv: "lead", w: true } } as const;
  let draftProto: object | null = null;
  records.action((o: unknown) => { draftProto = Object.getPrototypeOf(o) as object; }, false, "crm:lead", shape, fields, batch, params);
  assert.notEqual(draftProto, null);
  const draftMembers = memberNames(draftProto ?? {}, names);
  // Every system column is a member: read when `uses` names it, else refused.
  assert.deepEqual(rowMembers, ["constructor", "created_at", "created_by", "id", "updated_at", "updated_by", "version"]);
  assert.deepEqual(draftMembers, ["constructor", "created_at", "created_by", "id", "set", "updated_at", "updated_by", "version"]);
  for (const name of [...rowMembers, ...draftMembers]) assert.ok(reserved.includes(name), `${name} is a member of records or drafts but field names may use it`);
});

test("field names follow zn check: no hidden Postgres column, at most 63 bytes, no _id or _ids suffix", () => {
  const head = { label: "Lead", help: "A lead" };
  const field = text();
  for (const name of PG_SYSTEM_COLUMNS) {
    assert.throws(() => defineModel("crm:lead", { ...head, fields: { [name]: field } }), /uses a hidden column name Postgres adds to every table/);
    assert.throws(() => extendModel("contacts:contact", { fields: { [name]: field } }), /uses a hidden column name Postgres/);
  }
  const longest = `a${"b".repeat(MAX_FIELD_NAME_BYTES - 1)}`;
  assert.deepEqual(Object.keys(defineModel("crm:lead", { ...head, fields: { [longest]: field } }).fields), [longest]);
  assert.throws(() => defineModel("crm:lead", { ...head, fields: { [`${longest}c`]: field } }), /is 64 bytes long\n {2}fix: shorten the name to at most 63 characters/);
  const suffix = (fields: Fields): unknown => defineModel("crm:lead", { ...head, fields });
  assert.throws(() => suffix({ customer_id: def(f.ref("contacts:contact", "Customer").help("x")) }), /ends in _id or _ids\n {2}fix: name it by what it holds, e.g\. contact$/);
  assert.throws(() => suffix({ tag_ids: def(f.refMany("crm:tag", "Tags").help("x")) }), /fix: name it by what it holds, e\.g\. tags$/);
  assert.throws(() => suffix({ line_ids: def(f.children("crm:lead_line", "Lines").help("x").inverse("lead")) }), /fix: name it by what it holds, e\.g\. lead_lines$/);
  assert.throws(() => suffix({ external_id: field }), /fix: name it by what it holds, e\.g\. external$/);
  assert.throws(() => extend("contacts:contact", { fields: { owner_id: f.string("Owner").help("x").pii(false) } }), /ends in _id or _ids/);
  // Names that only contain the suffix are fields like any other.
  assert.deepEqual(Object.keys((suffix({ idle: field, id_card: field, paid: field, ids_seen: field }) as { fields: Fields }).fields), ["idle", "id_card", "paid", "ids_seen"]);
});
