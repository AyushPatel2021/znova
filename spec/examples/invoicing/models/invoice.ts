import { cond, defineModel, f } from "@znova/sdk";

export const Invoice = defineModel(
  "invoicing:invoice",
  {
    label: "Invoice",
    help: "A request for payment sent to a customer",
    fields: {
      number: f.string({ help: "Number given when the invoice is posted", pii: false, readonly: true }),
      customer: f.ref({ help: "Contact who pays", target: "contacts:contact", required: true }),
      state: f.enum({ help: "Draft invoices can change; posted ones cannot", values: { draft: "Draft", posted: "Posted" }, default: "draft" }),
      invoiced_on: f.date({ help: "Date printed on the invoice", pii: false }),
      currency: f.ref({ help: "Currency of the amount", target: "base:currency", required: true }),
      amount: f.money({ help: "Amount due", currency: "currency", required: true }),
      secret_note: f.text({ help: "Internal remark never shown outside the team", pii: false, secret: true }),
    },
  },
  { display: "number", capabilities: { immutableWhen: cond("state", "=", "posted") } },
);
