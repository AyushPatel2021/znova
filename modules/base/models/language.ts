import { defineModel, f, logic, unique } from "@znova/sdk";

export const Language = defineModel(
  "base:language",
  {
    label: "Language",
    help: "A language the interface, documents and mail can be shown in",
    fields: {
      code: f.string({ help: "BCP 47 language tag, such as en, fr or pt-BR", pii: false, required: true, max: 35 }),
      name: f.string({ help: "Name of the language in itself, such as Français", pii: false, required: true, max: 100 }),
      active: f.bool({ help: "Users may choose it", default: false }),
      direction: f.enum({ help: "Direction text is written in", values: { ltr: "Left to right", rtl: "Right to left" }, required: true, default: "ltr" }),
    },
  },
  {
    display: "name",
    order: [{ field: "name" }],
    capabilities: { search: ["code", "name"] },
    constraints: [
      unique("code_unique", ["code"], "This language already exists"),
      logic("code_format", { function: "languageCodeFormat", depends: ["code"] }, "The code is a BCP 47 language tag"),
    ],
  },
);
