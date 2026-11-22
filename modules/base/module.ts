import { defineModule } from "@znova/sdk";

// The module every other module depends on: who signs in, with which roles and companies, and the
// shared reference data (currencies, countries, languages, units of measure).
export default defineModule({
  name: "base",
  version: "0.1.0",
  framework: "^0.1",
  label: "Base",
  summary: "Users, roles, companies, currencies, countries, languages and units of measure",
});
