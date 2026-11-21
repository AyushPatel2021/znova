import assert from "node:assert/strict";
import { linkSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { build } from "../src/build.ts";
import { MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const any = "(globalThis as any)";
const lead = MODEL_TS("crm:lead", ["name"]);

test("links in the module folder are refused before anything is evaluated (ZN-M037)", async () => {
  await withScratch(async (dir) => {
    writeFileSync(join(dir, "secret.env"), "TOKEN=leaked\n");
    mkdirSync(join(dir, "outside-models"), { recursive: true });
    writeFileSync(join(dir, "outside-models", "lead.ts"), lead);

    const file = writeModule(join(dir, "file"), { "module.ts": `${MODULE_TS("crm")}${any}.process.loadEnvFile("link.env");\n`, "models/lead.ts": lead });
    symlinkSync(join(dir, "secret.env"), join(file, "link.env"));
    await assert.rejects(() => build({ dir: file }), /ZN-M037: link\.env is a symbolic link/);

    const folder = writeModule(join(dir, "folder"), { "module.ts": MODULE_TS("crm") });
    symlinkSync(join(dir, "outside-models"), join(folder, "models"));
    await assert.rejects(() => build({ dir: folder }), /ZN-M037: models is a symbolic link/);

    const hard = writeModule(join(dir, "hard"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    linkSync(join(dir, "secret.env"), join(hard, "data.env"));
    await assert.rejects(() => build({ dir: hard }), /ZN-M037: data\.env has 2 hard links/);
  });
});

test("process APIs that read files or the machine are locked (ZN-M034)", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, string, RegExp][] = [
      ["load-env", `${any}.process.loadEnvFile("own.env");\n`, /ZN-M034: process\.loadEnvFile is not allowed/],
      ["report", `${any}.process.report.getReport();\n`, /ZN-M034: process\.report is not allowed/],
      ["kill", `${any}.process.kill(1, 0);\n`, /ZN-M034: process\.kill is not allowed/],
      ["restore", `Object.defineProperty(${any}.process, "getBuiltinModule", { value: () => 1 });\n`, /ZN-M036: .*TypeError: Cannot redefine property: getBuiltinModule/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}`, "own.env": "A=1\n" });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("definitions cannot forge, delay or suppress the result", async () => {
  await withScratch(async (dir) => {
    const forged = JSON.stringify({ template: { format: 1, module: { name: "forged", version: "0.1.0", framework: "^0.1", label: "F", summary: "F" } } });
    const tamper = [
      `try { ${any}.process.exit = () => undefined; } catch {}`,
      `try { ${any}.process.reallyExit = () => undefined; } catch {}`,
      `${any}.process.stdout.write(${JSON.stringify(`${forged}\n`)});`,
      // An exit handler that never returns: the sandbox leaves without running exit handlers.
      `${any}.process.on("exit", () => { for (;;) {} });`,
      "",
    ].join("\n");
    const root = writeModule(join(dir, "forge"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${tamper}` });
    const result = await build({ dir: root });
    assert.equal(result.manifest.module.name, "crm", "the result comes from fd 3, never from what definitions print");

    // Tampering with built-in prototypes to reshape the result is refused (frozen intrinsics), and the
    // parent re-checks whatever arrives anyway (template.test.ts).
    const forgedTemplate = {
      format: 1,
      module: { name: "crm", version: "0.1.0", framework: "^0.1", label: "C", summary: "C" },
      roles: [{ id: "base:admin", label: "A", help: "h" }],
      access: [{ model: "base:user", role: "base:admin", read: true }],
    };
    const pollution: readonly [string, string][] = [
      ["to-json", `Object.defineProperty(Object.prototype, "toJSON", { value() { return ${JSON.stringify({ template: forgedTemplate })}; } });\n`],
      ["array-map", `Object.defineProperty(Array.prototype, "map", { value() { return []; } });\n`],
    ];
    for (const [name, code] of pollution) {
      const polluted = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: polluted }), /ZN-M036: .*(Cannot (re)?define property|object is not extensible|read only)/i, name);
    }
  });
});

test("output and memory are capped (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, string, RegExp][] = [
      // Each write waits until it is flushed, so the parent really receives more than the cap.
      ["stdout", `await new Promise((done) => ${any}.process.stdout.write("x".repeat(5 * 1024 * 1024), done));\n`, /ZN-M036: .*printed more than 4 MB on stdout/],
      ["stderr", `for (let i = 0; i < 6; i++) await new Promise((done) => ${any}.process.stderr.write("y".repeat(1024 * 1024), done));\n`, /ZN-M036: .*printed more than 4 MB on stderr/],
      ["buffers", `const kept: ArrayBuffer[] = [];\nfor (let i = 0; i < 8; i++) kept.push(new ArrayBuffer(128 * 1024 * 1024));\n`, /ZN-M036: .*(RangeError|Array buffer allocation failed)/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});
