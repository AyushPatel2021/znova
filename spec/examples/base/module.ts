import { defineModule } from "@znova/sdk";

// Spec example, not the real base module: the few models the other examples reference, and the
// public partial the example report includes (partials/).
export default defineModule({
  name: "base",
  version: "0.2.0",
  framework: "^0.1",
  label: "Base",
  summary: "Users, companies and currencies for the spec examples",
});
