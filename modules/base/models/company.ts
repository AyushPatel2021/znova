import { f, model } from "@znova/sdk";

export const Company = model("base:company", {
  label: "Company",
  help: "A legal entity that owns records; users work in one or more",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Registered name").pii(false).required().max(200),
    currency: f.ref("base:currency", "Currency").help("Currency the company keeps its books in").required(),
    country: f.ref("base:country", "Country").help("Country the company is registered in"),
    parent: f.ref("base:company", "Parent company").help("Company that holds this one, when it belongs to a group").onDelete("set_null"),
  },

  capabilities: { search: ["name"] },

  access: {
    can: { user: ["read"], admin: "all" },
    rules: {
      // The membership rules (member_companies and colleagues) name only user. Admin holds the same
      // rights with no grant rule of its own, and a role with the right and no grant rule sees every
      // row, so administrators reach every company and user of the tenant (decisions 7.1,
      // account-wide; never add admin to these rules).
      /** Users read the companies they are members of. */
      member_companies: { roles: ["user"], ops: ["read"], where: (c, me) => c.id.in(me.companies) },
    },
  },
});
