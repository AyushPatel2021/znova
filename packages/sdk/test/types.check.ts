// Compile-time tests: `tsc -p packages/sdk` fails if a line marked @ts-expect-error compiles, or if a
// valid line does not. Never executed.

import { and, check, cond, ctx, date, defineModel, f, type Filter, modelRef, not, or, rule, unique } from "../src/index.ts";

const Lead = defineModel(
  "crm:lead",
  {
    label: "Lead",
    help: "A potential deal",
    fields: {
      name: f.string({ help: "Title", pii: false, required: true }),
      fee: f.decimal({ help: "Expected fee", precision: 12, scale: 2 }),
      probability: f.int({ help: "Chance in percent", default: 10 }),
      state: f.enum({ help: "Stage", values: { new: "New", won: "Won", lost: "Lost" }, default: "new" }),
      owner: f.ref({ help: "Salesperson", target: "base:user" }),
      closed_on: f.date({ help: "Closing day", pii: false }),
      active: f.bool({ help: "Shown in lists", default: true }),
      notes: f.json({ help: "Free data", pii: false }),
    },
  },
  {
    display: "name",
    order: [{ field: "closed_on", desc: true }],
    capabilities: { search: ["name"], embed: ["name", "owner.name"], immutableWhen: cond("state", "in", ["won", "lost"]) },
    constraints: [
      unique("name_unique", ["name"], "Two leads cannot share a title"),
      check("fee_positive", or(cond("fee", "=", null), cond("fee", ">=", 0)), "The fee cannot be negative"),
    ],
  },
);

type LeadFields = typeof Lead.fields;

export const typed: readonly Filter<LeadFields>[] = [
  cond("name", "icontains", "big"),
  cond("state", "=", "won"),
  cond("state", "not_in", ["lost"]),
  cond("fee", ">", "1000.50"),
  cond("probability", "<=", 90),
  cond("owner", "=", ctx("user")),
  cond("owner", "in", ctx("companies")),
  cond("owner.name", "starts_with", "A"),
  cond("closed_on", ">=", date("today-30d")),
  cond("notes", "!=", null),
  cond("active", "=", true),
  and(cond("name", "!=", null), not(cond("state", "=", "lost"))),
  and(),
  cond("id", "in", ctx("companies")),
  cond("id", "=", ctx("user")),
  cond("id", "not_in", [1, 2]),
  cond("version", ">", 3),
  cond("created_at", ">=", date("today-7d")),
  cond("updated_at", "<", "2026-01-31T00:00:00Z"),
  cond("created_by", "=", ctx("user")),
  cond("updated_by", "!=", null),
  cond("owner.id", "=", ctx("user")),
  cond("owner.created_at", ">", date("today")),
];

export const wrong: readonly Filter<LeadFields>[] = [
  // @ts-expect-error unknown field
  cond("nam", "=", "x"),
  // @ts-expect-error enum value not declared
  cond("state", "=", "open"),
  // @ts-expect-error text operator on a number
  cond("probability", "contains", "1"),
  // @ts-expect-error ordering on a boolean
  cond("active", ">", true),
  // @ts-expect-error "in" needs a list
  cond("state", "in", "won"),
  // @ts-expect-error a list only with "in"
  cond("probability", "=", [1]),
  // @ts-expect-error only null compares with json
  cond("notes", "=", "x"),
  // @ts-expect-error no traversal through a scalar
  cond("name.length", "=", 1),
  // @ts-expect-error a date placeholder on a reference
  cond("owner", "=", date("today")),
  // @ts-expect-error malformed relative date
  cond("closed_on", "<", date("yesterday")),
  // @ts-expect-error nested mistakes are caught too
  and(cond("state", "=", "won"), not(cond("fee", "=", true))),
  // @ts-expect-error an id is compared, not ordered
  cond("id", ">", 3),
  // @ts-expect-error an id is a number
  cond("id", "=", "3"),
  // @ts-expect-error a date placeholder on an id
  cond("created_by", "=", date("today")),
  // @ts-expect-error no path continues past a system column
  cond("created_by.name", "=", "x"),
  // @ts-expect-error tenant_id is structural, never named
  cond("tenant_id", "=", 1),
  // @ts-expect-error the SDK types ints without $ctx, like f.int
  cond("version", "=", ctx("user")),
  // @ts-expect-error text operators do not apply to datetimes
  cond("created_at", "contains", "2026"),
];

defineModel(
  "crm:stage",
  { label: "Stage", help: "A pipeline step", fields: { name: f.string({ help: "Name", pii: false }) } },
  {
    // @ts-expect-error display must be a field of this model
    display: "title",
    constraints: [
      // @ts-expect-error unique() names fields of this model only
      unique("u", ["title"], "m"),
      // @ts-expect-error check() filters on fields of this model only
      check("c", cond("title", "=", "x"), "m"),
      // @ts-expect-error check() rejects values that do not fit the field
      check("d", cond("name", "=", 3), "m"),
      unique("v", ["name"], "m"),
      check("e", cond("name", "!=", null), "m"),
    ],
  },
);

defineModel("crm:tag", {
  label: "Tag",
  help: "A label",
  // @ts-expect-error pii is mandatory on string-like fields
  fields: { name: f.string({ help: "Name" }) },
});

// @ts-expect-error pii is mandatory on json fields
f.json({ help: "x" });
// @ts-expect-error pii is mandatory on file fields
f.file({ help: "x" });
// @ts-expect-error references have no default
f.ref({ help: "x", target: "a:b", default: 1 });
// @ts-expect-error the enum default must be one of its keys
f.enum({ help: "x", values: { a: "A" }, default: "b" });

rule(Lead, { name: "own", ops: { read: true }, filter: cond("owner", "=", ctx("user")) });
// @ts-expect-error a rule filter names fields of its model
rule(Lead, { name: "own", ops: { read: true }, filter: cond("customer", "=", ctx("user")) });
rule(modelRef("contacts:contact"), { name: "any", ops: { read: true }, filter: cond("company.name", "=", "x") });
rule(Lead, { name: "members", ops: { read: true }, filter: cond("id", "in", ctx("companies")) });
// System columns are typed on a model of another module too.
rule(modelRef("contacts:contact"), { name: "mine", ops: { read: true }, filter: cond("created_by", "=", ctx("user")) });
// @ts-expect-error even through modelRef, an id is compared, not searched
rule(modelRef("contacts:contact"), { name: "bad", ops: { read: true }, filter: cond("id", "contains", "1") });
