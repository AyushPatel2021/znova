import { generator, recipe } from "@znova/sdk";

// Orders of the last year: a few customers place most of them, each with 1 to 20 lines (most near the middle).
// The number is drawn by its sequence and the total computed from the lines, so neither has a recipe.
export const Orders = generator("sales:order", {
  fields: {
    customer: recipe.pick({ dist: "zipf" }),
    state: recipe.enum({ draft: 3, confirmed: 6, cancelled: 1 }),
    ordered_at: recipe.instant(-365, 0, { null: 0.3 }),
    currency: recipe.pick({ dist: "zipf" }),
    salesperson: recipe.pick({ dist: "zipf", null: 0.1 }),
    terms: recipe.text(5, 30, { null: 0.4 }),
    quoted_on: recipe.date(-400, 0),
    company: recipe.pick({ null: 0.2 }),
  },
  children: { lines: { min: 1, max: 20, dist: "normal" } },
});
