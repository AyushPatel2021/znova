// The view options table (decisions 4.2 part 12): `view-options.json` has exactly the shape `view-options.ts` types, and
// every default is a value of its option's type. zn-engine refuses a malformed file with each rule's own message
// (`crates/zn-engine/src/view_options/tests.rs`); this test proves the SDK's cast of the same bytes.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { OptionScalar } from "../src/manifest.ts";
import { MAX_VIEW_PAGE } from "../src/view-limits.ts";
import { VIEW_OPTIONS } from "../src/view-options.ts";
import type { OptionType } from "../src/view-options.ts";

/** Each option with its kind and name. */
const OPTIONS = Object.entries(VIEW_OPTIONS.kinds).flatMap(([kind, options]) =>
  Object.entries(options).map(([name, option]) => ({ at: `${kind} ${name}`, kind, name, option })),
);

/** Whether `value` is a value of `type`. */
function fits(type: OptionType, value: OptionScalar): boolean {
  switch (type.kind) {
    case "int":
      return Number.isInteger(value) && Number(value) >= type.min && Number(value) <= type.max;
    case "bool":
      return typeof value === "boolean";
    case "enum":
      return typeof value === "string" && type.values.includes(value);
    case "name":
      return typeof value === "string" && value.length <= type.max && /^[a-z][a-z0-9_]*$/.test(value);
  }
}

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
  const keys: Readonly<Record<OptionType["kind"], readonly string[]>> = { int: ["kind", "min", "max"], bool: ["kind"], enum: ["kind", "values"], name: ["kind", "max"] };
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
      assert.ok(fits(option.type, option.default), at);
      continue;
    }
    assert.ok(option.devices, `${at}: a default per device class`);
    assert.ok(Object.hasOwn(option.default, "all"), `${at}: a general default`);
    for (const [name, value] of Object.entries(option.default)) {
      assert.ok(name === "all" || classes.includes(name), `${at}: ${name}`);
      assert.ok(fits(option.type, value), `${at}: ${name}`);
    }
  }
});

test("every page of a read runs from 1 to MAX_VIEW_PAGE, the same on every device", () => {
  const sizes = OPTIONS.filter((o) => o.option.type.kind === "int" && o.name !== "sticky_columns");
  assert.equal(sizes.length, 9);
  for (const { at, option } of sizes) {
    assert.deepEqual(option.type, { kind: "int", min: 1, max: MAX_VIEW_PAGE }, at);
    assert.equal(option.devices, false, at);
  }
});
