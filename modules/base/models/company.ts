import { defineModel, f } from "@znova/sdk";

export const Company = defineModel(
  "base:company",
  {
    label: "Company",
    help: "A legal entity that owns records; users work in one or more",
    fields: {
      name: f.string({ help: "Registered name", pii: false, required: true, max: 200 }),
      currency: f.ref({ help: "Currency the company keeps its books in", target: "base:currency", required: true }),
      country: f.ref({ help: "Country the company is registered in", target: "base:country" }),
      parent: f.ref({ label: "Parent company", help: "Company that holds this one, when it belongs to a group", target: "base:company", onDelete: "set_null" }),
    },
  },
  { display: "name", order: [{ field: "name" }], capabilities: { search: ["name"] } },
);
