import { and, cond, date, defineSchedule } from "@znova/sdk";

import { Order } from "./models/order.ts";
import { Manager } from "./security.ts";

export const expireQuotations = defineSchedule({
  name: "expire_quotations",
  label: "Expire quotations",
  help: "Every night, cancels quotations quoted more than 30 days ago",
  cron: "0 2 * * *",
  function: "expireQuotations",
  runAs: Manager,
  model: Order,
  filter: and(cond("state", "=", "draft"), cond("quoted_on", "<", date("today-30d"))),
  reads: ["state", "number"],
});
