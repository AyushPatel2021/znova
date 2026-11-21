import { defineModel, f, unique } from "@znova/sdk";

export const Tag = defineModel(
  "contacts:tag",
  {
    label: "Tag",
    help: "A label for grouping contacts",
    fields: {
      name: f.string({ help: "Label shown on contacts", pii: false, required: true, max: 60 }),
      color: f.int({ help: "Palette index used to draw the label", default: 0 }),
    },
  },
  { display: "name", constraints: [unique("name_unique", ["name"], "A tag with this name already exists")] },
);
