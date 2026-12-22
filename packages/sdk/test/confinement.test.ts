// What module code cannot reach while it is evaluated: no import or global leads out (ZN-M034), the
// sandbox's permission model refuses every way out on its own, and one evaluation runs at a time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { build, MODEL_TS, MODULE_TS, SPEC, withScratch, writeModule } from "./helpers.ts";

test("loadModule refuses a second evaluation while one runs", () => {
  // In a process of its own: loadModule registers the sandbox's loader hooks, which refuse every import
  // by code that is neither the module, the SDK nor typescript, so they would break this test process.
  const dir = JSON.stringify(join(SPEC, "examples", "base"));
  const script = [
    `import { loadModule } from ${JSON.stringify(new URL("../src/load.ts", import.meta.url).href)};`,
    `import { checkModuleFiles } from ${JSON.stringify(new URL("../src/shadow.ts", import.meta.url).href)};`,
    `const first = loadModule(${dir}, await checkModuleFiles(${dir}));`,
    "const second = await loadModule(\"x\", { hashes: new Map(), unreadable: new Map() }).then(() => \"ran\", (e) => e.message);",
    "await first;",
    "console.log(second);",
  ].join("\n");
  const out = execFileSync(process.execPath, ["--input-type=module", "--disable-warning=ExperimentalWarning", "-e", script], { encoding: "utf8" });
  assert.match(out, /ZN-M036: loadModule is already evaluating/);
});

test("definitions are pure: every way out fails with ZN-M034", async () => {
  await withScratch(async (dir) => {
    const any = "(globalThis as any)";
    const marker = JSON.stringify(join(dir, "escaped"));
    const cases: readonly [string, string, RegExp | undefined][] = [
      ["import-fs", `import { readFileSync } from "node:fs";\nvoid readFileSync;\n`, /ZN-M034: models\/lead\.ts importing "node:fs" is not allowed/],
      ["import-outside", `import "../../outside.ts";\n`, /ZN-M034: .*outside\.ts/],
      ["dynamic-import", `await import("node:child_process");\n`, /ZN-M034: models\/lead\.ts importing "node:child_process"/],
      ["get-builtin-module", `${any}.process.getBuiltinModule("node:child_process").execFileSync("touch", [${marker}]);\n`, /ZN-M034: process\.getBuiltinModule is not allowed/],
      ["process-binding", `${any}.process.binding("fs");\n`, /ZN-M034: process\.binding is not allowed/],
      ["timer", `${any}.setTimeout(() => ${any}.fetch("https://example.com"), 0);\n`, /ZN-M034: setTimeout is not allowed/],
      ["immediate", `${any}.setImmediate(() => undefined);\n`, /ZN-M034: setImmediate is not allowed/],
      ["websocket", `new ${any}.WebSocket("ws://127.0.0.1:9/");\n`, /ZN-M034: WebSocket is not allowed/],
      ["fetch", `await ${any}.fetch("https://example.com");\n`, /ZN-M034: fetch is not allowed/],
      ["env", `if (Object.keys(${any}.process.env).length > 0) throw new Error("the sandbox leaks the environment");\n`, undefined],
    ];
    writeFileSync(join(dir, "outside.ts"), "export {};\n");
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${MODEL_TS("crm:lead", ["name"])}${code}` });
      if (message === undefined) {
        await build({ dir: root });
      } else {
        await assert.rejects(() => build({ dir: root }), message, name);
      }
    }
    assert.equal(existsSync(join(dir, "escaped")), false, "no definition ran a command");
  });
});

test("the permission model alone confines the sandbox, without the in-process guards", async () => {
  const { spawn } = await import("node:child_process");
  const { sandboxFlags } = await import("../src/sandbox.ts");
  await withScratch(async (dir) => {
    // Run a probe directly under the sandbox flags: no import hook, no replaced globals.
    writeFileSync(
      join(dir, "probe.ts"),
      `const p = (globalThis as any).process;
const tries: Record<string, () => unknown> = {
  write: () => p.getBuiltinModule("node:fs").writeFileSync(${JSON.stringify(join(dir, "written"))}, "x"),
  readOutside: () => p.getBuiltinModule("node:fs").readFileSync("/etc/hostname"),
  childProcess: () => p.getBuiltinModule("node:child_process").execFileSync("true"),
  worker: () => new (p.getBuiltinModule("node:worker_threads").Worker)("1", { eval: true }),
  binding: () => p.binding("fs"),
  dns: () => p.getBuiltinModule("node:dns").promises.lookup("localhost"),
  connect: () => new Promise((resolve, reject) => {
    const socket = p.getBuiltinModule("node:net").connect(9, "127.0.0.1");
    socket.on("error", reject);
    socket.on("connect", resolve);
  }),
};
const out: Record<string, string> = {};
for (const [name, fn] of Object.entries(tries)) {
  try { await fn(); out[name] = "allowed"; } catch (e) { out[name] = (e as { code?: string }).code ?? String(e); }
}
p.stdout.write(JSON.stringify(out));
`,
    );
    const child = spawn(process.execPath, [...sandboxFlags(dir), join(dir, "probe.ts")], { cwd: dir, env: {}, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
    });
    child.stdin.end("");
    await new Promise<void>((resolve) => child.on("close", () => resolve()));
    assert.deepEqual(JSON.parse(out), {
      write: "ERR_ACCESS_DENIED",
      readOutside: "ERR_ACCESS_DENIED",
      childProcess: "ERR_ACCESS_DENIED",
      worker: "ERR_ACCESS_DENIED",
      binding: "ERR_ACCESS_DENIED",
      dns: "ERR_ACCESS_DENIED",
      connect: "ERR_ACCESS_DENIED",
    });
  });
});
