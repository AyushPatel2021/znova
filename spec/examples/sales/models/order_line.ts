import { check, cond, defineModel, f } from "@znova/sdk";

export const OrderLine = defineModel(
  "sales:order_line",
  {
    label: "Order line",
    help: "One thing sold on an order",
    fields: {
      order: f.ref({ help: "Order the line belongs to", target: "sales:order", required: true, onDelete: "cascade" }),
      description: f.text({ help: "What is sold, as printed", pii: false, required: true }),
      quantity: f.decimal({ help: "How many units", precision: 16, scale: 4, default: "1" }),
      price: f.decimal({ label: "Unit price", help: "Price of one unit", precision: 16, scale: 4 }),
      amount: f.decimal({
        help: "Quantity times unit price",
        precision: 16,
        scale: 2,
        readonly: true,
        compute: { function: "lineAmount", depends: ["quantity", "price"], store: true },
      }),
    },
  },
  { constraints: [check("quantity_positive", cond("quantity", ">", 0), "The quantity must be above zero")] },
);
