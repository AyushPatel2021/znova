import { f, model } from "@znova/sdk";

// The upgrade gate's own model (docs/decisions.md 5 "RO2 gate"): a unique code, so a shipped record of
// a later version can collide with a seeded one and hold that tenant.
// Only version 1 indexes the note: version 2's release has a contract step, the drop of that index, that the
// release before leaves to this one.
export const Item = model("upgrade_fixture:item", {
  label: "Fixture item",
  help: "A record of the upgrade gate's fixture module",
  display: "code",
  order: "code",

  fields: {
    code: f.string("Code").help("Unique code of the item").pii(false).required().max(32),
    note: f.string("Note").help("Free text kept across upgrades").pii(false).max(200).index(),
    attachment: f.file("Attachment").help("A small text file, so the gate seeds the file tables").pii(false).maxBytes(4096).mime("text/plain"),
  },

  checks: {
    code_unique: { unique: ["code"], message: "This code already exists" },
  },

  access: {
    can: { user: "all", runner: ["read"] },
  },
});

