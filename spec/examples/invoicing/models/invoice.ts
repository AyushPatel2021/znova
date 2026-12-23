import { f, model } from "@znova/sdk";

export const Invoice = model("invoicing:invoice", {
  label: "Invoice",
  help: "A request for payment sent to a customer",
  display: "number",

  fields: {
    number: f.string("Number").help("Number given when the invoice is posted").pii(false).readonly(),
    customer: f.ref("contacts:contact", "Customer").help("Contact who pays").required().subject("retain", "Invoices are kept for the bookkeeping period"),
    state: f.enum("State", { draft: "Draft", posted: "Posted" }).help("Draft invoices can change; posted ones cannot").default("draft"),
    invoiced_on: f.date("Invoiced on").help("Date printed on the invoice").pii(false),
    currency: f.ref("base:currency", "Currency").help("Currency of the amount").required(),
    amount: f.money("Amount").help("Amount due").required(),
    secret_note: f.text("Secret note").help("Internal remark never shown outside the team").pii(false).secret(),
  },

  capabilities: { immutableWhen: (i) => i.state.is("posted") },
  retention: { field: "invoiced_on", after: 3650, action: "delete", min: 2190 },
});
