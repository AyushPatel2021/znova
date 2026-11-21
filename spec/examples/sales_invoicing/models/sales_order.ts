import { extendModel, f } from "@znova/sdk";

export const OrderInvoices = extendModel("sales:order", {
  fields: {
    invoices: f.refMany({ help: "Invoices raised for this order", target: "invoicing:invoice" }),
  },
});
