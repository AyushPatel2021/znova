import { defineModule } from "@znova/sdk";

// The upgrade gate's fixture module, version 3 of 3 (docs/decisions.md 5 "RO2 gate"); installed in the
// gate's job only, never shipped.
export default defineModule({
  name: "upgrade_fixture",
  version: "0.3.1",
  framework: "^0.1",
  label: "Upgrade gate fixture",
  summary: "Seeds the framework's job, hold and sequence counter tables for the upgrade gate",
});
