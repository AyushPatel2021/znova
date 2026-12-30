import { f, model } from "@znova/sdk";

// A numbered record of the upgrade gate (docs/decisions.md 5 "RO2 gate", 7.17): its number is drawn per kind
// and per year of its date, so the seed fills the sequence counter table with series that use both the scope
// and the period part of the key. The sequence is the same in every fixture version: its kind, scope, reset and
// date never change on an installed field (ZN-H818). `kind` has its own index from version 2 on, so version 2's
// release builds an index in its expand while its contract drops the one on the item's note.
export const Entry = model("upgrade_fixture:entry", {
  label: "Fixture entry",
  help: "A numbered record of the upgrade gate's fixture module",
  display: "number",
  order: "dated_on, id",

  fields: {
    number: f.string("Number").help("Reference drawn when the entry is created, per kind and year").pii(false).readonly().index().max(32).sequence({
      format: "ENT-{year}-{n:4}",
      reset: "year",
      scope: ["kind"],
      date: "dated_on",
    }),
    kind: f.enum("Kind", { inbound: "Inbound", outbound: "Outbound" }).help("Which series numbers the entry").required().default("inbound").index(),
    dated_on: f.date("Dated on").help("Date of the entry; its year picks the series").pii(false),
  },

  access: {
    can: { user: "all", runner: ["read"] },
    rules: {
      /** The runner reads inbound entries: an `=` condition, so the planner gives the model's order an index led by
       *  `kind` (docs/decisions.md 5 "Filter in the default order") and the gate builds it on seeded rows. */
      inbound_only: { roles: ["runner"], ops: ["read"], where: (e) => e.kind.is("inbound") },
    },
  },
});
