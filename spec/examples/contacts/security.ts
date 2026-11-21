import { allow, and, cond, ctx, defineRole, defineSecurity, or, rule } from "@znova/sdk";

import { Contact } from "./models/contact.ts";
import { Tag } from "./models/tag.ts";

export const User = defineRole("contacts:user", { label: "Contacts user", help: "Reads all contacts of their companies, edits their own" });
export const Manager = defineRole("contacts:manager", { label: "Contacts manager", help: "Manages every contact and tag", implies: [User] });

export default defineSecurity({
  roles: [User, Manager],
  access: [
    allow(Contact, User, { read: true, create: true, update: true }),
    allow(Contact, Manager, { read: true, create: true, update: true, delete: true }),
    allow(Tag, User, { read: true }),
    allow(Tag, Manager, { read: true, create: true, update: true, delete: true }),
  ],
  rules: [
    rule(Contact, { name: "company_contacts", ops: { read: true, update: true, delete: true }, filter: or(cond("company", "=", null), cond("company", "in", ctx("companies"))) }),
    rule(Contact, { name: "own_contacts", roles: [User], ops: { update: true }, filter: and(cond("owner", "=", ctx("user"))) }),
    rule(Contact, { name: "all_contacts", roles: [Manager], ops: { update: true, delete: true }, filter: and() }),
  ],
});
