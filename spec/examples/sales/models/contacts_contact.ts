import { extend, f } from "@znova/sdk";

export const ContactSales = extend("contacts:contact", {
  fields: {
    credit_limit: f.decimal("Credit limit", 16, 2).help("Most the customer may owe before orders are held"),
    orders: f.children("sales:order", "Sales orders").help("Orders placed by this contact").inverse("customer"),
  },

  access: {
    rules: {
      /** Salespeople read contacts whose company has a name. */
      customers_of_company: { roles: ["sales:user"], ops: ["read"], where: (c) => c.company.name.isSet() },
    },
  },
});
