import { defineRoles } from "@znova/sdk";

export default defineRoles({
  user: { label: "Fixture user", help: "Reads and writes the fixture items of the upgrade gate" },
  runner: { label: "Fixture runner", help: "The role the fixture's schedule runs as", implies: ["user"] },
});
