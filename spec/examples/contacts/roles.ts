import { defineRoles } from "@znova/sdk";

export default defineRoles({
  user: { label: "Contacts user", help: "Reads all contacts of their companies, edits their own" },
  manager: { label: "Contacts manager", help: "Manages every contact and tag", implies: ["user"] },
});
