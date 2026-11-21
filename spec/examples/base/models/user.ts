import { defineModel, f, unique } from "@znova/sdk";

export const User = defineModel(
  "base:user",
  {
    label: "User",
    help: "A person who signs in",
    fields: {
      name: f.string({ help: "Full name", pii: true, required: true, max: 200 }),
      login: f.email({ help: "Sign-in address", pii: true, required: true, index: true }),
      active: f.bool({ help: "Can sign in", default: true }),
    },
  },
  { display: "name", constraints: [unique("login_unique", ["login"], "Another user already signs in with this address")] },
);
