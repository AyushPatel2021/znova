import { defineRoles } from "@znova/sdk";

export default defineRoles({
  user: { label: "User", help: "Signs in, reads the shared reference data and arranges their own workspace" },
  admin: { label: "Administrator", help: "Manages users, their roles and companies, and the shared reference data", implies: ["user"] },
});
