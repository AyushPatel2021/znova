import { compare } from "@znova/sdk/decimal";
import { f, model } from "@znova/sdk";
import type { Batch, TextColumn, WriteOp, WriteSet } from "@znova/sdk";

export const Order = model("sales:order", {
  label: "Sales order",
  help: "A quotation, and once confirmed, an order to deliver and invoice",
  display: "number",
  order: "ordered_at desc, number",

  fields: {
    number: f.string("Number").help("Reference given when the order is confirmed").pii(false).readonly().index().max(32).sequence({
      format: "ORD-{yy}{month}-{n:4}",
      reset: "month",
      scope: ["company"],
      date: "quoted_on",
      assign: { when: { state: ["confirmed"] } },
    }),
    customer: f.ref("contacts:contact", "Customer").help("Contact the order is for").required().subject("anonymise"),
    state: f.enum("State", { draft: "Quotation", confirmed: "Confirmed", cancelled: "Cancelled" }).help("Where the order is in its life").default("draft"),
    ordered_at: f.datetime("Ordered at").help("When the customer confirmed").pii(false),
    currency: f.ref("base:currency", "Currency").help("Currency of every amount on the order").required(),
    lines: f.children("sales:order_line", "Lines").help("What is sold").inverse("order"),
    total: f.money("Total").help("Sum of the line amounts").computed(),
    salesperson: f.ref("base:user", "Salesperson").help("User who sells"),
    terms: f.text("Terms").help("Terms printed on the quotation").pii(false),
    cancel_reason: f.text("Cancel reason").help("Why the order was cancelled").pii(false).readonly(),
    quoted_on: f.date("Quoted on").help("Date of the quotation").pii(false),
    company: f.ref("base:company", "Company").help("Company selling; each numbers its orders on its own"),
  },

  capabilities: { history: true, search: ["number"], analytics: true },

  computes: {
    /** The sum of the line amounts, cut to the decimals of the order's currency. */
    total: { formula: (o) => o.lines.sum((l) => l.amount).round("currency") },
  },

  defaults: {
    /** A new quotation is dated today, in the user's time zone. */
    quoted_on: { get: (ctx) => ctx.today },
  },

  checks: {
    total_positive: { where: (o) => o.total.gte(0), message: "The total cannot be negative" },
    /** The total may not exceed the customer's credit limit, when the customer has one. */
    within_credit_limit: {
      uses: (o) => [o.total, o.customer.credit_limit],
      test(order) {
        const max = order.customer.credit_limit;
        if (max === null || order.total === null || compare(order.total, max) <= 0) return true;
        return `The total ${order.total} is above the customer's credit limit of ${max}`;
      },
      field: "total",
      message: "The total stays within the customer's credit limit",
    },
  },

  actions: {
    /** Orders past the quotation stage are named, not changed: by number, or by id while unnumbered. */
    confirm: {
      label: "Confirm",
      help: "Turns the selected quotations into confirmed orders",
      ai: "confirm",
      roles: ["user"],
      uses: (o) => [o.state, o.number],
      writes: ["state", "ordered_at"],
      batch(orders, ctx) {
        const skipped: string[] = [];
        for (const order of orders) {
          if (order.state !== "draft") {
            skipped.push(order.number ?? `order ${order.id}`);
            continue;
          }
          order.state = "confirmed";
          order.ordered_at = ctx.now;
        }
        if (skipped.length > 0) ctx.message(`Already past the quotation stage: ${skipped.join(", ")}`);
      },
    },
    /** Orders already cancelled are named, not changed; the caller's reason is kept on each. */
    cancel: {
      label: "Cancel",
      help: "Cancels the selected orders and records why",
      ai: "confirm",
      roles: ["user"],
      uses: (o) => [o.state, o.number],
      writes: ["state", "cancel_reason"],
      params: { reason: f.text("Reason").help("Why the orders are cancelled, kept on each order").pii(false).required() },
      batch(orders, ctx) {
        const skipped: string[] = [];
        const reason = ctx.args["reason"];
        for (const order of orders) {
          if (order.state === "cancelled") {
            skipped.push(order.number ?? `order ${order.id}`);
            continue;
          }
          order.state = "cancelled";
          order.cancel_reason = typeof reason === "string" ? reason : null;
        }
        if (skipped.length > 0) ctx.message(`Already cancelled: ${skipped.join(", ")}`);
      },
    },
    /** Mails the quotation (`mail/quote_sent`) after commit; the key makes a repeated click send nothing new, and a revised quotation (another date or total) goes out again. */
    send_quote: {
      label: "Send quotation",
      help: "Mails the quotation to the customer",
      ai: "confirm",
      records: "one",
      roles: ["user"],
      when: (o) => o.state.is("draft"),
      uses: (o) => [o.quoted_on, o.total],
      sends: ["quote_sent"],
      run(order, ctx) {
        ctx.after.mail("sales:quote_sent", order, { key: `quote:${order.id}:${order.quoted_on}:${order.total}` });
      },
    },
    /** Runs only on cancelled orders (`when`): any other is refused, so nothing is reopened twice. */
    reopen: {
      label: "Back to quotation",
      help: "Puts the selected cancelled orders back to quotations and clears the reason",
      ai: "confirm",
      roles: ["user"],
      when: (o) => o.state.is("cancelled"),
      writes: ["state", "cancel_reason"],
      run(order) {
        order.state = "draft";
        order.cancel_reason = null;
      },
    },
    /** A draft copy of the order and its lines, opened once made: in front by default, or in a dialog (decisions 4.5). */
    duplicate: {
      label: "Duplicate",
      help: "Makes a quotation with the order's customer, terms and lines, and opens it",
      ai: "confirm",
      records: "one",
      roles: ["user"],
      target: ["current", "new"],
      uses: (o) => [o.customer, o.currency, o.salesperson, o.company, o.terms, o.lines.description, o.lines.quantity, o.lines.price],
      run(order, ctx) {
        const copy = ctx.create("sales:order", { customer: order.customer, currency: order.currency, salesperson: order.salesperson, company: order.company, terms: order.terms });
        for (const line of order.lines) ctx.create("sales:order_line", { order: copy, description: line.description, quantity: line.quantity, price: line.price });
        ctx.open({ record: copy });
      },
    },
  },

  access: {
    can: { user: ["read", "create", "update"], manager: "all" },
    rules: {
      /** Salespeople see and edit their own orders. */
      own_orders: { roles: ["user"], ops: ["read", "update"], where: (o, me) => o.salesperson.is(me.user) },
      /** Confirmed orders are never deleted. */
      confirmed_kept: { restrict: true, ops: ["delete"], where: (o) => o.state.isNot("confirmed") },
    },
  },
});

/** The nightly schedule `expire_quotations` (schedules.ts): cancels the old quotations it was given, saying why. */
export function expireQuotations(batch: Batch): WriteSet {
  const ids = batch.cols["id"] as BigInt64Array;
  const state = batch.cols["state"] as TextColumn;
  const ops: WriteOp[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "draft") {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "cancelled", cancel_reason: "Expired: quoted more than 30 days ago" } });
    }
  }
  return ops.length === 0 ? { ops } : { ops, messages: [`Expired ${ops.length} quotation(s)`] };
}
