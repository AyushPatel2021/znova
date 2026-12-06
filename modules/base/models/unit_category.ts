import { f, model } from "@znova/sdk";

export const UnitCategory = model("base:unit_category", {
  label: "Unit category",
  help: "A kind of quantity, such as length or weight; quantities convert only between units of one category",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Name of the category, such as Length").pii(false).required().max(100),
  },

  checks: {
    name_unique: { unique: ["name"], message: "This category already exists" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
