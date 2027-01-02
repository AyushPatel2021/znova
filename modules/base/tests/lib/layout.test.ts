import assert from "node:assert/strict";
import { test } from "node:test";

import { addMonths, endOfMonth, formatDate, formatInstant, isoWeekOf, isoYearOf, monthsBetween, parseDate, parseInstant, weekdayOf } from "@znova/sdk/date";

import {
  cleanLayouts,
  COLUMN_WIDTH_MAX,
  COLUMN_WIDTH_MIN,
  COLUMNS_PER_SCREEN,
  DEVICE_KEY_MAX,
  DEVICE_UNUSED_DAYS,
  DEVICES_PER_SCREEN,
  FIELD_PATH_MAX,
  FOLDED_PER_SCREEN,
  GROUP_KEY_MAX,
  layoutProblem,
  pruneLayouts,
  SCREEN_KEY_MAX,
  SORT_TERMS_PER_SCREEN,
  type DeviceEntry,
  type Layouts,
} from "../../lib/layout.ts";

/** `n` device entries `d0`..`d<n-1>`, each a table, used on `used`. */
function devices(n: number, used = "2026-12-01"): Record<string, DeviceEntry> {
  return Object.fromEntries(Array.from({ length: n }, (_, i) => [`d${i}`, { presentation: "table", used }]));
}

test("the bounds are the decided ones", () => {
  assert.equal(DEVICES_PER_SCREEN, 8);
  assert.equal(DEVICE_UNUSED_DAYS, 90);
  assert.equal(DEVICE_KEY_MAX, 64);
});

test("an empty value and a full entry keep the contract", () => {
  assert.equal(layoutProblem(null), true);
  assert.equal(layoutProblem({}), true);
  const full: Layouts = {
    "contacts:contact_list": {
      columns: [{ field: "name", width: 240 }, { field: "company.name" }],
      sort: [{ field: "name" }, { field: "created_at", desc: true }],
      folded: ["done", null],
      devices: { "f3a9-B_2": { presentation: "cards", used: "2026-12-25" } },
    },
    "contacts:contact_board": {},
  };
  assert.equal(layoutProblem(full), true);
});

test("eight devices on a screen pass, nine are refused with the bound named", () => {
  assert.equal(layoutProblem({ "contacts:contact_list": { devices: devices(DEVICES_PER_SCREEN) } }), true);
  assert.equal(
    layoutProblem({ "contacts:contact_list": { devices: devices(DEVICES_PER_SCREEN + 1) } }),
    "Screen contacts:contact_list keeps 9 devices; at most 8, the most recently used",
  );
});

test("a device key of 64 characters passes, 65 are refused, and so are other characters", () => {
  const at = (key: string): true | string => layoutProblem({ "a:b": { devices: { [key]: { presentation: "table", used: "2026-01-01" } } } });
  assert.equal(at("k".repeat(DEVICE_KEY_MAX)), true);
  assert.equal(at("k".repeat(DEVICE_KEY_MAX + 1)), "Screen a:b has a device key of 65 characters; at most 64");
  assert.match(at("phone one") as string, /outside letters, digits/);
  assert.match(at("") as string, /outside letters, digits/);
});

test("a malformed shape is refused, naming the first thing wrong", () => {
  const cases: [unknown, RegExp][] = [
    [[], /not an object of screens/],
    ["x", /not an object of screens/],
    [{ "contact list": {} }, /is not a view name/],
    [{ [`a:${"b".repeat(SCREEN_KEY_MAX)}`]: {} }, /at most 134/],
    [{ "a:b": [] }, /Screen a:b is not an object/],
    [{ "a:b": { widths: {} } }, /unknown key "widths"/],
    [{ "a:b": { columns: {} } }, /columns is not a list/],
    [{ "a:b": { columns: ["name"] } }, /column 1 is not an object/],
    [{ "a:b": { columns: [{ width: 100 }] } }, /column 1 names no field/],
    [{ "a:b": { columns: [{ field: "Name" }] } }, /not a field path/],
    [{ "a:b": { columns: [{ field: `a${"b".repeat(FIELD_PATH_MAX)}` }] } }, /at most 255/],
    [{ "a:b": { columns: [{ field: "name", hidden: true }] } }, /unknown key "hidden"/],
    [{ "a:b": { columns: [{ field: "name" }, { field: "name" }] } }, /column 2 repeats the field name/],
    [{ "a:b": { columns: [{ field: "name", width: COLUMN_WIDTH_MIN - 1 }] } }, /width outside 16 to 4096/],
    [{ "a:b": { columns: [{ field: "name", width: COLUMN_WIDTH_MAX + 1 }] } }, /width outside/],
    [{ "a:b": { columns: [{ field: "name", width: 100.5 }] } }, /width outside/],
    [{ "a:b": { columns: [{ field: "name", width: "100" }] } }, /width outside/],
    [{ "a:b": { sort: [{ field: "name", desc: "yes" }] } }, /desc that is not true or false/],
    [{ "a:b": { sort: [{ field: "name", dir: "asc" }] } }, /unknown key "dir"/],
    [{ "a:b": { folded: "done" } }, /folded is not a list/],
    [{ "a:b": { folded: [3] } }, /not a text key or null/],
    [{ "a:b": { folded: ["x".repeat(GROUP_KEY_MAX + 1)] } }, /at most 255/],
    [{ "a:b": { folded: ["done", "done"] } }, /repeats a folded column/],
    [{ "a:b": { devices: [] } }, /devices is not an object/],
    [{ "a:b": { devices: { p: "table" } } }, /device p is not an object/],
    [{ "a:b": { devices: { p: { presentation: "grid", used: "2026-01-01" } } } }, /other than cards or table/],
    [{ "a:b": { devices: { p: { presentation: "table" } } } }, /used day that is not a date/],
    [{ "a:b": { devices: { p: { presentation: "table", used: "2026-02-30" } } } }, /used day that is not a date/],
    [{ "a:b": { devices: { p: { presentation: "table", used: "2026-01-01", seen: 1 } } } }, /unknown key "seen"/],
  ];
  for (const [value, expected] of cases) assert.match(layoutProblem(value) as string, expected, JSON.stringify(value).slice(0, 80));
  // The edges themselves pass.
  const edge = { "a:b": { columns: [{ field: `a${"b".repeat(FIELD_PATH_MAX - 1)}`, width: COLUMN_WIDTH_MIN }, { field: "c", width: COLUMN_WIDTH_MAX }], folded: ["x".repeat(GROUP_KEY_MAX)] } };
  assert.equal(layoutProblem(edge), true);
  assert.equal(layoutProblem({ [`a:${"b".repeat(SCREEN_KEY_MAX - 2)}`]: {} }), true);
});

test("a screen key runs to 134 characters, a generated view's id, and 135 is refused", () => {
  const module = `a${"b".repeat(62)}`;
  const generated = `${module}:${`c${"d".repeat(62)}`}_search`;
  assert.equal(generated.length, 134);
  assert.equal(SCREEN_KEY_MAX, 134);
  assert.equal(layoutProblem({ [generated]: {} }), true);
  assert.equal(layoutProblem({ [`${generated}e`]: {} }), "A screen key has 135 characters; at most 134");
});

test("a key named __proto__ from parsed JSON is checked like any other", () => {
  const parsed = JSON.parse('{"a:b": {"devices": {"__proto__": {"presentation": "grid", "used": "2026-01-01"}}}}') as unknown;
  assert.match(layoutProblem(parsed) as string, /device __proto__ has a presentation other than cards or table/);
  assert.match(layoutProblem(JSON.parse('{"__proto__": {}}') as unknown) as string, /is not a view name/);
});

test("a device's used day is a calendar date of the years 1 to 9999", () => {
  const layout = (used: string): Layouts => ({ "a:list": { devices: devices(1, used) } });
  for (const used of ["0001-01-01", "1969-12-31", "2000-02-29", "2024-02-29", "9999-12-31"]) assert.equal(layoutProblem(layout(used)), true, used);
  for (const used of ["2023-02-29", "1900-02-29", "0000-03-01", "2026-13-01", "2026-00-10", "2026-1-1", "26-01-01", "2026-01-01T00:00"]) {
    assert.match(layoutProblem(layout(used)) as string, /has a used day that is not a date such as 2026-12-31/, used);
  }
});

test("pruneLayouts drops devices unused for 90 days, keeps the 8 most recent and always the current one", () => {
  const day = "2026-12-25";
  const panes: Layouts = {
    "a:list": {
      columns: [{ field: "name", width: 200 }],
      devices: {
        old: { presentation: "table", used: "2026-09-26" }, // 90 days before day: dropped
        edge: { presentation: "cards", used: "2026-09-27" }, // 89 days: kept
        ...devices(9, "2026-12-20"),
        me: { presentation: "cards", used: "2025-01-01" }, // the current device: kept whatever its day
      },
    },
    "a:board": { folded: ["done"] },
  };
  const pruned = pruneLayouts(panes, "me", day);
  const kept = pruned["a:list"]?.devices ?? {};
  assert.equal(Object.keys(kept).length, DEVICES_PER_SCREEN);
  assert.deepEqual(Object.keys(kept), ["me", "d0", "d1", "d2", "d3", "d4", "d5", "d6"]);
  assert.deepEqual(pruned["a:list"]?.columns, [{ field: "name", width: 200 }]);
  assert.deepEqual(pruned["a:board"], { folded: ["done"] });
  assert.equal(layoutProblem(pruned), true);

  const few = pruneLayouts({ "a:list": { devices: { old: { presentation: "table", used: "2026-09-26" }, edge: { presentation: "cards", used: "2026-09-27" } } } }, "me", day);
  assert.deepEqual(Object.keys(few["a:list"]?.devices ?? {}), ["edge"]);
  assert.throws(() => pruneLayouts({}, "me", "today"), /not a date/);
});

test("256 columns and 256 folded columns on a screen pass, 257 are refused with the bound named", () => {
  const columns = (n: number) => Array.from({ length: n }, (_, i) => ({ field: `f${i}` }));
  const folded = (n: number) => Array.from({ length: n }, (_, i) => `g${i}`);
  assert.equal(COLUMNS_PER_SCREEN, 256);
  assert.equal(FOLDED_PER_SCREEN, 256);
  assert.equal(layoutProblem({ "a:b": { columns: columns(COLUMNS_PER_SCREEN), folded: folded(FOLDED_PER_SCREEN) } }), true);
  assert.equal(layoutProblem({ "a:b": { columns: columns(COLUMNS_PER_SCREEN + 1) } }), "Screen a:b keeps 257 columns; at most 256");
  assert.equal(layoutProblem({ "a:b": { folded: folded(FOLDED_PER_SCREEN + 1) } }), "Screen a:b keeps 257 folded columns; at most 256");
});

test("256 sort terms on a screen pass, 257 are refused, and so is a field sorted twice", () => {
  const sort = (n: number) => Array.from({ length: n }, (_, i) => ({ field: `f${i}` }));
  assert.equal(SORT_TERMS_PER_SCREEN, 256);
  assert.equal(layoutProblem({ "a:b": { sort: sort(SORT_TERMS_PER_SCREEN) } }), true);
  assert.equal(layoutProblem({ "a:b": { sort: sort(SORT_TERMS_PER_SCREEN + 1) } }), "Screen a:b keeps 257 sort terms; at most 256");
  assert.equal(
    layoutProblem({ "a:b": { sort: [{ field: "name" }, { field: "name", desc: true }] } }),
    "Screen a:b: sort term 2 repeats the field name",
  );
});

test("cleanLayouts keeps the screens that keep the contract and leaves out every other one", () => {
  const good = { columns: [{ field: "name", width: 200 }], devices: devices(2) };
  const stored = JSON.parse(JSON.stringify({ "a:list": good, "a:board": { folded: [3] }, "a:form": { devices: devices(9) }, "not a screen": {}, "a:other": { panels: [] } })) as unknown;
  assert.deepEqual(cleanLayouts(stored), { "a:list": good });
  for (const unusable of [null, "x", 3, [], [{ "a:list": good }]]) assert.deepEqual(cleanLayouts(unusable), {}, JSON.stringify(unusable));
  assert.deepEqual(cleanLayouts(JSON.parse('{"__proto__": {}, "a:b": {}}') as unknown), { "a:b": {} });
  assert.equal(Object.getPrototypeOf(cleanLayouts(JSON.parse('{"__proto__": {"x": 1}}') as unknown)), Object.prototype);
  // pruneLayouts prunes devices first (a ninth device is the normal case: the client adds its own to eight),
  // then reads through cleanLayouts, so what the client saves always keeps the contract.
  const pruned = pruneLayouts(stored, "d0", "2026-12-25");
  assert.deepEqual(Object.keys(pruned), ["a:list", "a:form"]);
  assert.equal(Object.keys(pruned["a:form"]?.devices ?? {}).length, DEVICES_PER_SCREEN);
  assert.equal(layoutProblem(pruned), true);
  assert.deepEqual(pruneLayouts({ "a:b": { devices: { p: "table" } } }, "d0", "2026-12-25"), {}, "a malformed device leaves the screen to cleanLayouts");
  assert.deepEqual(pruneLayouts("garbage", "d0", "2026-12-25"), {});
});

test("pruneLayouts takes a device used after the day as used on the day, so it ages from today", () => {
  const panes: Layouts = {
    "a:list": {
      devices: {
        skewed: { presentation: "table", used: "2027-06-01" },
        ...devices(8, "2026-12-24"),
      },
    },
  };
  const pruned = pruneLayouts(panes, "d0", "2026-12-25");
  const kept = pruned["a:list"]?.devices ?? {};
  assert.deepEqual(kept["skewed"], { presentation: "table", used: "2026-12-25" });
  assert.deepEqual(Object.keys(kept), ["d0", "skewed", "d1", "d2", "d3", "d4", "d5", "d6"]);
  // 90 days later it is dropped like any other, instead of holding its place until mid 2027.
  const later = pruneLayouts(pruned, "d0", "2027-03-25");
  assert.deepEqual(Object.keys(later["a:list"]?.devices ?? {}), ["d0"]);
});

// The library's vectors run under Node (packages/sdk/test/date.test.ts). `zn test` runs this file in QuickJS, the engine
// production has, so a sample of each kind is here.
test("the date library gives the same answers in the engine", () => {
  const months: [string, number, string][] = [
    ["2026-01-31", 1, "2026-02-28"],
    ["2024-01-31", 1, "2024-02-29"],
    ["2024-02-29", 12, "2025-02-28"],
    ["2026-03-31", -1, "2026-02-28"],
    ["1969-11-30", 3, "1970-02-28"],
  ];
  for (const [from, n, to] of months) {
    const day = parseDate(from) ?? NaN;
    assert.equal(formatDate(addMonths(day, n)), to, from);
    assert.equal(monthsBetween(day, addMonths(day, n)), n, from);
  }
  assert.equal(formatDate(endOfMonth(parseDate("2000-02-01") ?? NaN)), "2000-02-29");
  // A week belongs to the year its Thursday is in.
  const friday = parseDate("2021-01-01") ?? NaN;
  assert.deepEqual([weekdayOf(friday), isoYearOf(friday), isoWeekOf(friday)], [5, 2020, 53]);
  assert.deepEqual([parseDate("0001-01-01"), parseDate("9999-12-31"), parseDate("2023-02-29")], [-719162, 2932896, null]);
  assert.equal(parseInstant("2026-07-01T00:00:00.000001+05:45"), 1782843300000.001);
  assert.equal(formatInstant(1782843300000.001), "2026-06-30T18:15:00.000001Z");
  assert.equal(formatInstant(-0.001), "1969-12-31T23:59:59.999999Z");
  assert.throws(() => addMonths(0.5, 1), (error) => error instanceof RangeError && error.message === "addMonths: a date is a whole number of days since 1970-01-01");
});
