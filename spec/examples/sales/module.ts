import { defineModule } from "@znova/sdk";

export default defineModule({
  name: "sales",
  version: "0.2.10",
  framework: "^0.1",
  label: "Sales",
  summary: "Quotations and sales orders",
  depends: ["base", "contacts"],
});
