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
    base: f.bool("Base unit").help("Marks the unit the category's factors count in; it is the base unit while its factor is 1").default(false),
    base_of: f.ref("base:unit_category", "Base unit of").help("The category this unit is the base unit of: marked base with the factor 1; each category has at most one").computed(),
  },

  computes: {
    /**
     * The category of its base unit and nothing for the others, so base_unique allows one base unit per
     * category while any number of other units leave it empty (unique indexes keep NULLS DISTINCT). A
     * unit marked base counts only while its factor is 1, so a category a tenant rebased (gram 1,
     * kilogram 1000) simply has no base unit when a release marks kilogram, instead of a refused
     * upgrade (decisions 4 "Base units").
     */
    base_of: {
      uses: (u) => [u.base, u.category, u.factor],
      get: (u) => (u.base === true && u.factor !== null && compare(u.factor, "1") === 0 ? u.category : null),
    },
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
    /** At most one base unit per category (decisions 4 "Base units"). */
    base_unique: { unique: ["base_of"], message: "The category already has a base unit" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
