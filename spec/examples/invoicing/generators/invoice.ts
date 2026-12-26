import { generator, recipe } from "@znova/sdk";

// Invoices of the last year, most of them posted. The number is given when an invoice is posted and the secret
// note is never generated.
export const Invoices = generator("invoicing:invoice", {
  fields: {
    customer: recipe.pick({ dist: "zipf" }),
    state: recipe.enum({ draft: 2, posted: 8 }),
    invoiced_on: recipe.date(-365, 0),
    currency: recipe.pick({ dist: "zipf" }),
    amount: recipe.money("10.00", "25000.00", { dist: "zipf" }),
  },
});
