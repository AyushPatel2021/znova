import { defineModel, f, unique } from "@znova/sdk";

// One record per role an installed module declares. The install step creates them, matched on the key
// (decisions 7.1); the key is readonly, so nobody can rename a record into a more powerful role.
export const Role = defineModel(
  "base:role",
  {
    label: "Role",
    help: "A set of rights a module declares, given to users",
    fields: {
      key: f.string({ help: "Role id as the module declares it, such as sales:manager", pii: false, required: true, readonly: true, max: 127 }),
      label: f.string({ help: "Name of the role as users see it", pii: false, required: true, max: 200 }),
      help: f.text({ help: "What the role lets its users do", pii: false }),
    },
  },
  { display: "label", order: [{ field: "key" }], constraints: [unique("key_unique", ["key"], "Each role exists once")] },
);
