import { defineRoles } from "@znova/sdk";

export default defineRoles({
  user: { label: "Salesperson", help: "Creates quotations and follows their own orders", implies: ["contacts:user"] },
  manager: { label: "Sales manager", help: "Sees and changes every order", implies: ["user"] },
});
