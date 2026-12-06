import { f, model } from "@znova/sdk";

// The principal: the framework reads sign-in, roles and companies from these fields (decisions 7.1).
export const User = model("base:user", {
  label: "User",
  help: "A person who signs in",
  display: "name",

  fields: {
    name: f.string("Name").help("Full name").pii().required().max(200),
    login: f.email("Login").help("Sign-in address").pii().required().index(),
    active: f.bool("Active").help("Can sign in").default(true),
    roles: f.refMany("base:role", "Roles").help("Roles that give the user rights"),
    company: f.ref("base:company", "Company").help("Company the user works in now"),
    companies: f.refMany("base:company", "Allowed companies").help("Companies the user may work in"),
    tz: f.string("Time zone").help("IANA time zone dates and times are shown in, such as Europe/Brussels").pii(false).max(64),
  },

  checks: {
    login_unique: { unique: ["login"], message: "Another user already signs in with this address" },
  },

  principal: { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies", tz: "tz" },
});
