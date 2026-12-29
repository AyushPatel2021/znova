// Compile-time tests: `tsc -p packages/sdk` fails if a line marked @ts-expect-error compiles, or if a
// valid line does not. Never executed.

import { and, cond, ctx, date, f, type FieldDef, type Filter, type LooseFields, not } from "../src/index.ts";
import type { FieldChain, TraitsFor } from "../src/chain.ts";

const fields = {
  name: f.string("Name").help("Title").pii(false).required(),
  fee: f.decimal("Fee", 12, 2).help("Expected fee"),
  probability: f.int("Probability").help("Chance in percent").default(10),
  state: f.enum("State", { new: "New", won: "Won", lost: "Lost" }).help("Stage").default("new"),
  owner: f.ref("base:user", "Owner").help("Salesperson"),
  closed_on: f.date("Closed on").help("Closing day").pii(false),
  active: f.bool("Active").help("Shown in lists").default(true),
  notes: f.json("Notes").help("Free data").pii(false),
};

/** The filter traits of chain fields (`TraitsFor`), as a typed filter reads them. */
type Typed<F> = { readonly [K in keyof F]: F[K] extends FieldChain<infer S> ? FieldDef<TraitsFor<S>> : never };
type LeadFields = Typed<typeof fields>;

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

// @ts-expect-error references have no default
f.ref("a:b", "X").default(1);
// @ts-expect-error the enum default must be one of its keys
f.enum("X", { a: "A" }).default("b");

// Paths through a model of another module are left to zn check; system columns are typed there too.
export const loose: readonly Filter<LooseFields>[] = [
  cond("company.name", "=", "x"),
  cond("created_by", "=", ctx("user")),
  cond("id", "in", ctx("companies")),
];
// @ts-expect-error even on another module's model, an id is compared, not searched
export const looseWrong: Filter<LooseFields> = cond("id", "contains", "1");
