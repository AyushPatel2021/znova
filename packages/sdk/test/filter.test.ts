import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { and, cond, ctx, date, defineModel, f, type Filter, type FilterJson, type LooseFields, not, or, type SystemColumns } from "../src/index.ts";
import { SYSTEM_COLUMNS } from "../src/model.ts";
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
  const Team = defineModel("crm:team", { label: "Team", help: "A group of people", fields: { name: f.string({ help: "Name", pii: false }) } });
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
