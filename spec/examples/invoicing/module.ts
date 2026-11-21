import { defineModule } from "@znova/sdk";

export default defineModule({
  name: "invoicing",
  version: "0.1.0",
  framework: "^0.1",
  label: "Invoicing",
  summary: "Customer invoices",
  depends: ["base", "contacts"],
});
