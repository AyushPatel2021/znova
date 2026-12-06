import { f, model } from "@znova/sdk";

export const Tag = model("contacts:tag", {
  label: "Tag",
  help: "A label for grouping contacts",
  display: "name",

  fields: {
    name: f.string("Name").help("Label shown on contacts").pii(false).required().max(60),
    color: f.int("Color").help("Palette index used to draw the label").default(0),
  },

  checks: {
    name_unique: { unique: ["name"], message: "A tag with this name already exists" },
  },

  access: {
    can: { user: ["read"], manager: "all" },
  },
});
