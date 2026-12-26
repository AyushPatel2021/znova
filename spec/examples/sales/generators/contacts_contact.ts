import { extendGenerator, recipe } from "@znova/sdk";

// The credit limit sales adds to contacts: half have none, most of the others a small one.
export const ContactCredit = extendGenerator("contacts:contact", {
  fields: {
    credit_limit: recipe.decimal("500.00", "50000.00", { dist: "zipf", null: 0.5 }),
  },
});
