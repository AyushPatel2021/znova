// Compile-time checks of the authoring sections (decisions 4 "Module authoring"): TypeScript infers the
// fields of a `model()` literal into its own computes, checks, actions and access, and refuses wrong
// fields, wrong return types and JavaScript operators in conditions. `pnpm typecheck` runs this file;
// every `@ts-expect-error` must stay an error.

import { f, model } from "../src/index.ts";

declare module "../src/rows.ts" {
  interface Models {
    "test:line": {
      readonly amount: { readonly kind: "decimal"; readonly target: never; readonly required: false; readonly computed: false; readonly readonly: false; readonly values: never };
      readonly kind: { readonly kind: "enum"; readonly target: never; readonly required: true; readonly computed: false; readonly readonly: false; readonly values: "good" | "service" };
    };
  }
}

export const Order = model("test:order", {
  label: "Order",
  help: "An order",
  display: "number",
  fields: {
    number: f.string("Number").help("Reference").pii(false).required().max(32),
    state: f.enum("Status", { draft: "Draft", confirmed: "Confirmed" }).help("Where it is").default("draft"),
    lines: f.children("test:line", "Lines").help("What is sold").inverse("order"),
    owner: f.ref("base:user", "Owner").help("Who sells"),
    total: f.decimal("Total", 16, 2).help("Sum of the lines").computed(),
    bonus: f.decimal("Bonus", 16, 2).help("A tenth of the total").computed(),
  },
  computes: {
    total: {
      uses: (o) => [o.lines.amount],
      get(order) {
        let sum = "0";
        for (const line of order.lines) sum = line.amount ?? sum;
        return sum;
      },
    },
    bonus: { formula: (o) => o.total.times("0.1", 2) },
  },
  checks: {
    number_unique: { unique: ["number"], message: "Numbers are unique" },
    not_empty: {
      uses: (o) => [o.state, o.lines],
      test: (order) => order.state !== "confirmed" || order.lines.length > 0,
      message: "A confirmed order has lines",
    },
    services_only: { where: (o) => o.lines.any((l) => l.kind.is("service")), message: "Services only" },
  },
  actions: {
    confirm: {
      label: "Confirm",
      help: "Confirms the order",
      ai: "confirm",
      uses: (o) => [o.state],
      when: (o) => o.state.is("draft"),
      run(order) {
        order.state = "confirmed";
      },
    },
  },
  access: {
    can: { user: ["read", "update"], manager: "all" },
    rules: { own: { roles: ["user"], where: (o, me) => o.owner.is(me.user).and(o.state.isNot("draft")) } },
  },
});

export const Wrong = model("test:wrong", {
  label: "Wrong",
  help: "Mistakes the types catch",
  fields: {
    state: f.enum("Status", { draft: "Draft" }).help("State"),
    total: f.decimal("Total", 16, 2).help("Total").computed(),
  },
  computes: {
    total: {
      // @ts-expect-error: no such field
      uses: (o) => [o.nope],
      // @ts-expect-error: a decimal is a string
      get: () => 5,
    },
  },
  checks: {
    // @ts-expect-error: a condition, not a boolean
    bad: { where: (o) => o.state === "draft", message: "x" },
  },
  actions: {
    touch: {
      label: "Touch",
      help: "Writes a computed field",
      ai: "never",
      run(record) {
        // @ts-expect-error: computed fields are read-only in actions
        record.total = "1";
      },
    },
  },
});
