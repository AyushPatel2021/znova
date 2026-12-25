import { generator, recipe } from "@znova/sdk";

// The lines of generated orders: the order is set by the parent's children count, the amount is computed.
export const OrderLines = generator("sales:order_line", {
  fields: {
    description: recipe.text(2, 8),
    quantity: recipe.decimal("1", "50", { dist: "zipf" }),
    price: recipe.decimal("0.50", "2500.00", { dist: "normal", null: 0.05 }),
  },
});
