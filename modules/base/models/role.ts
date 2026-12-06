import { f, model } from "@znova/sdk";

export const Role = model("base:role", {
  label: "Role",
  help: "A set of rights a module declares, given to users",
  display: "label",
  order: "key",

  fields: {
    key: f.string("Key").help("Role id as the module declares it, such as sales:manager").pii(false).required().readonly().max(127),
    label: f.string("Label").help("Name of the role as users see it").pii(false).required().max(200),
    help: f.text("Help").help("What the role lets its users do").pii(false),
  },

  checks: {
    key_unique: { unique: ["key"], message: "Each role exists once" },
  },

  // Role records are created by the install step; administrators may only rename and describe them.
  access: {
    can: { user: ["read"], admin: ["read", "update"] },
  },
});
