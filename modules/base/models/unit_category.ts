import { defineModel, f, unique } from "@znova/sdk";

export const UnitCategory = defineModel(
  "base:unit_category",
  {
    label: "Unit category",
    help: "A kind of quantity, such as length or weight; quantities convert only between units of one category",
    fields: {
      name: f.string({ help: "Name of the category, such as Length", pii: false, required: true, max: 100 }),
    },
  },
  { display: "name", order: [{ field: "name" }], constraints: [unique("name_unique", ["name"], "This category already exists")] },
);
