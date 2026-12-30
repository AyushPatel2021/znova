import { f, model } from "@znova/sdk";

// The upgrade gate's own model (docs/decisions.md 5 "RO2 gate"): a unique code, so a shipped record of
// a later version can collide with a seeded one and hold that tenant.
// Only version 1 indexes the note: version 2's release has a contract step, the drop of that index, that the
// release before leaves to this one.
// The amount is a decimal in the default order and in a record rule, so the planner gives it path indexes in every
// version and the gate upgrades them over seeded rows: no value, zero, both signs, one value at two scales and one
// longer than a float holds (docs/decisions.md 5 "Indexes for declared paths", *Leakproof comparisons*).
export const Item = model("upgrade_fixture:item", {
  label: "Fixture item",
  help: "A record of the upgrade gate's fixture module",
  display: "code",
  order: "amount, code",

  fields: {
    code: f.string("Code").help("Unique code of the item").pii(false).required().max(32),
    note: f.string("Note").help("Free text kept across upgrades").pii(false).max(200).index(),
    attachment: f.file("Attachment").help("A small text file, so the gate seeds the file tables").pii(false).maxBytes(4096).mime("text/plain"),
    amount: f.decimal("Amount", 26, 6).help("An exact amount kept across upgrades"),
  },

  checks: {
    code_unique: { unique: ["code"], message: "This code already exists" },
  },

  access: {
    can: { user: "all", runner: ["read"] },
    rules: {
      /** The runner reads the amounts from zero up: a range on a decimal, so the rule's path is one too. The user role
       *  has no rule, so the gate's administrator, who holds both, reads every item back. */
      from_zero: { roles: ["runner"], ops: ["read"], where: (i) => i.amount.gte("0") },
    },
  },
});

