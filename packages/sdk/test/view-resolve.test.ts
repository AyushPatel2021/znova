// The reader of a view's options (decisions 4.2 part 12): the session, the user's layout, the tenant, the view, then
// the kind's default; inside a layer the device class's value, then the general one; a value the table no longer takes
// is skipped, never thrown.

import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { deviceOf, resolveOption, resolveOptions } from "@znova/sdk/api";
import type { OptionLayers, OptionValues } from "@znova/sdk/api";

import { accepts, type OptionType, VIEW_OPTIONS, type ViewOption, type ViewOptions } from "../src/view-options.ts";

const LAYERS = ["session", "layout", "tenant", "view"] as const;

/** A table whose kind `list` holds one option, `size`. */
function table(option: Partial<ViewOption>): ViewOptions {
  return { devices: VIEW_OPTIONS.devices, kinds: { list: { size: { type: { kind: "int", min: 0, max: 100 }, default: 80, devices: true, prefer: "session", ...option } } } };
}

/** Stored data of any shape, as a layer may hold after the table changed. */
function stale(values: Readonly<Record<string, unknown>>): OptionValues {
  return values as OptionValues;
}

test("the first layer with a value wins: session, layout, tenant, view, the kind's default", () => {
  const values = { session: 1, layout: 2, tenant: 3, view: 4 };
  let layers: OptionLayers = { session: { page: 1 }, layout: { page: 2 }, tenant: { page: 3 }, view: { page: 4 } };
  for (const layer of LAYERS) {
    assert.equal(resolveOption("list", "page", "desktop", layers), values[layer], layer);
    layers = { ...layers, [layer]: {} };
  }
  assert.equal(resolveOption("list", "page", "desktop", layers), 80);
  assert.equal(resolveOption("list", "page", "desktop", {}), 80);
});

test("the default is the device class's, then the general one", () => {
  assert.equal(resolveOption("board", "page", "phone", {}), 10);
  assert.equal(resolveOption("board", "page", "tablet", {}), 20);
  assert.equal(resolveOption("list", "presentation", "phone", {}), "cards");
  assert.equal(resolveOption("list", "presentation", "desktop", {}), "table");
  assert.equal(resolveOption("list", "resize", "phone", {}), true);
});

test("inside a layer the class's value wins over the general one, and a higher layer's general over a lower layer's class", () => {
  const view = { page: { all: 40, phone: 10 } };
  assert.equal(resolveOption("list", "page", "phone", { view }), 10);
  assert.equal(resolveOption("list", "page", "tablet", { view }), 40);
  assert.equal(resolveOption("list", "page", "phone", { session: { page: 50 }, view }), 50);
  assert.equal(resolveOption("list", "page", "phone", { session: { page: { all: 50 } }, view }), 50);
  // A layer with neither the class nor a general value has none for this device.
  assert.equal(resolveOption("list", "page", "phone", { session: { page: { tablet: 50 } }, view }), 10);
});

test("a class's value the option no longer takes gives way to the same layer's general one, then to the next layer", () => {
  const view = { page: 4 };
  assert.equal(resolveOption("list", "page", "phone", { layout: { page: { all: 30, phone: 0 } }, view }), 30);
  assert.equal(resolveOption("list", "page", "phone", { layout: { page: { all: 0, phone: 0 } }, view }), 4);
});

test("a value per device class on an option with one value for every device is skipped whole", () => {
  assert.equal(resolveOption("calendar", "mode", "phone", { layout: { mode: { all: "day", phone: "week" } }, view: { mode: "week" } }), "week");
  assert.equal(resolveOption("calendar", "mode", "phone", { layout: { mode: { phone: "day" } } }), "month");
});

test("the session and the layout of an option that is no preference are ignored, the tenant and the view are not", () => {
  const own = { session: { sticky_columns: 5 }, layout: { sticky_columns: 6 } };
  assert.equal(resolveOption("list", "sticky_columns", "desktop", { ...own, view: { sticky_columns: 2 } }), 2);
  assert.equal(resolveOption("list", "sticky_columns", "desktop", { ...own, tenant: { sticky_columns: 3 }, view: { sticky_columns: 2 } }), 3);
  assert.equal(resolveOption("list", "sticky_columns", "desktop", own), 0);
});

test("a value the option no longer takes is skipped in every layer, never thrown", () => {
  const bad: readonly unknown[] = [0, 10_001, 1.5, Number.NaN, "40", true, null, [], [40], {}, { phone: null }, { phone: "40" }, { phone: { all: 40 } }, { watch: 40 }, { all: 0 }];
  for (const value of bad) {
    for (const layer of LAYERS) {
      assert.equal(resolveOption("list", "page", "phone", { [layer]: stale({ page: value }) }), 80, `${layer} ${JSON.stringify(value)}`);
      assert.equal(resolveOption("list", "page", "phone", { view: { page: 7 }, ...(layer === "view" ? {} : { [layer]: stale({ page: value }) }) }), 7, layer);
    }
  }
  assert.equal(resolveOption("list", "presentation", "desktop", { view: { presentation: "grid" } }), "table", "a value that left the list");
  // A whole layer that is not a map, and a device that is no class of the table.
  for (const layer of LAYERS) assert.equal(resolveOption("list", "page", "phone", { [layer]: null } as unknown as OptionLayers), 80);
  assert.equal(resolveOption("list", "page", "watch", { view: stale({ page: { all: 5, watch: 6 } }) }), 5);
  assert.equal(resolveOption("list", "page", "watch", { view: stale({ page: { watch: 6 } }) }), 80);
});

test("an unknown kind or option, or a name every object inherits, has no value", () => {
  for (const [kind, name] of [["bord", "page"], ["list", "wide"], ["list", "constructor"], ["constructor", "name"], ["constructor", "constructor"], ["__proto__", "toString"], ["mail:timeline", "page"]] as const) {
    assert.equal(resolveOption(kind, name, "phone", { view: stale({ [name]: 5 }) }), undefined, `${kind} ${name}`);
  }
  assert.deepEqual(resolveOptions("constructor", "phone", {}), {});
  assert.deepEqual(resolveOptions("mail:timeline", "phone", {}), {});
  // A layer is read by its own names: an option called as an inherited one takes nothing from the prototype.
  const size: ViewOption = { type: { kind: "size" }, default: 3, devices: true, prefer: "layout" };
  const odd: ViewOptions = { devices: [{ name: "constructor" }], kinds: { list: { ["constructor"]: size } } };
  assert.equal(resolveOption("list", "constructor", "constructor", { layout: {}, view: stale({ constructor: {} }) }, odd), 3);
});

test("a default of null, the client decides, resolves to undefined and leaves the option out of the whole", () => {
  const open = table({ default: null as unknown as number });
  assert.equal(resolveOption("list", "size", "phone", {}, open), undefined);
  assert.equal(resolveOption("list", "size", "phone", { view: { size: 5 } }, open), 5);
  assert.deepEqual(resolveOptions("list", "phone", {}, open), {});
});

test("resolveOptions gives every option of the kind at once", () => {
  assert.deepEqual(resolveOptions("list", "phone", {}), { presentation: "cards", sticky_columns: 1, resize: true, page: 80, groups: 20, group_page: 80 });
  assert.deepEqual(resolveOptions("list", "desktop", { session: { page: 40 }, layout: { presentation: "cards" }, view: { page: 60, sticky_columns: { all: 2, phone: 0 }, wide: 1 } }), {
    presentation: "cards",
    sticky_columns: 2,
    resize: true,
    page: 40,
    groups: 20,
    group_page: 80,
  });
  for (const [kind, options] of Object.entries(VIEW_OPTIONS.kinds)) {
    for (const { name } of VIEW_OPTIONS.devices) assert.deepEqual(Object.keys(resolveOptions(kind, name, {})), Object.keys(options), `${kind} ${name}`);
  }
});

test("a width falls in the first class that holds it, else the last", () => {
  for (const [width, name] of [[0, "phone"], [599, "phone"], [599.5, "tablet"], [600, "tablet"], [1023, "tablet"], [1024, "desktop"], [100_000, "desktop"], [Number.POSITIVE_INFINITY, "desktop"], [Number.NaN, "desktop"]] as const) {
    assert.equal(deviceOf(width), name, String(width));
  }
});

test("accepts takes exactly the values of an option's type", () => {
  const of = (type: OptionType, value: unknown): boolean => accepts({ type, default: 0, devices: false, prefer: "none" }, value);
  const cases: readonly (readonly [OptionType, readonly unknown[], readonly unknown[]])[] = [
    [{ kind: "int", min: 2, max: 8 }, [2, 8], [1, 9, 2.5, "2", true, null, undefined, [2]]],
    [{ kind: "size" }, [1, 10_000], [0, 10_001, -1, 1.5, "1", true]],
    [{ kind: "bool" }, [true, false], [1, 0, "true", null]],
    [{ kind: "enum", values: ["cards", "table"] }, ["cards", "table"], ["Cards", "", 0, true, ["cards"]]],
    [{ kind: "name", max: 4 }, ["a", "a_1", "abcd"], ["abcde", "", "A", "1a", "_a", "a-b", "a\n", 1, ["a"]]],
  ];
  for (const [type, good, bad] of cases) {
    for (const value of good) assert.equal(of(type, value), true, `${type.kind} ${JSON.stringify(value)}`);
    for (const value of bad) assert.equal(of(type, value), false, `${type.kind} ${JSON.stringify(value)}`);
  }
});

test("the client's entry loads in a browser: at run time it reaches files of the SDK only, the table as JSON", () => {
  const src = join(import.meta.dirname, "../src");
  const reached = new Set<string>();
  const walk = (file: string): void => {
    if (reached.has(file)) return;
    reached.add(file);
    assert.ok(existsSync(join(src, file)), `${file} is a file of the SDK's src/`);
    if (!file.endsWith(".ts")) return;
    for (const [, target = ""] of readFileSync(join(src, file), "utf8").matchAll(/^(?:import|export)(?! type\b)[^;]*? from "([^"]+)"/gm)) walk(target.replace(/^\.\//, ""));
  };
  walk("api.ts");
  assert.deepEqual([...reached].sort(), ["api.ts", "view-limits.ts", "view-options.json", "view-options.ts", "view-resolve.ts"]);
});
