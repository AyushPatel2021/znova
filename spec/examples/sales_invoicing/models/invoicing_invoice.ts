import { extendModel, f } from "@znova/sdk";

export const InvoiceOrder = extendModel("invoicing:invoice", {
  fields: {
    sale_order: f.ref({ label: "Sales order", help: "Order this invoice bills", target: "sales:order", onDelete: "set_null" }),
  },
});
