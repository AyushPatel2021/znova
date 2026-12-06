import { f, model } from "@znova/sdk";

// One record per role an installed module declares; the install step keeps them in step with the
// manifests (decisions 7.1), so users can be given roles as ordinary references.
export const Role = model("base:role", {
  label: "Role",
  help: "A set of rights a module declares, given to users",
  display: "label",
  order: "key",

  fields: {
    key: f.string("Key").help("Role id as the module declares it, such as sales:manager").pii(false).required().readonly().max(127),
    label: f.string("Label").help("Name of the role as users see it").pii(false).required().max(200),
  },

  checks: {
    key_unique: { unique: ["key"], message: "Each role exists once" },
  },
});
