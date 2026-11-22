import { defineModel, f, logic, unique } from "@znova/sdk";

export const Unit = defineModel(
  "base:unit",
  {
    label: "Unit of measure",
    help: "A unit quantities are counted or measured in, such as kg or hour",
    fields: {
      name: f.string({ help: "Name of the unit, such as Kilogram", pii: false, required: true, max: 100 }),
      symbol: f.string({ help: "Short sign shown beside quantities, such as kg", pii: false, required: true, max: 16 }),
      category: f.ref({ help: "Kind of quantity the unit measures", target: "base:unit_category", required: true }),
      factor: f.decimal({
        help: "How many of the category's base unit one of this unit is: the base unit has 1, a kilometre 1000 metres",
        precision: 30,
        scale: 12,
        required: true,
        default: "1",
      }),
      decimals: f.int({ help: "Digits after the decimal point quantities in this unit are rounded to", required: true, default: 2 }),
      active: f.bool({ help: "Offered when quantities are entered; inactive units stay on existing records", default: true }),
    },
  },
  {
    display: "name",
    order: [{ field: "name" }],
    capabilities: { search: ["name", "symbol"] },
    constraints: [
      unique("name_unique", ["category", "name"], "The category already has a unit with this name"),
      logic("factor_positive", { function: "unitFactorPositive", depends: ["factor"] }, "The factor is above zero"),
      logic("decimals_range", { function: "unitDecimalsRange", depends: ["decimals"] }, "Decimals are from 0 to 6"),
    ],
  },
);
