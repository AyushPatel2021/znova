// Compile-time checks of the authoring sections (decisions 4 "Module authoring"): TypeScript infers the
// fields of a `model()` literal into its own computes, checks, actions and access, and refuses wrong
// fields, wrong return types and JavaScript operators in conditions. `pnpm typecheck` runs this file;
// every `@ts-expect-error` must stay an error.

import { extend, f, model } from "../src/index.ts";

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
    own: { caller: (o, me) => o.owner.isEmpty().or(o.owner.is(me.user)), message: "Your own orders only", field: "owner" },
    made_by_me: { caller: (o, me) => o.created_by.is(me.user).and(o.state.isNot("draft")), message: "Made by you" },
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
    clear: {
      label: "Clear",
      help: "Deletes the order's lines and the order",
      ai: "never",
      uses: (o) => [o.lines.amount],
      run(order, ctx) {
        for (const line of order.lines) {
          ctx.delete("test:line", line);
          // @ts-expect-error: a child row says nothing of its model: named, or it would be taken for an order
          ctx.delete(line);
          // @ts-expect-error: a mail is about a record of the batch, a created one or an id
          ctx.after.mail("test:sent", line);
          ctx.after.mail("test:sent", line.id);
        }
        ctx.delete("test:line", 7n);
        // @ts-expect-error: an id alone names no model
        ctx.delete(7n);
        ctx.delete(ctx.create("test:line", { amount: "1" }));
        ctx.after.mail("test:sent", order);
        ctx.delete(order);
      },
    },
  },
  access: {
    can: { user: ["read", "update"], manager: "all" },
    rules: { own: { roles: ["user"], where: (o, me) => o.owner.is(me.user).and(o.state.isNot("draft")) } },
  },
});

export const WrongCaller = model("test:wrong_caller", {
  label: "Wrong caller",
  help: "Caller checks the types refuse",
  fields: {
    owner: f.ref("test:person", "Owner").help("Who owns it"),
    lines: f.children("test:line", "Lines").help("What is sold").inverse("order"),
    total: f.decimal("Total", 16, 2).help("Total").computed(),
    line: f.ref("test:line", "Line").help("The main line"),
    code: f.string("Code").help("Set once").pii(false).readonly(),
    done: f.bool("Done").help("Whether it is done"),
  },
  computes: { total: { uses: (o) => [o.owner], get: () => "0" } },
  checks: {
    fine: { caller: (o, me) => o.owner.is(me.user), message: "x", field: "owner" },
    // @ts-expect-error: never a computed field
    computed: { caller: (o, me) => o.total.gt(0).or(o.owner.is(me.user)), message: "x" },
    // @ts-expect-error: the field a failure points at is a field of the model
    pointed: { caller: (o, me) => o.owner.is(me.user), message: "x", field: "nope" },
    // @ts-expect-error: the field a failure points at is editable, never readonly
    fixed: { caller: (o, me) => o.owner.is(me.user).or(o.code.is("A")), message: "x", field: "code" },
    // @ts-expect-error: no path past the written row: a ref is its id
    through: { caller: (o, me) => o.line.kind.is("good").or(o.owner.is(me.user)), message: "x" },
    // @ts-expect-error: no children or ref_many field
    lines: { caller: (o, me) => o.lines.isEmpty().or(o.owner.is(me.user)), message: "x" },
    done: { caller: (o, me) => o.done.is(true).or(o.done.isNot(false)).or(o.done.isSet()).or(o.owner.is(me.user)), message: "x" },
    // @ts-expect-error: a bool is compared with one value, never with a list
    listed: { caller: (o, me) => o.done.in([true]).or(o.owner.is(me.user)), message: "x" },
    // @ts-expect-error: a bool is compared with one value, never with a list
    unlisted: { caller: (o, me) => o.done.notIn([true]).or(o.owner.is(me.user)), message: "x" },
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
    // @ts-expect-error: an action returns nothing
    count: { label: "Count", help: "Returns a value", ai: "never", batch: (records) => records.length },
    // A call that gives nothing is a body, and so is a function typed `void`.
    say: { label: "Say", help: "Says it ran", ai: "never", batch: (_, ctx) => ctx.message("ran") },
    each: { label: "Each", help: "Says it ran", ai: "never", run: (_, ctx): void => ctx.message("ran") },
    // @ts-expect-error: an action returns nothing
    maybe: { label: "Maybe", help: "Returns a value at times", ai: "never", run: (record) => (record.state === "draft" ? record.state : undefined) },
    // @ts-expect-error: an action returns nothing, a promise included
    wait: { label: "Wait", help: "Returns a promise", ai: "never", run: () => Promise.resolve() },
    // @ts-expect-error: an action is not async
    later: { label: "Later", help: "Waits", ai: "never", async run() {} },
  },
});

// ── What a record is not (#980): field values, or a holder of its files ──

export const Copies = model("test:copies", {
  label: "Copies",
  help: "Copies a record field by field",
  fields: {
    note: f.text("Note").help("Note"),
    scan: f.file("Scan").help("Scan"),
    parent: f.ref("test:copies", "Parent").help("Parent"),
    owner: f.ref("base:user", "Owner").help("Owner"),
    tags: f.refMany("test:tag", "Tags").help("Tags"),
  },
  checks: {
    // @ts-expect-error: logic never receives a file
    signed: { uses: (o) => [o.note], test: (o) => o.scan !== null, message: "x" },
  },
  actions: {
    copy: {
      label: "Copy",
      help: "Copies its fields",
      ai: "never",
      run(record, ctx) {
        ctx.create("test:copies", { note: record.note, parent: record, owner: ctx.user });
        record.set({ note: "x", tags: [7n, "8", ctx.create("test:tag", {})] });
        // @ts-expect-error: a record is no field values
        ctx.create("test:copies", record);
        // @ts-expect-error: a record spreads to nothing
        ctx.create("test:copies", { ...record, note: "x" });
        // @ts-expect-error: a record spreads to nothing
        record.set({ ...record, note: "x" });
        // @ts-expect-error: logic never receives a file
        ctx.message(String(record.scan));
        // @ts-expect-error: nor writes one
        record.set({ scan: 5n });
      },
    },
  },
});

// ── Privacy declarations (decisions 7.11): `.pii({...})` options typed by the kind, `.subject()` on refs ──

export const Private = model("test:private", {
  label: "Private",
  help: "Privacy declarations the types check",
  person: true,
  fields: {
    tax: f.string("Tax").help("Tax number").pii({ sensitive: true, lookup: true }),
    born: f.date("Born").help("Birthday").pii({ sensitive: true, erase: "1900-01-01" }),
    name: f.string("Name").help("Name").pii({ ai: true }),
    // @ts-expect-error: lookup only on string, email, phone and url
    day: f.date("Day").help("A day").pii({ sensitive: true, lookup: true }),
    // @ts-expect-error: a file cannot be sensitive
    photo: f.file("Photo").help("Photo").pii({ sensitive: true }),
    // @ts-expect-error: a sensitive field never reaches AI
    note: f.text("Note").help("Note").pii({ sensitive: true, ai: true }),
    // @ts-expect-error: lookup needs sensitive
    mail: f.email("Mail").help("Mail").pii({ lookup: true }),
    // @ts-expect-error: the erase value is of the field's kind
    count: f.int("Count").help("Count").pii({ erase: "x" }),
    owner: f.ref("base:user", "Owner").help("Owner").subject("retain", "Kept by law"),
    // @ts-expect-error: retain needs a reason
    other: f.ref("base:user", "Other").help("Other").subject("retain"),
    // @ts-expect-error: subject is for refs
    label: f.string("Label").help("Label").pii(false).subject("delete"),
    closed: f.date("Closed").help("Closed").pii(false),
  },
  retention: { field: "closed", after: 30, action: "delete" },
});

export const WrongRetention = model("test:wrong_retention", {
  label: "Wrong retention",
  help: "A retention policy the types refuse",
  fields: { closed: f.date("Closed").help("Closed").pii(false) },
  // @ts-expect-error: no such field
  retention: { field: "nope", after: 30, action: "delete" },
});

// ── Action targets (decisions 4.5): one target or a non-empty list of the six ──

export const Targets = model("test:targets", {
  label: "Targets",
  help: "Action targets the types check",
  fields: { state: f.enum("Status", { draft: "Draft" }).help("State") },
  actions: {
    one: { label: "One", help: "A dialog", ai: "never", target: "new", run() {} },
    two: { label: "Two", help: "In place or beside", ai: "never", target: ["current", "pane"], run() {} },
    // @ts-expect-error: not a target
    nope: { label: "Nope", help: "No such target", ai: "never", target: "nope", run() {} },
    // @ts-expect-error: a list holds at least one target
    none: { label: "None", help: "An empty list", ai: "never", target: [], run() {} },
  },
});

// `extend()` takes actions, typed against the target's fields and its own.
export const Extended = extend("test:line", {
  fields: { note: f.text("Note").help("A note").pii(false) },
  actions: {
    mark: {
      label: "Mark",
      help: "Marks a line",
      ai: "never",
      target: "pane",
      uses: (l) => [l.amount, l.note],
      run(line) {
        line.note = "seen";
      },
    },
    // @ts-expect-error: not a field of the line or of the extension
    wrong: { label: "Wrong", help: "Reads nothing real", ai: "never", uses: (l) => [l.nope], run() {} },
  },
});

// ── ctx.open (#919, decisions 2.2): one record or one filter, a target of the six ──

export const Opens = model("test:opens", {
  label: "Opens",
  help: "Screens an action opens, as the types check them",
  fields: { state: f.enum("Status", { draft: "Draft" }).help("State") },
  actions: {
    copy: {
      label: "Copy",
      help: "Opens a copy",
      ai: "never",
      target: ["current", "new"],
      batch(records, ctx) {
        const first = records[0];
        if (first !== undefined) ctx.open({ record: first, target: "new" });
        ctx.open({ record: ctx.create("test:opens", { state: "draft" }), view: "test:opens_form" });
        ctx.open({ record: 7n });
        ctx.open({ model: "test:line", filter: ["amount", ">", "10"] });
        ctx.open({ filter: { and: [["state", "=", "draft"], { not: ["state", "in", ["draft"]] }] } });
        ctx.open({});
        // @ts-expect-error: one record or one filter, never both
        ctx.open({ record: 7n, filter: ["state", "=", "draft"] });
        // @ts-expect-error: not a target
        ctx.open({ target: "nope" });
        // @ts-expect-error: a filter is the filter JSON, never a string
        ctx.open({ filter: "state = draft" });
        // @ts-expect-error: an id is a bigint, a record or a created record
        ctx.open({ record: 7 });
      },
    },
  },
});
