import { action, check, cond, defineModel, f, logic, unique } from "@znova/sdk";

export const Order = defineModel(
  "sales:order",
  {
    label: "Sales order",
    help: "A quotation, and once confirmed, an order to deliver and invoice",
    fields: {
      number: f.string({ help: "Reference given when the order is created", pii: false, required: true, readonly: true, index: true, max: 32 }),
      customer: f.ref({ help: "Contact the order is for", target: "contacts:contact", required: true }),
      state: f.enum({ help: "Where the order is in its life", values: { draft: "Quotation", confirmed: "Confirmed", cancelled: "Cancelled" }, default: "draft" }),
      ordered_at: f.datetime({ help: "When the customer confirmed", pii: false }),
      currency: f.ref({ help: "Currency of every amount on the order", target: "base:currency", required: true }),
      lines: f.children({ help: "What is sold", target: "sales:order_line", inverse: "order" }),
      total: f.money({
        help: "Sum of the line amounts",
        currency: "currency",
        readonly: true,
        compute: { function: "orderTotal", depends: ["lines.amount"], store: true },
      }),
      salesperson: f.ref({ help: "User who sells", target: "base:user" }),
      terms: f.text({ help: "Terms printed on the quotation", pii: false }),
      cancel_reason: f.text({ help: "Why the order was cancelled", pii: false, readonly: true }),
      quoted_on: f.date({ help: "Date of the quotation", pii: false, defaultFunction: "quoteDate" }),
    },
  },
  {
    display: "number",
    order: [{ field: "ordered_at", desc: true }, { field: "number" }],
    capabilities: { history: true, search: ["number"], analytics: true },
    constraints: [
      unique("number_unique", ["number"], "Another order already has this number"),
      check("total_positive", cond("total", ">=", 0), "The total cannot be negative"),
      logic("within_credit_limit", { function: "withinCreditLimit", depends: ["total", "customer.credit_limit"] }, "The total stays within the customer's credit limit"),
    ],
    actions: [
      action({
        name: "confirm",
        label: "Confirm",
        help: "Turns the selected quotations into confirmed orders",
        function: "confirmOrders",
        ai: "confirm",
        records: "many",
        roles: ["sales:user"],
        reads: ["state", "number"],
      }),
      action({
        name: "cancel",
        label: "Cancel",
        help: "Cancels the selected orders and records why",
        function: "cancelOrders",
        ai: "confirm",
        records: "many",
        roles: ["sales:user"],
        reads: ["state", "number"],
        params: { reason: f.text({ help: "Why the orders are cancelled, kept on each order", pii: false, required: true }) },
      }),
    ],
  },
);
