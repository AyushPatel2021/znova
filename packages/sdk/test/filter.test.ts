import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { and, cond, ctx, date, defineModule, defineSchedule, f, type Filter, type FilterJson, type LooseFields, model, not, or, type SystemColumns, within } from "../src/index.ts";
import { chainDef } from "../src/chain.ts";
import { emitTemplate } from "../src/emit.ts";
import { declaredAst } from "../src/filter.ts";
import { check, defineModel, type Model, SYSTEM_COLUMNS } from "../src/model.ts";
import { readJson, SPEC } from "./helpers.ts";

type Any = Filter<LooseFields>;
// Loose filters type-check any path; these tests exercise the runtime checks behind the types.
const raw = cond as unknown as (path: string, op: string, value: unknown) => Any;

test("the builder writes exactly the shared filter vectors", () => {
  const built: readonly Any[] = [
    cond("name", "=", "Ada"),
    cond("state", "in", ["new", "won"]),
    cond("state", "not_in", []),
    cond("customer", "=", null),
    cond("customer", "!=", null),
    cond("active", "=", true),
    cond("fee", ">=", 1000),
    cond("fee", "<", "12.50"),
    cond("stage.name", "icontains", "proposal"),
    cond("name", "contains", "%_"),
    cond("name", "starts_with", "A"),
    cond("owner", "=", ctx("user")),
    cond("company", "in", ctx("companies")),
    cond("company", "=", ctx("company")),
    cond("closed_on", ">=", date("today-30d")),
    cond("closed_on", "<", date("today+1m")),
    cond("due_on", "=", date("today")),
    and(),
    or(),
    not(cond("active", "=", false)),
    and(cond("state", "in", ["new", "won"]), or(cond("stage.name", "icontains", "proposal"), cond("fee", ">=", 1000)), not(cond("owner", "=", ctx("user")))),
    within({ start: "starts_at", end: "ends_at", from: "2026-03-01T00:00:00+01:00", to: "2026-04-01T00:00:00+02:00" }),
    within({ start: "due_on", from: "2026-03-01", to: "2026-03-08" }),
    and(cond("state", "=", "open"), or(within({ start: "starts_at", end: "ends_at", from: "2026-03-01", to: "2026-03-02" }), not(within({ start: "due_on", from: "2026-01-01", to: "2027-01-01" })))),
  ];
  const vectors = readJson(join(SPEC, "vectors/filters.json")) as { valid: FilterJson[] };
  assert.deepEqual(
    built.map((f) => f.ast),
    vectors.valid,
  );
});

test("runtime checks match the engine's parser", () => {
  const cases: readonly [() => unknown, RegExp][] = [
    [() => raw("a..b", "=", 1), /malformed filter path/],
    [() => raw("", "=", 1), /malformed filter path/],
    [() => raw("a", "~", 1), /unknown operator "~"/],
    [() => raw("a", "in", 3), /"in" on a needs a list/],
    [() => raw("a", "=", [1]), /a list is only valid with "in"/],
    [() => raw("a", "<", null), /cannot compare with null or a boolean/],
    [() => raw("a", ">", true), /cannot compare with null or a boolean/],
    [() => raw("a", "in", [[1]]), /lists cannot be nested/],
    [() => raw("a", "=", { $date: "yesterday" }), /invalid relative date/],
    [() => date("today-0d" as "today"), /invalid relative date/],
    [() => ctx("root" as "user"), /unknown context value/],
  ];
  for (const [fn, message] of cases) {
    assert.throws(fn, message);
  }
});

test("typed paths offer exactly the system columns a filter may name", () => {
  // Exhaustive by type: a column added to or missing from `SystemColumns` fails the typecheck here.
  const offered: { readonly [K in keyof SystemColumns]: true } = {
    id: true,
    version: true,
    created_at: true,
    updated_at: true,
    created_by: true,
    updated_by: true,
  };
  assert.deepEqual(
    Object.keys(offered),
    SYSTEM_COLUMNS.filter((column) => column !== "tenant_id"),
  );
});

test("a typed filter on a system column writes the plain condition", () => {
  const Team = model("crm:team", { label: "Team", help: "A group of people", fields: { name: f.string("Name").help("Name").pii(false) } });
  const members: Filter<typeof Team.fields> = cond("id", "in", ctx("companies"));
  const recent: Filter<typeof Team.fields> = and(cond("created_at", ">=", date("today-7d")), cond("created_by", "=", ctx("user")));
  assert.deepEqual(members.ast, ["id", "in", { $ctx: "companies" }]);
  assert.deepEqual(recent.ast, {
    and: [
      ["created_at", ">=", { $date: "today-7d" }],
      ["created_by", "=", { $ctx: "user" }],
    ],
  });
});

// ── The window node | docs/decisions.md 4.2 part 3, #603 ──

test("a window spans fields of the model itself, never a path or the same field twice (ZN-F217)", () => {
  const loose = within as unknown as (def: Record<string, unknown>) => Any;
  const cases: readonly [Record<string, unknown>, RegExp][] = [
    [{ start: "owner.since", from: "a", to: "b" }, /ZN-F217: the window's start "owner\.since" is not a field of the model itself/],
    [{ start: "due_on", end: "a.b", from: "a", to: "b" }, /ZN-F217: the window's end "a\.b" is not a field/],
    [{ start: "", from: "a", to: "b" }, /ZN-F217: the window's start "" is not a field/],
    [{ start: 3, from: "a", to: "b" }, /ZN-F217: the window's start 3 is not a field/],
    [{ start: "due_on", end: "due_on", from: "a", to: "b" }, /ZN-F217: the window's end "due_on" is its start/],
    [{ start: "due_on", from: 20260301, to: "b" }, /the window's from is 20260301, not a date or an instant/],
    [{ start: "due_on", from: "a", to: null }, /the window's to is null, not a date or an instant/],
  ];
  for (const [def, message] of cases) {
    assert.throws(() => loose(def), message, JSON.stringify(def));
  }
  // The bounds are any text: the engine checks them against the fields' kinds.
  assert.deepEqual(loose({ start: "due_on", from: "", to: "next week" }).ast, { window: { start: "due_on", from: "", to: "next week" } });
});

test("a window in a declared filter is ZN-F219 at its pointer, at every site", () => {
  // `defineModel` and `check`, internal since #400, are what `model()` builds on; they take manifest fields.
  const fields = { due_on: chainDef("crm:lead", "due_on", f.date("Due on").help("Due").pii(false)), state: chainDef("crm:lead", "state", f.enum("State", { open: "Open", won: "Won" }).help("Stage")) };
  type F = typeof fields;
  const Lead = defineModel("crm:lead", { label: "Lead", help: "A lead", fields });
  const span: Filter<F> = within({ start: "due_on", from: "2026-01-01", to: "2026-02-01" });
  const open: Filter<F> = cond("state", "=", "open");
  const Deal = defineModel("crm:deal", { label: "Deal", help: "A deal", fields }, { capabilities: { immutableWhen: or(open, not(span)) } });
  const module = defineModule({ name: "crm", version: "0.1.0", framework: "^0.1", label: "Crm", summary: "Test module", depends: [] });
  const sites: readonly [() => unknown, RegExp][] = [
    [() => check<F>("in_month", and(open, span), "m"), /ZN-F219: check constraint in_month holds a window at \/and\/1\/window/],
    [
      () => emitTemplate({ module, models: [Deal as unknown as Model], extensions: [], schedules: [] }),
      /ZN-F219: immutable_when holds a window at \/or\/1\/not\/window/,
    ],
    [
      () => defineSchedule({ name: "nightly", label: "Nightly", help: "Looks at leads", cron: "0 2 * * *", function: "nightly", runAs: "crm:user", model: Lead, filter: span }),
      /ZN-F219: the filter of schedule nightly holds a window at \/window/,
    ],
  ];
  for (const [site, message] of sites) {
    assert.throws(site, message);
  }
  // Without a window, the declared AST is the filter's own.
  assert.equal(declaredAst(open, "rule own"), open.ast);
});
