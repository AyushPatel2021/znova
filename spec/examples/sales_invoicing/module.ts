import { defineModule } from "@znova/sdk";

// A bridge: installed automatically once both sales and invoicing are, so neither knows the other.
export default defineModule({
  name: "sales_invoicing",
  version: "0.1.1",
  framework: "^0.1",
  label: "Sales invoicing",
  summary: "Invoice confirmed sales orders",
  depends: ["sales", "invoicing"],
  bridge: true,
});
