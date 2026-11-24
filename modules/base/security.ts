import { allow, cond, ctx, defineRole, defineSecurity, rule } from "@znova/sdk";

import { Company } from "./models/company.ts";
import { Country } from "./models/country.ts";
import { Currency } from "./models/currency.ts";
import { Language } from "./models/language.ts";
import { Role } from "./models/role.ts";
import { Unit } from "./models/unit.ts";
import { UnitCategory } from "./models/unit_category.ts";
import { User } from "./models/user.ts";
import { UserPreference } from "./models/user_preference.ts";

export const BaseUser = defineRole("base:user", { label: "User", help: "Signs in, reads the shared reference data and arranges their own workspace" });
export const Admin = defineRole("base:admin", {
  label: "Administrator",
  help: "Manages users, their roles and companies, and the shared reference data",
  implies: [BaseUser],
});

const REFERENCE_DATA = [Currency, Country, Language, Unit, UnitCategory] as const;

export default defineSecurity({
  roles: [BaseUser, Admin],
  access: [
    // Roles, companies and active, login fields grant access: only administrators write the principal
    // model and the models it points at for rights (decisions 7.1).
    allow(User, BaseUser, { read: true }),
    allow(User, Admin, { read: true, create: true, update: true, delete: true }),
    allow(Role, BaseUser, { read: true }),
    // Role records are created by the install step; administrators may only rename and describe them.
    allow(Role, Admin, { read: true, update: true }),
    allow(Company, BaseUser, { read: true }),
    allow(Company, Admin, { read: true, create: true, update: true, delete: true }),
    ...REFERENCE_DATA.map((model) => allow(model, BaseUser, { read: true })),
    ...REFERENCE_DATA.map((model) => allow(model, Admin, { read: true, create: true, update: true, delete: true })),
    allow(UserPreference, BaseUser, { read: true, create: true, update: true, delete: true }),
  ],
  rules: [
    // The membership rules (member_companies and colleagues) name only BaseUser. Admin holds the same rights with no grant rule of its own,
    // and a role with the right and no grant rule sees every row, so administrators reach every company
    // and user of the tenant (decisions 7.1, account-wide; never add Admin to these rules).
    rule(Company, { name: "member_companies", roles: [BaseUser], ops: { read: true }, filter: cond("id", "in", ctx("companies")) }),
    rule(User, { name: "colleagues", roles: [BaseUser], ops: { read: true }, filter: cond("companies", "in", ctx("companies")) }),
    rule(UserPreference, {
      name: "own_preferences",
      roles: [BaseUser],
      ops: { read: true, create: true, update: true, delete: true },
      filter: cond("user", "=", ctx("user")),
    }),
  ],
});
