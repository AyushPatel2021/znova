import { extendGenerator, recipe } from "@znova/sdk";

// Most generated invoices bill a generated sales order.
export const InvoiceOrders = extendGenerator("invoicing:invoice", {
  fields: {
    sale_order: recipe.pick({ null: 0.2 }),
  },
});
