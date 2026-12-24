import { defineSchedule } from "@znova/sdk";

export const tick = defineSchedule({
  name: "tick",
  label: "Tick",
  help: "Every minute, a job that changes nothing, so the upgrade gate seeds the job tables",
  cron: "* * * * *",
  function: "tick",
  runAs: "upgrade_fixture:runner",
});
