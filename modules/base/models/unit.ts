import { compare } from "@znova/sdk/decimal";
import { f, model } from "@znova/sdk";

import { decimalsInRange } from "../lib/checks.ts";

export const Unit = model("base:unit", {
  label: "Unit of measure",
  help: "A unit quantities are counted or measured in, such as kg or hour",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Name of the unit, such as Kilogram").pii(false).required().max(100),
    symbol: f.string("Symbol").help("Short sign shown beside quantities, such as kg").pii(false).required().max(16),
    category: f.ref("base:unit_category", "Category").help("Kind of quantity the unit measures").required(),
    factor: f
      .decimal("Factor", 30, 12)
      .help("How many of the category's base unit one of this unit is: the base unit has 1, a kilometre 1000 metres")
      .required()
      .default("1"),
    decimals: f.int("Decimals").help("Digits after the decimal point quantities in this unit are rounded to").required().default(2),
    active: f.bool("Active").help("Offered when quantities are entered; inactive units stay on existing records").default(true),
  },

  capabilities: { search: ["name", "symbol"] },

  checks: {
    name_unique: { unique: ["category", "name"], message: "The category already has a unit with this name" },
    /** Converting through a factor of zero or below would lose or flip every quantity. */
    factor_positive: {
      uses: (u) => [u.factor],
      test: (u) => u.factor === null || compare(u.factor, "0") > 0 || `The factor ${u.factor} is not above zero`,
      field: "factor",
      message: "The factor is above zero",
    },
    /** Quantities are rounded to 0 to 6 decimals. */
    decimals_range: { uses: (u) => [u.decimals], test: (u) => decimalsInRange(u.decimals), field: "decimals", message: "Decimals are from 0 to 6" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
