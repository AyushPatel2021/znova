import { defineModel, f } from "@znova/sdk";

export const Company = defineModel(
  "base:company",
  {
    label: "Company",
    help: "A legal entity that owns records",
    fields: {
      name: f.string({ help: "Registered name", pii: false, required: true }),
    },
  },
  { display: "name" },
);
