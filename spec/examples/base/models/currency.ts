import { check, cond, defineModel, f, unique } from "@znova/sdk";

export const Currency = defineModel(
  "base:currency",
  {
    label: "Currency",
    help: "A currency amounts are kept in",
    fields: {
      code: f.string({ label: "ISO code", help: "Three-letter ISO 4217 code", pii: false, required: true, max: 3 }),
      rounding: f.decimal({ help: "Smallest unit amounts are rounded to", precision: 12, scale: 6, default: "0.01" }),
    },
  },
  {
    display: "code",
    order: [{ field: "code" }],
    constraints: [
      unique("code_unique", ["code"], "This currency already exists"),
      check("rounding_positive", cond("rounding", ">", 0), "Rounding must be above zero"),
    ],
  },
);
