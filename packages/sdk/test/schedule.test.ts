import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { cond, defineModel, defineSchedule, f } from "../src/index.ts";
import { build } from "../src/build.ts";
import { requireCron } from "../src/schedule.ts";
import { MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const Lead = defineModel("crm:lead", { label: "Lead", help: "A lead", fields: { state: f.enum({ help: "Stage", values: { open: "Open", won: "Won" } }) } });

const base = {
  name: "nightly",
  label: "Nightly",
  help: "Looks at open leads every night",
  cron: "0 2 * * *",
  function: "nightly",
  runAs: "crm:user",
} as const;

test("defineSchedule writes the manifest entry, leaving out what is not set", () => {
  assert.deepEqual(defineSchedule(base).json, { name: "nightly", label: "Nightly", help: "Looks at open leads every night", cron: "0 2 * * *", function: "nightly", run_as: "crm:user" });
  const full = defineSchedule({ ...base, model: Lead, filter: cond("state", "=", "open"), reads: ["state"] });
  assert.deepEqual(full.json, { ...defineSchedule(base).json, model: "crm:lead", filter: ["state", "=", "open"], reads: ["state"] });
  assert.equal(full.kind, "schedule");
});

test("defineSchedule refuses what the manifest would refuse", () => {
  const cases: readonly [Partial<Record<keyof typeof base, string>> & { reads?: readonly string[] }, RegExp][] = [
    [{ name: "Nightly" }, /schedule name "Nightly" is not snake_case/],
    [{ name: `n${"_x".repeat(32)}` }, /is 65 characters long, more than 64/],
    [{ help: " " }, /help of schedule nightly must be a non-empty string/],
    [{ function: "night-ly" }, /function of schedule nightly "night-ly" is not a function name/],
    [{ runAs: "user" }, /runAs of schedule nightly "user" is not a model id/],
    [{ cron: "0 2 * *" }, /not five fields/],
    [{ reads: ["state"] }, /has a filter or reads but no model/],
  ];
  for (const [change, message] of cases) {
    assert.throws(() => defineSchedule({ ...base, ...change } as typeof base), message);
  }
});

test("cron expressions follow the engine's grammar", () => {
  for (const ok of ["* * * * *", "0 2 * * *", "*/15 9-17 * * 1-5", "0 0 1,15 * 0", "5 4 * 12 7", "0 9-17/4 * * *"]) {
    requireCron("cron", ok); // throws on a refusal, failing the test
  }
  const bad: readonly [string, RegExp][] = [
    ["0 2 * * * *", /five fields/],
    ["0  2 * * *", /five fields/],
    ["60 * * * *", /in the minute field is not a number from 0 to 59/],
    ["* 24 * * *", /hour field/],
    ["* * 0 * *", /day of month field/],
    ["* * * 13 *", /month field/],
    ["* * * * 8", /day of week field/],
    ["*/0 * * * *", /from 1 to 59/],
    ["5/2 * * * *", /a step follows \* or a range/],
    ["1/2/3 * * * *", /two steps/],
    ["10-5 * * * *", /runs backwards/],
    ["+1 * * * *", /not a number/],
    ["1,,2 * * * *", /not a number/],
    ["mon * * * *", /not a number/],
    [`${"1,".repeat(50)}1 * * * *`, /longer than 100/],
  ];
  for (const [cron, message] of bad) assert.throws(() => requireCron("cron", cron), message, cron);
});

test("schedules.ts is loaded, sorted by name, and checked against the bundle and depends", async () => {
  await withScratch(async (dir) => {
    const security = `import { allow, defineRole, defineSecurity } from "@znova/sdk";\nimport { M } from "./models/lead.ts";\nexport const User = defineRole("crm:user", { label: "User", help: "Works leads" });\nexport default defineSecurity({ roles: [User], access: [allow(M, User, { read: true })] });\n`;
    const logic = "export function nightly(batch: unknown) { return { ops: [] }; }\nexport function weekly(batch: unknown) { return { ops: [] }; }\n";
    const schedule = (name: string, fn: string, extra = ""): string =>
      `export const ${name} = defineSchedule({ name: ${JSON.stringify(name)}, label: "S", help: "Runs", cron: "0 2 * * *", function: ${JSON.stringify(fn)}, runAs: "crm:user"${extra} });\n`;
    const head = `import { defineSchedule } from "@znova/sdk";\nimport { M } from "./models/lead.ts";\n`;
    const files = (schedules: string): Record<string, string> => ({
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": MODEL_TS("crm:lead", ["name"]),
      "security.ts": security,
      "logic/lead.ts": logic,
      "schedules.ts": head + schedules,
    });
    const ok = await build({ dir: writeModule(join(dir, "ok"), files(schedule("weekly", "weekly") + schedule("nightly", "nightly", ', model: M, reads: ["name"]'))) });
    assert.deepEqual(
      ok.manifest.schedules?.map((s) => [s.name, s.model ?? null, s.reads ?? []]),
      [
        ["nightly", "crm:lead", ["name"]],
        ["weekly", null, []],
      ],
    );
    assert.deepEqual(Object.keys(ok.manifest).slice(-2), ["schedules", "logic"], "schedules come before logic, as the engine writes them");
    const cases: readonly [string, string, RegExp][] = [
      ["missing", schedule("nightly", "daily"), /ZN-M039: the logic of crm does not export daily \(schedule nightly\)/],
      ["none", "export const x = 1;\n", /schedules\.ts exports no schedule/],
      ["twice", schedule("nightly", "nightly") + schedule("nightly", "weekly").replace("const nightly", "const other"), /schedule nightly is defined twice/],
      ["role", schedule("nightly", "nightly").replace('"crm:user"', '"sales:user"'), /role of schedule nightly sales:user belongs to module sales, which crm does not depend on/],
    ];
    for (const [name, text, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name), files(text)) }), message, name);
    }
  });
});
