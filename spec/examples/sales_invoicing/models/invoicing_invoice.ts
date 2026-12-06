import { extend, f } from "@znova/sdk";

export const InvoiceOrder = extend("invoicing:invoice", {
  fields: {
    sale_order: f.ref("sales:order", "Sales order").help("Order this invoice bills").onDelete("set_null"),
  },
});
