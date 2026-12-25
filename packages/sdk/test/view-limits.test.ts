// The view contract (decisions 4.2 part 11): the SDK's copies of the limits equal the Rust contract's
// (`crates/zn-engine/src/manifest/view.rs`, whose constants may name another crate's), and the schema
// takes a manifest's views as the Rust types write them and refuses what they refuse.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { SchemaSet } from "../src/json-schema.ts";
import type { ViewJson } from "../src/manifest.ts";
import { MAX_GROUP_DEFAULT_TERMS, MAX_VIEW_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES, MAX_VIEW_PAGE, MAX_VIEWS } from "../src/view-limits.ts";
import { readJson, REPO, SPEC } from "./helpers.ts";

/** The value of `pub const <name>` in a Rust file, following a path such as `zn_sql::render::MAX_LIMIT`. */
function rust(file: string, name: string): number {
  const text = readFileSync(join(REPO, file), "utf8");
  const match = new RegExp(`pub const ${name}: \\w+ = ([^;]+);`).exec(text);
  assert.ok(match?.[1] !== undefined, `${name} in ${file}`);
  const value = match[1].trim();
  const path = /^(zn_[a-z_]+)::([a-z_]+)::([A-Z_]+)$/.exec(value);
  if (path?.[1] !== undefined && path[2] !== undefined && path[3] !== undefined) {
    return rust(`crates/${path[1].replaceAll("_", "-")}/src/${path[2]}.rs`, path[3]);
  }
  assert.match(value, /^[0-9_]+( \* [0-9_]+)?$/, `${name} is a number or a path`);
  return value.split(" * ").reduce((n, part) => n * Number(part.replaceAll("_", "")), 1);
}

test("the SDK's view limits equal zn-engine's", () => {
  const view = "crates/zn-engine/src/manifest/view.rs";
  assert.equal(MAX_VIEWS, rust(view, "MAX_VIEWS"));
  assert.equal(MAX_VIEW_BYTES, rust(view, "MAX_VIEW_BYTES"));
  assert.equal(MAX_VIEW_NODES, rust(view, "MAX_VIEW_NODES"));
  assert.equal(MAX_VIEW_DEPTH, rust(view, "MAX_VIEW_DEPTH"));
  assert.equal(MAX_GROUP_DEFAULT_TERMS, rust(view, "MAX_GROUP_DEFAULT_TERMS"));
  assert.equal(MAX_VIEW_PAGE, rust(view, "MAX_VIEW_PAGE"));
});

test("the schema takes views as the engine writes them and refuses the rest", () => {
  const schemas = new SchemaSet(SPEC);
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const withViews = (views: readonly unknown[]): Record<string, unknown> => ({ ...manifest, views });
  const board: ViewJson = {
    id: "contacts:contact_board",
    kind: "board",
    model: "contacts:contact",
    label: "Pipeline",
    group_by: ["state", { field: "since", bucket: "month" }, { field: "region", axis: "columns" }, { field: "since", bucket: "year", axis: "columns" }],
    page: 1,
    columns: MAX_VIEW_PAGE,
    lanes: 5,
    lane_page: 3,
    rows: 7,
    start: "since",
    end: "until",
  };
  const generated: ViewJson = { id: `contacts:${`a${"b".repeat(62)}`}_search`, kind: "search", model: "contacts:contact" };
  assert.deepEqual(schemas.validate("manifest.schema.json", withViews([board, generated])), []);
  // Eight default terms pass; the ninth is refused below.
  const eight = { ...board, group_by: Array.from({ length: MAX_GROUP_DEFAULT_TERMS }, (_, i) => `f${i}`) };
  assert.deepEqual(schemas.validate("manifest.schema.json", withViews([eight])), []);
  const bad: readonly unknown[] = [
    [],
    [{ ...board, colour: "red" }],
    [{ id: "contacts:x", kind: "list" }],
    [{ ...board, group_by: [] }],
    [{ ...board, group_by: [{ field: "state" }] }],
    [{ ...board, group_by: [{ field: "on", bucket: "decade" }] }],
    [{ ...board, group_by: [{ field: "on", axis: "rows" }] }],
    [{ ...board, group_by: [{ field: "on", bucket: "day", order: "asc" }] }],
    [{ ...board, group_by: Array.from({ length: MAX_GROUP_DEFAULT_TERMS + 1 }, (_, i) => `f${i}`) }],
    [{ ...board, page: 0 }],
    [{ ...board, page: MAX_VIEW_PAGE + 1 }],
    [{ ...board, page: "10" }],
    [{ ...board, kind: "" }],
    [{ ...generated, id: `contacts:${`a${"b".repeat(63)}`}_search` }],
    [{ ...board, id: "contacts:contact__board" }],
    [{ ...board, id: "contacts:contact_" }],
    [{ ...board, id: "contacts:_board" }],
    [{ ...board, id: "contacts:Board" }],
  ];
  for (const views of bad) {
    assert.notEqual(schemas.validate("manifest.schema.json", withViews(views as readonly unknown[])).length, 0, JSON.stringify(views).slice(0, 200));
  }
  // At most 512 views in one module.
  const many = Array.from({ length: MAX_VIEWS + 1 }, (_, i) => ({ id: `contacts:v${i}`, kind: "list", model: "contacts:contact" }));
  assert.deepEqual(schemas.validate("manifest.schema.json", withViews(many.slice(0, MAX_VIEWS))), []);
  assert.notEqual(schemas.validate("manifest.schema.json", withViews(many)).length, 0);
});

test("the schema takes a disabled view file up to 70 bytes of name, in snake case", () => {
  const schemas = new SchemaSet(SPEC);
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const module = manifest["module"] as Record<string, unknown>;
  const disabled = (files: readonly string[]): Record<string, unknown> => ({ ...manifest, module: { ...module, disabled: files } });
  const seventy = `views/a${"b".repeat(62)}_search.vue`;
  assert.deepEqual(schemas.validate("manifest.schema.json", disabled(["logic/rank.ts", "models/contact.ts", "views/contact_list.vue", seventy])), []);
  for (const file of [`views/a${"b".repeat(63)}_search.vue`, "views/contact_list.ts", "views/Contact.vue", "views/contact__list.vue", "views/.vue", "views/a/b.vue", "models/contact.vue"]) {
    assert.notEqual(schemas.validate("manifest.schema.json", disabled([file])).length, 0, file);
  }
});
