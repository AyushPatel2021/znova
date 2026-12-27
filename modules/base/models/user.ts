import { f, model } from "@znova/sdk";

import { loginInSignInForm } from "../lib/checks.ts";

// The principal: the framework reads sign-in, roles, companies and time zone from these fields
// (decisions 7.1). Only administrators write this model; what users change about themselves lives in
// base:user_preference. `company` and `tz` must stay here (the principal reads them), so a user cannot
// switch them alone yet: an open item in docs/status.md.
export const User = model("base:user", {
  label: "User",
  help: "A person who signs in",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Full name").pii().required().max(200),
    login: f.string("Login").help("Name or address the user signs in with").pii().required().max(254),
    active: f.bool("Active").help("Can sign in; inactive users keep their records and history").default(true),
    roles: f.refMany("base:role", "Roles").help("Roles that give the user rights"),
    company: f.ref("base:company", "Company").help("Company the user works in now; one of their companies"),
    companies: f.refMany("base:company", "Companies").help("Companies the user may work in and see records of"),
    tz: f.string("Time zone").help("IANA time zone dates and times are shown in, such as Europe/Brussels").pii(false).max(64).default("UTC"),
  },

  capabilities: { search: ["name", "login"] },

  checks: {
    login_unique: { unique: ["login"], message: "Another user already signs in with this login" },
    /**
     * The current company is one of the allowed companies. The framework never lets `company` widen what
     * `me.companies` grants (decisions 7.1); this keeps the stored value honest too.
     */
    company_allowed: {
      uses: (u) => [u.company, u.companies],
      test: (u) => u.company === null || u.companies.some((c) => c.id === u.company?.id) || "The user's company is not one of their companies",
      field: "company",
      message: "The user's company is one of their companies",
    },
    /**
     * The login is stored as sign-in looks it up (trimmed, lower case), so login_unique refuses a login
     * that differs from another only in case when it is written, not later when a password is set
     * (ZN-A517). Decisions 7.1 "Logins in the sign-in form".
     */
    login_sign_in_form: { uses: (u) => [u.login], test: (u) => loginInSignInForm(u.login), field: "login", message: "The login is lower case, without spaces at either end" },
  },

  // The user's language is read from their preferences (decisions 7.20 part 8): readable by its owner only, so the
  // framework reads that one field for a job or another user mailing them.
  principal: {
    login: "login",
    active: "active",
    roles: "roles.key",
    company: "company",
    companies: "companies",
    tz: "tz",
    language: { model: "base:user_preference", user: "user", path: "language.code" },
  },

  // Roles, companies and active, login fields grant access: only administrators write the principal
  // model and the models it points at for rights (decisions 7.1).
  access: {
    can: { user: ["read"], admin: "all" },
    rules: {
      /** Users read the users of the companies they are members of. */
      colleagues: { roles: ["user"], ops: ["read"], where: (u, me) => u.companies.in(me.companies) },
      /** Users read their own user record, also when they belong to no company yet. */
      themselves: { roles: ["user"], ops: ["read"], where: (u, me) => u.id.is(me.user) },
    },
  },
});
