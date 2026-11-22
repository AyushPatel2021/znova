import { defineModel, f, logic, unique } from "@znova/sdk";

// The principal: the framework reads sign-in, roles, companies and time zone from these fields
// (decisions 7.1). Only administrators write this model; what users change about themselves lives in
// base:user_preference. `company` and `tz` must stay here (the principal reads them), so a user cannot
// switch them alone yet: an open item in docs/status.md.
export const User = defineModel(
  "base:user",
  {
    label: "User",
    help: "A person who signs in",
    fields: {
      name: f.string({ help: "Full name", pii: true, required: true, max: 200 }),
      login: f.string({ help: "Name or address the user signs in with", pii: true, required: true, max: 254 }),
      active: f.bool({ help: "Can sign in; inactive users keep their records and history", default: true }),
      roles: f.refMany({ help: "Roles that give the user rights", target: "base:role" }),
      company: f.ref({ help: "Company the user works in now; one of their companies", target: "base:company" }),
      companies: f.refMany({ help: "Companies the user may work in and see records of", target: "base:company" }),
      tz: f.string({ label: "Time zone", help: "IANA time zone dates and times are shown in, such as Europe/Brussels", pii: false, max: 64, default: "UTC" }),
    },
  },
  {
    display: "name",
    order: [{ field: "name" }],
    capabilities: { search: ["name", "login"] },
    constraints: [
      unique("login_unique", ["login"], "Another user already signs in with this login"),
      logic("company_allowed", { function: "companyAllowed", depends: ["company", "companies"] }, "The user's company is one of their companies"),
    ],
    principal: { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies", tz: "tz" },
  },
);
