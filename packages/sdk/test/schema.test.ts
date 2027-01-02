import assert from "node:assert/strict";
import { readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { OPS } from "../src/filter.ts";
import { FIELD_KINDS } from "../src/manifest.ts";
import { EXAMPLES, readJson, SPEC, withScratch } from "./helpers.ts";
import { KNOWN, SchemaSet } from "../src/json-schema.ts";

const schemas = new SchemaSet(SPEC);

test("every example manifest matches manifest.schema.json", () => {
  for (const name of EXAMPLES) {
    const manifest = readJson(join(SPEC, "examples", name, "dist/manifest.json"));
    assert.deepEqual(schemas.validate("manifest.schema.json", manifest), [], name);
  }
});

test("the reader checks every keyword the schemas use, so no schema can use one it lacks", () => {
  const used = new Set<string>();
  const walk = (schema: unknown): void => {
    if (typeof schema !== "object" || schema === null) return;
    for (const [key, value] of Object.entries(schema)) {
      used.add(key);
      if (key === "properties" || key === "$defs") Object.values(value as object).forEach(walk);
      else if (Array.isArray(value)) value.forEach(walk);
      else if (key !== "const") walk(value);
    }
  };
  const files = readdirSync(SPEC).filter((name) => name.endsWith(".schema.json"));
  assert.ok(files.length >= 3);
  for (const name of files) walk(readJson(join(SPEC, name)));
  assert.ok(used.has("maxLength"));
  assert.deepEqual([...used].filter((key) => !KNOWN.has(key)), []);
});

test("minLength and maxLength count characters, not UTF-16 units", async () => {
  await withScratch(async (dir) => {
    writeFileSync(join(dir, "text.schema.json"), JSON.stringify({ type: "string", minLength: 2, maxLength: 3 }));
    const text = new SchemaSet(dir);
    for (const value of ["ab", "abc", "\u{1F600}\u{1F600}", "\u{1F600}\u{1F600}\u{1F600}"]) assert.deepEqual(text.validate("text.schema.json", value), [], value);
    for (const value of ["a", "\u{1F600}"]) assert.deepEqual(text.validate("text.schema.json", value), ["/: too short"], value);
    assert.deepEqual(text.validate("text.schema.json", "abcd"), ["/: too long"]);
  });
});

test("the schema rejects malformed manifests", () => {
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const bad: readonly unknown[] = [
    { ...manifest, modul: {} },
    { ...manifest, format: 2 },
    { ...manifest, models: [{ id: "contacts:x", stable_id: 0, label: "X", help: "h", fields: [] }] },
    { ...manifest, models: [{ id: "x", stable_id: 1, label: "X", help: "h", fields: [] }] },
    {
      ...manifest,
      models: [{ id: "contacts:x", stable_id: 1, label: "X", help: "h", fields: [{ name: "a", stable_id: 1, label: "A", help: "h", type: { kind: "text", max: 3 } }] }],
    },
    {
      ...manifest,
      models: [{ id: "contacts:x", stable_id: 1, label: "X", help: "h", fields: [{ name: "a", stable_id: 1, label: "A", help: "h", type: { kind: "int" }, default: null }] }],
    },
    ...logicCases(),
  ];
  for (const value of bad) {
    assert.notEqual(schemas.validate("manifest.schema.json", value).length, 0, JSON.stringify(value).slice(0, 200));
  }
});

test("a compute names a function or is worked out on read, one of the two", () => {
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const errors = (compute: unknown): string[] =>
    schemas.validate("manifest.schema.json", {
      ...manifest,
      models: [{ id: "contacts:x", stable_id: 1, label: "X", help: "h", fields: [{ name: "a", stable_id: 1, label: "A", help: "h", type: { kind: "int" }, compute }] }],
    });
  assert.deepEqual(errors({ function: "total", depends: [] }), []);
  // Any value, `null` too: the key is read, and refused by `zn check` (ZN-E625).
  for (const value of [{ where: ["a", "=", 1] }, null]) assert.deepEqual(errors({ on_read: value, depends: [] }), []);
  assert.notEqual(errors({ depends: [] }).length, 0);
  assert.notEqual(errors({ function: "total", on_read: {}, depends: [] }).length, 0);
});

test("every valid filter vector matches filter-ast.schema.json", () => {
  const vectors = readJson(join(SPEC, "vectors/filters.json")) as { valid: unknown[] };
  for (const filter of vectors.valid) {
    assert.deepEqual(schemas.validate("filter-ast.schema.json", filter), [], JSON.stringify(filter));
  }
  const span = { start: "due_on", from: "2026-01-01", to: "2026-02-01" };
  const windows = [
    { window: { start: "due_on", from: "2026-01-01" } },
    { window: { ...span, step: "1d" } },
    { window: { ...span, start: "a..b" } },
    { window: { ...span, end: "" } },
    { window: { ...span, from: 20260101 } },
    { window: span, and: [] },
    { window: "due_on" },
  ];
  for (const filter of [{ xor: [] }, ["a", "~", 1], ["a", "=", { $ctx: "root" }], ["a", "="], "a = 1", ["a..b", "=", 1], ...windows]) {
    assert.notEqual(schemas.validate("filter-ast.schema.json", filter).length, 0, JSON.stringify(filter));
  }
});

test("the SDK knows exactly the kinds and operators the schemas list", () => {
  const manifestSchema = readJson(join(SPEC, "manifest.schema.json")) as { $defs: Record<string, { properties: { kind: { const?: string; enum?: string[] } } }> };
  const kinds = Object.entries(manifestSchema.$defs)
    .filter(([name]) => name.startsWith("kind_"))
    .flatMap(([, def]) => def.properties.kind.enum ?? [def.properties.kind.const ?? ""]);
  assert.deepEqual([...kinds].sort(), [...FIELD_KINDS].sort());
  const filterSchema = readJson(join(SPEC, "filter-ast.schema.json")) as { $defs: { op: { enum: string[] } } };
  assert.deepEqual(filterSchema.$defs.op.enum, OPS);
});

test("the examples use every field kind", () => {
  const used = new Set<string>();
  for (const name of EXAMPLES) {
    const manifest = readJson(join(SPEC, "examples", name, "dist/manifest.json")) as {
      models?: { fields: { type: { kind: string } }[] }[];
      extensions?: { fields: { type: { kind: string } }[] }[];
    };
    for (const holder of [...(manifest.models ?? []), ...(manifest.extensions ?? [])]) {
      for (const field of holder.fields) used.add(field.type.kind);
    }
  }
  assert.deepEqual([...used].sort(), [...FIELD_KINDS].sort());
});

/** Logic parts of the sales example, each broken once: a missing ai, a bad bundle entry, a bad principal. */
function logicCases(): unknown[] {
  const sales = readJson(join(SPEC, "examples", "sales", "dist/manifest.json")) as Record<string, unknown> & { models: Record<string, unknown>[]; logic: Record<string, unknown> };
  const base = readJson(join(SPEC, "examples", "base", "dist/manifest.json")) as Record<string, unknown> & { principal: Record<string, unknown> };
  const order = sales.models[0] ?? {};
  const confirm = (order["actions"] as Record<string, unknown>[] | undefined)?.[0] ?? {};
  const { ai: _ai, ...withoutAi } = confirm;
  const withOrder = (patch: Record<string, unknown>): unknown => ({ ...sales, models: [{ ...order, ...patch }, ...sales.models.slice(1)] });
  return [
    withOrder({ actions: [withoutAi] }),
    withOrder({ actions: [{ ...confirm, ai: "maybe" }] }),
    withOrder({ actions: [{ ...confirm, records: "all" }] }),
    withOrder({ actions: [{ ...confirm, function: "confirm orders" }] }),
    // An empty writes would mean "sets nothing" to one reader and "not declared" to another.
    withOrder({ actions: [{ ...confirm, writes: [] }] }),
    withOrder({ constraints: [{ kind: "logic", name: "x", function: "f", message: "m" }] }),
    { ...sales, logic: { ...sales.logic, file: "logic.js" } },
    { ...sales, logic: { ...sales.logic, sha256: "ABC" } },
    { ...sales, logic: { ...sales.logic, files: [] } },
    { ...sales, logic: { ...sales.logic, files: [{ path: "src/order.ts", line: 1 }] } },
    { ...base, principal: { ...base.principal, roles: "roles" } },
    { ...base, principal: { ...base.principal, extra: "x" } },
  ];
}

test("a sequence's when names exactly one field and lists each value once", () => {
  const manifest = readJson(join(SPEC, "examples", "sales", "dist/manifest.json")) as { models: { fields: { sequence?: { assign: unknown } }[] }[] };
  const withWhen = (when: unknown): unknown => {
    const copy = JSON.parse(JSON.stringify(manifest)) as typeof manifest;
    const number = copy.models[0]?.fields[0]?.sequence;
    assert.ok(number !== undefined, "the sales order is numbered");
    number.assign = { when };
    return copy;
  };
  assert.deepEqual(schemas.validate("manifest.schema.json", withWhen({ state: ["confirmed", "done"] })), []);
  const bad: readonly [unknown, RegExp][] = [
    [{}, /fewer than 1 properties/],
    [{ state: ["confirmed"], company: ["x"] }, /more than 1 properties/],
    [{ state: ["confirmed", "confirmed"] }, /items are not unique/],
  ];
  for (const [when, message] of bad) {
    const errors = schemas.validate("manifest.schema.json", withWhen(when));
    assert.ok(errors.some((e) => message.test(e)), `${JSON.stringify(when)}: ${errors.join("; ")}`);
  }
});
