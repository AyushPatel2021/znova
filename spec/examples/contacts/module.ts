import { defineModule } from "@znova/sdk";

export default defineModule({
  name: "contacts",
  version: "0.1.0",
  framework: "^0.1",
  label: "Contacts",
  summary: "People and organisations you work with",
  depends: ["base"],
});
