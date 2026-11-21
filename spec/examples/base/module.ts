import { defineModule } from "@znova/sdk";

// Spec example, not the real base module: the few models the other examples reference.
export default defineModule({
  name: "base",
  version: "0.1.0",
  framework: "^0.1",
  label: "Base",
  summary: "Users, companies and currencies for the spec examples",
});
