import { f, model } from "@znova/sdk";

const HEX_COLOUR = /^#[0-9a-fA-F]{6}$/;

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
    logo: f.file("Logo").help("Logo printed on the company's documents and mail").pii(false),
    color: f.string("Brand colour").help("Main colour of the company's documents and mail, as a hex colour such as #1f4e79").pii(false).max(7),
    accent: f.string("Accent colour").help("Second colour of the company's documents and mail, as a hex colour such as #c55a11").pii(false).max(7),
  },

  // Mail and reports take the logo and the colours from here (decisions 7.24 part 8).
  capabilities: { search: ["name"], brand: { logo: "logo", color: "color", accent: "accent" } },

  checks: {
    /** A brand colour is `#` and six hex digits, the only form a document writer uses. */
    color_format: {
      uses: (c) => [c.color],
      test: (c) => !c.color || HEX_COLOUR.test(c.color) || `${c.color} is not a hex colour such as #1f4e79`,
      field: "color",
      message: "The brand colour is a hex colour such as #1f4e79",
    },
    accent_format: {
      uses: (c) => [c.accent],
      test: (c) => !c.accent || HEX_COLOUR.test(c.accent) || `${c.accent} is not a hex colour such as #c55a11`,
      field: "accent",
      message: "The accent colour is a hex colour such as #c55a11",
    },
  },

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
