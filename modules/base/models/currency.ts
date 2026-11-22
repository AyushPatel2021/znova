import { defineModel, f, logic, unique } from "@znova/sdk";

export const Currency = defineModel(
  "base:currency",
  {
    label: "Currency",
    help: "A currency amounts are kept in",
    fields: {
      code: f.string({ label: "ISO code", help: "Three-letter ISO 4217 code, such as EUR", pii: false, required: true, max: 3 }),
      name: f.string({ help: "Name of the currency, such as Euro", pii: false, required: true, max: 100 }),
      symbol: f.string({ help: "Sign shown beside amounts, such as €; the code is shown when it is empty", pii: false, max: 8 }),
      decimals: f.int({ help: "Digits after the decimal point amounts are rounded to (the ISO 4217 minor unit)", required: true, default: 2 }),
      active: f.bool({ help: "Offered when amounts are entered; inactive currencies stay on existing records", default: true }),
    },
  },
  {
    display: "code",
    order: [{ field: "code" }],
    capabilities: { search: ["code", "name"] },
    constraints: [
      unique("code_unique", ["code"], "This currency already exists"),
      logic("code_format", { function: "currencyCodeFormat", depends: ["code"] }, "The ISO code is three capital letters"),
      logic("decimals_range", { function: "currencyDecimalsRange", depends: ["decimals"] }, "Decimals are from 0 to 6"),
    ],
  },
);
