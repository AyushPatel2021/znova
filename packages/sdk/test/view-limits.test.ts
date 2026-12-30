// The view contract (decisions 4.2 part 11): the SDK's copies of the limits equal the Rust contract's
// (`crates/zn-engine/src/manifest/view.rs`, whose constants may name another crate's), and the schema
// takes a manifest's views as the Rust types write them and refuses what they refuse.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { SchemaSet } from "../src/json-schema.ts";
import type { ViewJson, ViewNodeJson, ViewPatchJson } from "../src/manifest.ts";
import {
  MAX_GROUP_DEFAULT_TERMS,
  MAX_MERGED_VIEW_DEPTH,
  MAX_MERGED_VIEW_NODES,
  MAX_PATCH_OPS,
  MAX_TARGET_STEPS,
  MAX_VIEW_ATTR_BYTES,
  MAX_VIEW_ATTRS,
  MAX_VIEW_BYTES,
  MAX_VIEW_DEPTH,
  MAX_VIEW_ID_BYTES,
  MAX_VIEW_NODES,
  MAX_VIEW_OPTION_TEXT,
  MAX_VIEW_PAGE,
  MAX_VIEW_PATCHES,
  MAX_VIEWS,
} from "../src/view-limits.ts";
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
  assert.equal(MAX_VIEW_OPTION_TEXT, rust(view, "MAX_VIEW_OPTION_TEXT"));
  assert.equal(MAX_VIEW_ATTR_BYTES, rust(view, "MAX_VIEW_ATTR_BYTES"));
  assert.equal(MAX_VIEW_ATTRS, rust(view, "MAX_VIEW_ATTRS"));
  assert.equal(MAX_VIEW_ID_BYTES, rust(view, "MAX_VIEW_ID_BYTES"));
  assert.equal(MAX_TARGET_STEPS, rust(view, "MAX_TARGET_STEPS"));
  assert.equal(MAX_VIEW_PATCHES, rust(view, "MAX_VIEW_PATCHES"));
  assert.equal(MAX_PATCH_OPS, rust(view, "MAX_PATCH_OPS"));
  assert.equal(MAX_MERGED_VIEW_NODES, rust(view, "MAX_MERGED_VIEW_NODES"));
  assert.equal(MAX_MERGED_VIEW_DEPTH, rust(view, "MAX_MERGED_VIEW_DEPTH"));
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

test("the schema takes a view's options in one form per value and refuses the rest", () => {
  const schemas = new SchemaSet(SPEC);
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const withOptions = (options: unknown): Record<string, unknown> => ({ ...manifest, views: [{ id: "contacts:contact_list", kind: "list", model: "contacts:contact", options }] });
  const options: ViewJson["options"] = { page: 40, presentation: { all: "table", phone: "cards" }, resize: false, sticky_columns: { phone: 2 } };
  assert.deepEqual(schemas.validate("manifest.schema.json", withOptions(options)), []);
  // Which kind has which option, and its range, are zn check's, so any name and any scalar reach it.
  assert.deepEqual(schemas.validate("manifest.schema.json", withOptions({ wide: -1 })), []);
  // A text is counted in characters, not in UTF-16 units.
  const longest = "\u{1f600}".repeat(MAX_VIEW_OPTION_TEXT);
  assert.deepEqual(schemas.validate("manifest.schema.json", withOptions({ mode: longest, type: { phone: longest } })), []);
  const bad: readonly unknown[] = [
    {},
    { page: {} },
    { page: { all: 40 } },
    { page: null },
    { page: 1.5 },
    { page: [40] },
    { page: { phone: null } },
    { page: { phone: { all: 1 } } },
    { page: { Phone: 1 } },
    { "sticky-columns": 1 },
    { mode: `${longest}a` },
    { type: { phone: `${longest}a` } },
    40,
  ];
  for (const value of bad) {
    assert.notEqual(schemas.validate("manifest.schema.json", withOptions(value)).length, 0, JSON.stringify(value));
  }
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

test("the schema takes a template and view patches as the engine writes them and refuses the rest", () => {
  const schemas = new SchemaSet(SPEC);
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as Record<string, unknown>;
  const template: readonly ViewNodeJson[] = [
    {
      tag: "group",
      line: 2,
      attributes: { id: "main", readonly: "" },
      directives: [
        { name: "if", expression: "record.open", line: 2 },
        { name: "on", argument: "click", modifiers: ["stop"], expression: "go()", line: 2 },
      ],
      children: [{ tag: "field", line: 3, attributes: { name: "name" } }, { text: "Total", line: 4 }, { interpolation: "record.total", line: 5 }],
    },
  ];
  const view: ViewJson = { id: "contacts:contact_form", kind: "form", model: "contacts:contact", template };
  const patch: ViewPatchJson = {
    id: "contacts:contact_form_more",
    view: "contacts:contact_form",
    line: 1,
    ops: [
      { op: "add", target: "name", place: "index", index: 0, content: [{ tag: "field", line: 3, attributes: { name: "email" } }], line: 2 },
      { op: "set", target: "name", attributes: { label: "Name" }, directives: [{ name: "show", expression: "a", line: 4 }], unset: ["help"], line: 4 },
      { op: "move", target: "name", to: "main", place: "end", line: 5 },
      { op: "wrap", target: "name", with: { tag: "section", line: 6, attributes: { id: "box" } }, line: 6 },
      { op: "swap", target: "main > name", content: [], line: 7 },
      { op: "remove", target: "name", line: 8 },
    ],
  };
  const withBoth = (views: readonly unknown[], patches?: readonly unknown[]): Record<string, unknown> =>
    patches === undefined ? { ...manifest, views } : { ...manifest, views, view_patches: patches };
  assert.deepEqual(schemas.validate("manifest.schema.json", withBoth([view], [patch])), []);
  const node = (extra: Record<string, unknown>): readonly unknown[] => [{ ...view, template: [extra] }];
  const op = (extra: Record<string, unknown>): readonly unknown[] => [{ ...patch, ops: [extra] }];
  const bad: readonly (readonly [readonly unknown[], readonly unknown[] | undefined])[] = [
    [[{ ...view, template: [] }], undefined],
    [node({ tag: "p", line: 1, class: "x" }), undefined],
    [node({ tag: "p", text: "a", line: 1 }), undefined],
    [node({ text: "a", line: 1, children: [{ text: "b", line: 1 }] }), undefined],
    [node({ line: 1 }), undefined],
    [node({ tag: "p" }), undefined],
    [node({ tag: "p", line: 1, attributes: {} }), undefined],
    [node({ tag: "p", line: 1, children: [] }), undefined],
    [node({ tag: "p", line: 1, directives: [] }), undefined],
    [node({ tag: "p", line: 1, directives: [{ name: "on", argument: "click", modifiers: [], line: 1 }] }), undefined],
    [node({ tag: "p", line: 1, directives: [{ name: "if", expression: "a", line: 1, dynamic: true }] }), undefined],
    [node({ tag: "p", line: -1 }), undefined],
    [[view], []],
    [[view], [{ ...patch, note: 1 }]],
    [[view], [{ id: "a:b", view: "a:c", line: 1 }]],
    [[view], op({ op: "replace", target: "a", line: 1 })],
    [[view], op({ op: "add", target: "a", place: "inside", content: [], line: 1 })],
    [[view], op({ op: "remove", target: "a", line: 1, why: "x" })],
    [[view], op({ op: "remove", line: 1 })],
    [[view], op({ op: "set", target: "a", unset: [], line: 1 })],
    [[view], op({ op: "wrap", target: "a", with: { text: "b", line: 1 }, line: 1 })],
    [[view], [{ ...patch, ops: Array.from({ length: MAX_PATCH_OPS + 1 }, () => ({ op: "remove", target: "a", line: 1 })) }]],
  ];
  for (const [views, patches] of bad) {
    assert.notEqual(schemas.validate("manifest.schema.json", withBoth(views, patches)).length, 0, JSON.stringify([views, patches]).slice(0, 300));
  }
  // A key that does not fit its op is zn check's (ZN-E535), so the schema takes it as the engine reads it.
  assert.deepEqual(schemas.validate("manifest.schema.json", withBoth([view], op({ op: "remove", target: "a", index: 3, content: [], line: 1 }))), []);
  assert.deepEqual(schemas.validate("manifest.schema.json", withBoth([view], [{ ...patch, ops: [] }])), []);
});
