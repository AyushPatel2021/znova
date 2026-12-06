import { extend, f } from "@znova/sdk";

export const OrderInvoices = extend("sales:order", {
  fields: {
    invoices: f.refMany("invoicing:invoice", "Invoices").help("Invoices raised for this order"),
  },
});
