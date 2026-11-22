import { defineModel, f, unique } from "@znova/sdk";

// The principal: the framework reads sign-in, roles and companies from these fields (decisions 7.1).
export const User = defineModel(
  "base:user",
  {
    label: "User",
    help: "A person who signs in",
    fields: {
      name: f.string({ help: "Full name", pii: true, required: true, max: 200 }),
      login: f.email({ help: "Sign-in address", pii: true, required: true, index: true }),
      active: f.bool({ help: "Can sign in", default: true }),
      roles: f.refMany({ help: "Roles that give the user rights", target: "base:role" }),
      company: f.ref({ help: "Company the user works in now", target: "base:company" }),
      companies: f.refMany({ label: "Allowed companies", help: "Companies the user may work in", target: "base:company" }),
      tz: f.string({ label: "Time zone", help: "IANA time zone dates and times are shown in, such as Europe/Brussels", pii: false, max: 64 }),
    },
  },
  {
    display: "name",
    constraints: [unique("login_unique", ["login"], "Another user already signs in with this address")],
    principal: { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies", tz: "tz" },
  },
);
