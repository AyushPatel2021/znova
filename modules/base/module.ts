import { defineModule } from "@znova/sdk";

// The module every other module depends on: who signs in, with which roles and companies, and the
// shared reference data (currencies, countries, languages, units of measure), and the public partials
// every module's mail and reports include (partials/).
export default defineModule({
  name: "base",
  version: "0.3.0",
  framework: "^0.1",
  label: "Base",
  summary: "Users, roles, companies, currencies, countries, languages and units of measure",
});
