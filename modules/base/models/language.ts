import { f, model } from "@znova/sdk";

/**
 * A BCP 47 tag in its canonical case: a language (2 to 3 letters, or 5 to 8 when registered), then an
 * optional script (`Latn`), region (`BR` or `419`) and variants. Extensions and private use are not
 * offered as interface languages.
 */
const LANGUAGE_TAG = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?(?:-(?:[0-9a-z]{5,8}|[0-9][0-9a-z]{3}))*$/;

export const Language = model("base:language", {
  label: "Language",
  help: "A language the interface, documents and mail can be shown in",
  display: "name",
  order: "name",

  fields: {
    code: f.string("Code").help("BCP 47 language tag, such as en, fr or pt-BR").pii(false).required().max(35),
    name: f.string("Name").help("Name of the language in itself, such as Français").pii(false).required().max(100),
    active: f.bool("Active").help("Users may choose it").default(false),
    direction: f.enum("Direction", { ltr: "Left to right", rtl: "Right to left" }).help("Direction text is written in").required().default("ltr"),
  },

  capabilities: { search: ["code", "name"] },

  checks: {
    code_unique: { unique: ["code"], message: "This language already exists" },
    /** The code is a BCP 47 language tag such as en, pt-BR or sr-Latn. */
    code_format: {
      uses: (l) => [l.code],
      test: (l) => l.code === null || LANGUAGE_TAG.test(l.code) || `${l.code} is not a BCP 47 language tag such as en, pt-BR or sr-Latn`,
      field: "code",
      message: "The code is a BCP 47 language tag",
    },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
