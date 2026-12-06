import { f, model } from "@znova/sdk";

export const OrderLine = model("sales:order_line", {
  label: "Order line",
  help: "One thing sold on an order",

  fields: {
    order: f.ref("sales:order", "Order").help("Order the line belongs to").required().onDelete("cascade"),
    description: f.text("Description").help("What is sold, as printed").pii(false).required(),
    quantity: f.decimal("Quantity", 16, 4).help("How many units").default("1"),
    price: f.decimal("Unit price", 16, 4).help("Price of one unit"),
    amount: f.decimal("Amount", 16, 2).help("Quantity times unit price").computed(),
  },

  computes: {
    /** Quantity times unit price, rounded half away from zero to cents. */
    amount: { formula: (l) => l.quantity.times(l.price, 2) },
  },

  checks: {
    quantity_positive: { where: (l) => l.quantity.gt(0), message: "The quantity must be above zero" },
  },

  access: {
    can: { user: "all" },
    /** A line is the order's: reading one needs reading its order, changing one needs changing it. */
    follow: "order",
  },
});
