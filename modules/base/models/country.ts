import { defineModel, f, logic, unique } from "@znova/sdk";

export const Country = defineModel(
  "base:country",
  {
    label: "Country",
    help: "A country or territory with an ISO 3166-1 code",
    fields: {
      code: f.string({ label: "ISO code", help: "Two-letter ISO 3166-1 alpha-2 code, such as BE", pii: false, required: true, max: 2 }),
      name: f.string({ help: "Name of the country, such as Belgium", pii: false, required: true, max: 100 }),
      currency: f.ref({ help: "Currency in general use there", target: "base:currency" }),
    },
  },
  {
    display: "name",
    order: [{ field: "name" }],
    capabilities: { search: ["code", "name"] },
    constraints: [
      unique("code_unique", ["code"], "This country already exists"),
      logic("code_format", { function: "countryCodeFormat", depends: ["code"] }, "The ISO code is two capital letters"),
    ],
  },
);
