import assert from "node:assert/strict";
import { test } from "node:test";

import { type Current, type Decisions, EMPTY_LOCK, type Lockfile, parseLock, reconcile } from "../src/lock.ts";

const none: Decisions = { renames: new Map(), retires: new Set() };
const decide = (renames: Record<string, string>, retires: readonly string[] = []): Decisions => ({
  renames: new Map(Object.entries(renames)),
  retires: new Set(retires),
});
const lead = (fields: readonly string[]): Current => ({ models: [{ id: "crm:lead", fields }], extensions: [] });
const step = (lock: Lockfile, current: Current, decisions = none): Lockfile => reconcile(lock, current, decisions).lock;

test("a new module numbers models and fields from 1 in declaration order", () => {
  const current: Current = {
    models: [
      { id: "crm:lead", fields: ["name", "fee"] },
      { id: "crm:stage", fields: ["name"] },
    ],
    extensions: [{ module: "contacts", model: 1, target: "contacts:contact", fields: ["lead_count"] }],
  };
  const { lock, notes } = reconcile(EMPTY_LOCK, current, none);
  assert.deepEqual(lock, {
    format: 1,
    models: {
      "crm:lead": { id: 1, fields: { name: 1, fee: 2 }, retired_fields: [] },
      "crm:stage": { id: 2, fields: { name: 1 }, retired_fields: [] },
    },
    retired_models: [],
    extensions: [{ module: "contacts", model: 1, target: "contacts:contact", fields: { lead_count: 1 }, retired_fields: [] }],
  });
  assert.ok(notes.includes("new crm:lead.fee (id 2)"));
});

test("an unchanged module keeps its lock exactly", () => {
  const lock = step(EMPTY_LOCK, lead(["name", "fee"]));
  const again = reconcile(lock, lead(["fee", "name"]), none);
  assert.deepEqual(again.lock, lock);
  assert.deepEqual(again.notes, []);
});

test("a field that vanishes alone is retired and its id is never reused", () => {
  let lock = step(EMPTY_LOCK, lead(["name", "fee", "notes"]));
  lock = step(lock, lead(["name", "notes"]));
  assert.deepEqual(lock.models["crm:lead"], { id: 1, fields: { name: 1, notes: 3 }, retired_fields: [{ name: "fee", id: 2 }] });
  lock = step(lock, lead(["name", "notes", "fee"]));
  assert.equal(lock.models["crm:lead"]?.fields["fee"], 4, "a returning name gets a fresh id");
  lock = step(lock, lead(["name", "notes", "fee", "notes_2"]));
  assert.equal(lock.models["crm:lead"]?.fields["notes_2"], 5);
});

test("a vanished name beside a new one fails with both fixes", () => {
  const lock = step(EMPTY_LOCK, lead(["name", "fee"]));
  assert.throws(() => reconcile(lock, lead(["name", "amount"]), none), (error: unknown) => {
    const message = String(error);
    assert.match(message, /ZN-M031: fee disappeared while amount appeared in crm:lead/);
    assert.match(message, /--rename crm:lead\.fee=crm:lead\.amount/);
    assert.match(message, /--retire crm:lead\.fee/);
    return true;
  });
});

test("--rename keeps the id, --retire drops the old one", () => {
  const lock = step(EMPTY_LOCK, lead(["name", "fee"]));
  const renamed = step(lock, lead(["name", "amount"]), decide({ "crm:lead.fee": "crm:lead.amount" }));
  assert.deepEqual(renamed.models["crm:lead"]?.fields, { name: 1, amount: 2 });
  const retired = step(lock, lead(["name", "amount"]), decide({}, ["crm:lead.fee"]));
  assert.deepEqual(retired.models["crm:lead"], { id: 1, fields: { name: 1, amount: 3 }, retired_fields: [{ name: "fee", id: 2 }] });
});

test("a renamed model keeps its id and its fields", () => {
  const lock = step(EMPTY_LOCK, lead(["name", "fee"]));
  const current: Current = { models: [{ id: "crm:deal", fields: ["name", "fee", "stage"] }], extensions: [] };
  assert.throws(() => reconcile(lock, current, none), /crm:lead disappeared while crm:deal appeared/);
  const renamed = step(lock, current, decide({ "crm:lead": "crm:deal" }));
  assert.deepEqual(renamed.models, { "crm:deal": { id: 1, fields: { name: 1, fee: 2, stage: 3 }, retired_fields: [] } });
});

test("a removed model is retired and model ids are never reused", () => {
  const two: Current = { models: [{ id: "crm:lead", fields: ["name"] }, { id: "crm:stage", fields: ["name"] }], extensions: [] };
  let lock = step(EMPTY_LOCK, two);
  lock = step(lock, lead(["name"]));
  assert.deepEqual(lock.retired_models, [{ name: "crm:stage", id: 2 }]);
  lock = step(lock, two);
  assert.equal(lock.models["crm:stage"]?.id, 3);
});

const ext = (...scopes: readonly (readonly [string, number, string, readonly string[]])[]): Current => ({
  models: [],
  extensions: scopes.map(([module, model, target, fields]) => ({ module, model, target, fields })),
});
const scopeOf = (lock: Lockfile, module: string, model: number) => lock.extensions.find((e) => e.module === module && e.model === model);

test("extension fields are numbered per extended model and survive dropping the extension", () => {
  let lock = step(EMPTY_LOCK, ext(["contacts", 1, "contacts:contact", ["a", "b"]], ["sales", 1, "sales:order", ["c"]]));
  assert.equal(scopeOf(lock, "sales", 1)?.fields["c"], 1, "each extended model is its own id scope");
  lock = step(lock, ext(["contacts", 1, "contacts:contact", ["a", "b"]]));
  assert.deepEqual(scopeOf(lock, "sales", 1), { module: "sales", model: 1, target: "sales:order", fields: {}, retired_fields: [{ name: "c", id: 1 }] });
  lock = step(lock, ext(["contacts", 1, "contacts:contact", ["a", "b", "d"]]));
  assert.equal(scopeOf(lock, "contacts", 1)?.fields["d"], 3);
  lock = step(lock, ext(["contacts", 1, "contacts:contact", ["a", "b", "d"]], ["sales", 1, "sales:order", ["c"]]));
  assert.equal(scopeOf(lock, "sales", 1)?.fields["c"], 2, "a retired extension scope keeps counting");
});

test("the owner renaming its model keeps the extension scope", () => {
  const lock = step(EMPTY_LOCK, ext(["contacts", 1, "contacts:person", ["a"]]));
  const { lock: renamed, notes } = reconcile(lock, ext(["contacts", 1, "contacts:contact", ["a", "b"]]), none);
  assert.deepEqual(renamed.extensions, [{ module: "contacts", model: 1, target: "contacts:contact", fields: { a: 1, b: 2 }, retired_fields: [] }]);
  assert.ok(notes.includes("extended model contacts:person is now contacts:contact"));
});

test("a fully retired extension scope can never hand its ids out again", () => {
  // Review repro: a:x {f1, f2} retired, then a --rename aimed at it must not wipe its history.
  let lock = step(EMPTY_LOCK, ext(["a", 1, "a:x", ["f1", "f2"]]));
  lock = step(lock, ext(["b", 1, "b:y", ["g1"]]));
  assert.deepEqual(scopeOf(lock, "a", 1)?.retired_fields, [
    { name: "f1", id: 1 },
    { name: "f2", id: 2 },
  ]);
  assert.throws(() => reconcile(lock, ext(["a", 1, "a:x", ["g1", "h"]]), decide({ "b:y": "a:x" })), (error: unknown) => {
    assert.match(String(error), /ZN-M032: b:y was given to --rename or --retire but matches nothing/);
    return true;
  });
  lock = step(lock, ext(["a", 1, "a:x", ["g1", "h"]]));
  assert.deepEqual(scopeOf(lock, "a", 1), {
    module: "a",
    model: 1,
    target: "a:x",
    fields: { g1: 3, h: 4 },
    retired_fields: [
      { name: "f1", id: 1 },
      { name: "f2", id: 2 },
    ],
  });
});

test("decisions that match nothing, or contradict the definitions, fail", () => {
  const lock = step(EMPTY_LOCK, lead(["name", "fee"]));
  assert.throws(() => reconcile(lock, lead(["name", "fee"]), decide({ "crm:lead.fees": "crm:lead.amount" })), /crm:lead\.fees was given to --rename or --retire but matches nothing/);
  assert.throws(() => reconcile(lock, lead(["name", "fee"]), decide({}, ["crm:lead.fee"])), /--retire crm:lead\.fee: crm:lead\.fee is still defined/);
  assert.throws(() => reconcile(lock, lead(["name"]), decide({ "crm:lead.fee": "crm:lead.amount" })), /crm:lead\.amount is not defined/);
  assert.throws(() => reconcile(lock, lead(["name", "fee"]), decide({ "crm:lead.fee": "crm:lead.name" })), /crm:lead\.name already exists/);
});

test("parseLock reads what reconcile writes and rejects hand edits", () => {
  const lock = step(step(EMPTY_LOCK, lead(["name", "fee"])), lead(["name"]));
  assert.deepEqual(parseLock(JSON.stringify(lock)), lock);
  const broken = [
    "{",
    JSON.stringify({ ...lock, format: 2 }),
    JSON.stringify({ ...lock, models: { "crm:lead": { id: 1, fields: { name: 1, fee: 1 }, retired_fields: [] } } }),
    JSON.stringify({ ...lock, models: { "crm:lead": { id: 1, fields: { name: 2 }, retired_fields: [{ name: "fee", id: 2 }] } } }),
    JSON.stringify({ ...lock, retired_models: [{ name: "crm:lead", id: 1 }] }),
    JSON.stringify({ ...lock, extensions: {} }),
    JSON.stringify({ ...lock, extensions: [{ module: "a", model: 1, target: "a:x", fields: {}, retired_fields: [] }, { module: "a", model: 1, target: "a:y", fields: {}, retired_fields: [] }] }),
  ];
  for (const text of broken) {
    assert.throws(() => parseLock(text), /ZN-M033: schema\.lock\.json is malformed/);
  }
});

test("crafted keys in a lockfile are refused, never merged into the prototype", () => {
  const crafted = [
    '{"format": 1, "models": {"__proto__": {"id": 7, "fields": {}, "retired_fields": []}}, "retired_models": [], "extensions": []}',
    '{"format": 1, "models": {"crm:lead": {"id": 1, "fields": {"__proto__": 7}, "retired_fields": []}}, "retired_models": [], "extensions": []}',
    '{"format": 1, "models": {}, "retired_models": [{"name": "__proto__", "id": 7}], "extensions": []}',
    '{"format": 1, "models": {"crm:lead": {"id": 1, "fields": {}, "retired_fields": [{"name": "Bad Name", "id": 2}]}}, "retired_models": [], "extensions": []}',
    '{"format": 1, "models": {}, "retired_models": [], "extensions": [{"module": "Contacts", "model": 1, "target": "contacts:contact", "fields": {}, "retired_fields": []}]}',
    '{"format": 1, "models": {}, "retired_models": [], "extensions": [{"module": "contacts", "model": 1, "target": "contact", "fields": {}, "retired_fields": []}]}',
  ];
  for (const text of crafted) {
    assert.throws(() => parseLock(text), /ZN-M033: schema\.lock\.json is malformed/, text);
  }
});

test("an extended model replaced by its owner needs a decision", () => {
  const lock = step(EMPTY_LOCK, ext(["contacts", 1, "contacts:contact", ["credit"]]));
  // The owner retired model 1 and created a new contacts:contact with id 2.
  const replaced = ext(["contacts", 2, "contacts:contact", ["credit"]]);
  assert.throws(() => reconcile(lock, replaced, none), /ZN-M031: contacts:contact is now model 2 of contacts, not model 1: .*--retire contacts:contact/);
  const decided = step(lock, replaced, decide({}, ["contacts:contact"]));
  assert.deepEqual(decided.extensions, [
    { module: "contacts", model: 1, target: "contacts:contact", fields: {}, retired_fields: [{ name: "credit", id: 1 }] },
    { module: "contacts", model: 2, target: "contacts:contact", fields: { credit: 1 }, retired_fields: [] },
  ]);
});
