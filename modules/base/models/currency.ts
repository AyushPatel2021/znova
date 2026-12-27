import { f, model } from "@znova/sdk";

import { decimalsInRange } from "../lib/checks.ts";

const CURRENCY_CODE = /^[A-Z]{3}$/;

export const Currency = model("base:currency", {
  label: "Currency",
  help: "A currency amounts are kept in",
  display: "code",
  order: "code",

  fields: {
    code: f.string("ISO code").help("Three-letter ISO 4217 code, such as EUR").pii(false).required().max(3),
    name: f.string("Name").help("Name of the currency, such as Euro").pii(false).required().max(100),
    symbol: f.string("Symbol").help("Sign shown beside amounts, such as €; the code is shown when it is empty").pii(false).max(8),
    decimals: f.int("Decimals").help("Digits after the decimal point amounts are rounded to (the ISO 4217 minor unit)").required().default(2),
    active: f.bool("Active").help("Offered when amounts are entered; inactive currencies stay on existing records").default(true),
  },

  // The currency of every money amount (decisions 7.20 part 2): the framework reads the code, the decimals amounts
  // are cut to and the symbol from these fields.
  capabilities: { search: ["code", "name"], currency: { code: "code", decimals: "decimals", symbol: "symbol" } },

  checks: {
    code_unique: { unique: ["code"], message: "This currency already exists" },
    /** The ISO 4217 code is three capital letters. */
    code_format: {
      uses: (c) => [c.code],
      test: (c) => c.code === null || CURRENCY_CODE.test(c.code) || `${c.code} is not a three-letter ISO 4217 code such as EUR`,
      field: "code",
      message: "The ISO code is three capital letters",
    },
    /** Amounts are rounded to 0 to 6 decimals: ISO 4217 minor units in use are 0 to 4, 6 leaves room for internal units. */
    decimals_range: { uses: (c) => [c.decimals], test: (c) => decimalsInRange(c.decimals), field: "decimals", message: "Decimals are from 0 to 6" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
