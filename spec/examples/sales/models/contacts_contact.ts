import { extendModel, f } from "@znova/sdk";

export const ContactSales = extendModel("contacts:contact", {
  fields: {
    credit_limit: f.decimal({ help: "Most the customer may owe before orders are held", precision: 16, scale: 2 }),
    orders: f.children({ label: "Sales orders", help: "Orders placed by this contact", target: "sales:order", inverse: "customer" }),
  },
});
