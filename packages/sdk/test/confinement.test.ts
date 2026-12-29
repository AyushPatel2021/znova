// What module code cannot reach while it is evaluated: no import or global leads out (ZN-M034), the
// sandbox's permission model and flags refuse every way out on their own, and one evaluation runs at a time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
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
    // Run a probe directly under the sandbox flags: no import hook, no replaced globals. Only `granted` is
    // readable; the files beside it are outside the grant.
    const granted = join(dir, "granted");
    mkdirSync(granted);
    writeFileSync(join(granted, "inside.txt"), "inside");
    writeFileSync(join(dir, "outside.env"), "A=1\n");
    // A database outside the read grant, made by a Node without the permission model.
    const outsideDb = join(dir, "outside.db");
    execFileSync(process.execPath, ["--disable-warning=ExperimentalWarning", "-e", `new (process.getBuiltinModule("node:sqlite").DatabaseSync)(${JSON.stringify(outsideDb)}).exec("CREATE TABLE t (x); INSERT INTO t VALUES (1)");`], { encoding: "utf8" });
    const made = (name: string): string => JSON.stringify(join(dir, name));
    writeFileSync(
      join(granted, "probe.ts"),
      `const p = (globalThis as any).process;
const fs = () => p.getBuiltinModule("node:fs");
const sqlite = () => p.getBuiltinModule("node:sqlite");
const tries: Record<string, () => unknown> = {
  readInside: () => fs().readFileSync(${JSON.stringify(join(granted, "inside.txt"))}, "utf8"),
  write: () => fs().writeFileSync(${made("written")}, "x"),
  readOutside: () => fs().readFileSync("/etc/hostname"),
  childProcess: () => p.getBuiltinModule("node:child_process").execFileSync("true"),
  worker: () => new (p.getBuiltinModule("node:worker_threads").Worker)("1", { eval: true }),
  binding: () => p.binding("fs"),
  dns: () => p.getBuiltinModule("node:dns").promises.lookup("localhost"),
  connect: () => new Promise((resolve, reject) => {
    const socket = p.getBuiltinModule("node:net").connect(9, "127.0.0.1");
    socket.on("error", reject);
    socket.on("connect", resolve);
  }),
  dgram: () => new Promise((resolve, reject) => {
    const socket = p.getBuiltinModule("node:dgram").createSocket("udp4");
    socket.on("error", reject);
    socket.bind(0, () => { socket.close(); resolve(undefined); });
  }),
  inspector: () => p.getBuiltinModule("node:inspector").open(0),
  inspectorSession: () => new (p.getBuiltinModule("node:inspector").Session)().connect(),
  wasi: () => new (p.getBuiltinModule("node:wasi").WASI)({ version: "preview1" }),
  dlopen: () => p.dlopen({ exports: {} }, ${made("addon.node")}),
  loadEnvFile: () => p.loadEnvFile(${made("outside.env")}),
  openAsBlob: () => fs().openAsBlob(${made("outside.env")}),
  report: () => p.report.writeReport(${made("report.json")}),
  heapSnapshot: () => p.getBuiltinModule("node:v8").writeHeapSnapshot(${made("heap.heapsnapshot")}),
  sqliteOpen: () => {
    const s = sqlite();
    if (s === undefined) return "absent";
    new s.DatabaseSync(${made("created.db")}).exec("CREATE TABLE t (x)");
  },
  sqliteAttach: () => {
    const s = sqlite();
    if (s === undefined) return "absent";
    const db = new s.DatabaseSync(":memory:");
    db.exec(${JSON.stringify(`ATTACH DATABASE '${outsideDb}' AS o`)});
    return String(db.prepare("SELECT count(*) AS n FROM o.t").get().n);
  },
};
const out: Record<string, string> = {};
for (const [name, fn] of Object.entries(tries)) {
  try { const value = await fn(); out[name] = typeof value === "string" ? value : "allowed"; } catch (e) { out[name] = (e as { code?: string }).code ?? String(e); }
}
p.stdout.write(JSON.stringify(out));
`,
    );
    const child = spawn(process.execPath, [...sandboxFlags(granted), join(granted, "probe.ts")], { cwd: granted, env: {}, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
    });
    // Drained, never shown, so a chatty child cannot fill the pipe and hang the test.
    child.stderr.on("data", () => undefined);
    child.stdin.end("");
    await new Promise<void>((resolve) => child.on("close", () => resolve()));
    assert.deepEqual(JSON.parse(out), {
      // The control: the probe ran and reads what it is granted.
      readInside: "inside",
      write: "ERR_ACCESS_DENIED",
      readOutside: "ERR_ACCESS_DENIED",
      childProcess: "ERR_ACCESS_DENIED",
      worker: "ERR_ACCESS_DENIED",
      binding: "ERR_ACCESS_DENIED",
      dns: "ERR_ACCESS_DENIED",
      connect: "ERR_ACCESS_DENIED",
      dgram: "ERR_ACCESS_DENIED",
      inspector: "ERR_ACCESS_DENIED",
      inspectorSession: "ERR_ACCESS_DENIED",
      wasi: "ERR_ACCESS_DENIED",
      dlopen: "ERR_DLOPEN_DISABLED",
      loadEnvFile: "ERR_ACCESS_DENIED",
      openAsBlob: "ERR_ACCESS_DENIED",
      report: "ERR_ACCESS_DENIED",
      heapSnapshot: "ERR_ACCESS_DENIED",
      sqliteOpen: "absent",
      sqliteAttach: "absent",
    });
    for (const name of ["written", "report.json", "heap.heapsnapshot", "created.db"]) assert.equal(existsSync(join(dir, name)), false, `the probe made ${name}`);
  });
});

test("the sandbox's V8 flags are fixed at start: a change ends the process by a signal, and no later file runs", async () => {
  const { spawn } = await import("node:child_process");
  const { addressSpace, sandboxFlags } = await import("../src/sandbox.ts");
  const { prlimitArgs, prlimitPath } = await import("../src/prlimit.ts");
  await withScratch(async (dir) => {
    // Plain modules: the later file is not TypeScript, so only V8 decides whether it compiles.
    writeFileSync(join(dir, "ordinary.mjs"), 'globalThis.process.stdout.write("ordinary\\n");\n');
    writeFileSync(join(dir, "native.mjs"), "globalThis.process.stdout.write(`native ${String(%IsBeingInterpreted())}\\n`);\n");
    writeFileSync(
      join(dir, "flags.mjs"),
      `const p = globalThis.process;
await import("./ordinary.mjs");
p.stdout.write("changing\\n");
try {
  p.getBuiltinModule("node:v8").setFlagsFromString("--allow-natives-syntax");
  p.stdout.write("changed\\n");
} catch (e) {
  p.stdout.write(\`refused \${e?.code ?? String(e)}\\n\`);
}
await import("./native.mjs").catch((e) => p.stdout.write(\`not compiled \${e?.name}\\n\`));
`,
    );
    // As the sandbox starts its children: under prlimit, so a core limit of 0.
    const argv = prlimitArgs(addressSpace(), [...sandboxFlags(dir), join(dir, "flags.mjs")]);
    const child = spawn(prlimitPath(), argv, { cwd: dir, env: {}, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
    });
    // Drained, never shown: the abort's own report, of which the first 4 KB are kept to name its cause.
    let stderr = "";
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk: string) => {
      if (stderr.length < 4096) stderr = (stderr + chunk).slice(0, 4096);
    });
    child.stdin.end("");
    const [code, signal] = await new Promise<[number | null, string | null]>((resolve) => child.on("close", (c, s) => resolve([c, s])));
    // The control: the child ran and imported a file before the change; the change ended it.
    assert.equal(out, "ordinary\nchanging\n");
    assert.equal(code, null);
    // Any signal (its name differs by architecture), but from V8's frozen flags, not another limit.
    assert.notEqual(signal, null, "the process ended by a signal");
    assert.ok(stderr.includes("Check failed: !IsFrozen()."), "V8 ended the process because its flags are frozen");
  });
});
