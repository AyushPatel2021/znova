import { always, f, model } from "@znova/sdk";

export const Contact = model("contacts:contact", {
  label: "Contact",
  help: "A person or an organisation",
  display: "name",
  order: "name",
  person: true,

  fields: {
    name: f.string("Name").help("Full name or company name").pii({ ai: true }).required().max(200),
    kind: f.enum("Kind", { person: "Person", organisation: "Organisation" }).help("Whether this is a person or an organisation").default("person"),
    email: f.email("Email").help("Main email address").pii().index(),
    phone: f.phone("Phone").help("Main phone number").pii(),
    website: f.url("Website").help("Public website").pii(false),
    notes: f.richText("Notes").help("Internal notes").pii({ ai: true }),
    birthday: f.date("Birthday").help("Date of birth, for people").pii(),
    photo: f.file("Photo").help("Portrait or logo").pii().maxBytes(5_000_000).mime("image/png", "image/jpeg"),
    company: f.ref("base:company", "Company").help("Company that owns the contact"),
    owner: f.ref("base:user", "Owner").help("User responsible for the contact").onDelete("set_null"),
    parent: f.ref("contacts:contact", "Works for").help("Organisation this person works for").onDelete("set_null").subject("retain", "The people of an organisation keep their own records"),
    people: f.children("contacts:contact", "People").help("People who work for this organisation").inverse("parent"),
    tags: f.refMany("contacts:tag", "Tags").help("Labels for grouping contacts"),
    extra: f.json("Extra").help("Data imported from other systems, kept as is").pii({ erase: {} }),
    tax_number: f.string("Tax number").help("National tax or registration number").pii({ sensitive: true, lookup: true }).max(40),
  },

  capabilities: { history: true, timeline: true, search: ["name", "email"], embed: ["name", "notes", "parent.name"], files: true },

  checks: {
    /** Only people have a birthday. */
    person_birthday: { where: (c) => c.kind.is("person").or(c.birthday.isEmpty()), message: "Only people have a birthday" },
    /** A contact of no company, or of one the user works in: judged as the user writes it. */
    own_company: { caller: (c, me) => c.company.isEmpty().or(c.company.in(me.companies)), message: "Pick one of your companies", field: "company" },
  },

  access: {
    can: { user: ["read", "create", "update"], manager: "all" },
    rules: {
      /** Contacts of no company, or of one the user works in. */
      company_contacts: { restrict: true, ops: ["read", "update", "delete"], where: (c, me) => c.company.isEmpty().or(c.company.in(me.companies)) },
      /** Contacts users edit: their own. */
      own_contacts: { roles: ["user"], ops: ["update"], where: (c, me) => c.owner.is(me.user).and() },
      /** Managers edit and delete every contact. */
      all_contacts: { roles: ["manager"], ops: ["update", "delete"], where: () => always() },
    },
  },
});
