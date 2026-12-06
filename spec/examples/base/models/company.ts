import { f, model } from "@znova/sdk";

export const Company = model("base:company", {
  label: "Company",
  help: "A legal entity that owns records",
  display: "name",

  fields: {
    name: f.string("Name").help("Registered name").pii(false).required(),
  },
});
