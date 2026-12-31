// The view options table (decisions 4.2 part 12): `view-options.json` has exactly the shape `view-options.ts` types, and
// every default is a value of its option's type. zn-engine refuses a malformed file with each rule's own message
// (`crates/zn-engine/src/view_options/tests.rs`); this test proves the SDK's cast of the same bytes.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { accepts, VIEW_OPTIONS } from "../src/view-options.ts";
import type { OptionType } from "../src/view-options.ts";
import { readJson, SPEC } from "./helpers.ts";

/** Each option with its kind. */
const OPTIONS = Object.entries(VIEW_OPTIONS.kinds).flatMap(([kind, options]) =>
  Object.entries(options).map(([name, option]) => ({ at: `${kind} ${name}`, kind, option })),
);

test("the device classes widen to one without a width", () => {
  assert.deepEqual(VIEW_OPTIONS.devices, [{ name: "phone", max_width: 599 }, { name: "tablet", max_width: 1023 }, { name: "desktop" }]);
});

test("the table holds each kind's options", () => {
  assert.deepEqual(Object.keys(VIEW_OPTIONS), ["devices", "kinds"]);
  assert.deepEqual(OPTIONS.map((o) => o.at), [
    "list presentation",
    "list sticky_columns",
    "list resize",
    "list page",
    "list groups",
    "list group_page",
    "board page",
    "board columns",
    "board lanes",
    "board lane_page",
    "calendar mode",
    "timeline page",
    "timeline rows",
    "timeline zoom",
    "chart type",
  ]);
});

test("every option has the typed shape and defaults of its type", () => {
  const keys: Readonly<Record<OptionType["kind"], readonly string[]>> = { int: ["kind", "min", "max"], size: ["kind"], bool: ["kind"], enum: ["kind", "values"], name: ["kind", "max"] };
  const classes = VIEW_OPTIONS.devices.map((d) => d.name);
  for (const { at, kind, option } of OPTIONS) {
    const { retired } = option;
    assert.deepEqual(Object.keys(option), ["type", "default", "devices", "prefer", ...(retired === undefined ? [] : ["retired"])], at);
    if (retired !== undefined) {
      const by = VIEW_OPTIONS.kinds[kind]?.[retired];
      assert.ok(by !== undefined && by.retired === undefined, `${at}: retired for ${retired}, an option in use`);
    }
    assert.deepEqual(Object.keys(option.type), keys[option.type.kind], at);
    assert.equal(typeof option.devices, "boolean", at);
    assert.ok(["none", "session", "layout", "device"].includes(option.prefer), at);
    if (typeof option.default !== "object") {
      assert.ok(accepts(option, option.default), at);
      continue;
    }
    assert.ok(option.devices, `${at}: a default per device class`);
    assert.ok(Object.hasOwn(option.default, "all"), `${at}: a general default`);
    for (const [name, value] of Object.entries(option.default)) {
      assert.ok(name === "all" || classes.includes(name), `${at}: ${name}`);
      assert.ok(accepts(option, value), `${at}: ${name}`);
    }
  }
});

test("the shared cases: an option takes a value exactly when view-options.json says so, for every type", () => {
  const { cases } = readJson(join(SPEC, "vectors/view-options.json")) as { readonly cases: readonly { readonly type: OptionType; readonly value: unknown; readonly takes: boolean; readonly why: string }[] };
  for (const kind of ["int", "size", "bool", "enum", "name"]) {
    for (const takes of [true, false]) assert.ok(cases.some((c) => c.type.kind === kind && c.takes === takes), `${kind}: the file holds a case for ${String(takes)}`);
  }
  const wrong = cases.filter(({ type, value, takes }) => accepts({ type, default: 0, devices: false, prefer: "none" }, value) !== takes).map((c) => `${c.type.kind} ${JSON.stringify(c.value)} should be ${String(c.takes)}: ${c.why}`);
  assert.deepEqual(wrong, []);
  assert.equal(accepts({ type: { kind: "bool" }, default: true, devices: false, prefer: "none" }, undefined), false, "nothing written, which JSON cannot say");
});
