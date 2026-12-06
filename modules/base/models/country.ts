import { f, model } from "@znova/sdk";

const COUNTRY_CODE = /^[A-Z]{2}$/;

export const Country = model("base:country", {
  label: "Country",
  help: "A country or territory with an ISO 3166-1 code",
  display: "name",
  order: "name",

  fields: {
    code: f.string("ISO code").help("Two-letter ISO 3166-1 alpha-2 code, such as BE").pii(false).required().max(2),
    name: f.string("Name").help("Name of the country, such as Belgium").pii(false).required().max(100),
    currency: f.ref("base:currency", "Currency").help("Currency in general use there"),
  },

  capabilities: { search: ["code", "name"] },

  checks: {
    code_unique: { unique: ["code"], message: "This country already exists" },
    /** The ISO 3166-1 alpha-2 code is two capital letters. */
    code_format: {
      uses: (c) => [c.code],
      test: (c) => c.code === null || COUNTRY_CODE.test(c.code) || `${c.code} is not a two-letter ISO 3166-1 code such as BE`,
      field: "code",
      message: "The ISO code is two capital letters",
    },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
