import { f, model } from "@znova/sdk";

export const Currency = model("base:currency", {
  label: "Currency",
  help: "A currency amounts are kept in",
  display: "code",
  order: "code",
  // The framework reads a currency's decimals from here (decisions 7.20 part 2).
  capabilities: { currency: { code: "code", decimals: "decimals" } },

  fields: {
    code: f.string("ISO code").help("Three-letter ISO 4217 code").pii(false).required().max(3),
    rounding: f.decimal("Rounding", 12, 6).help("Smallest unit amounts are rounded to").default("0.01"),
    decimals: f.int("Decimals").help("Decimals an amount in this currency keeps").required().default(2),
  },

  checks: {
    code_unique: { unique: ["code"], message: "This currency already exists" },
    rounding_positive: { where: (c) => c.rounding.gt(0), message: "Rounding must be above zero" },
  },
});
