import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHmac, createSecretKey } from "node:crypto";
import { linkSync, mkdirSync, readdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { DefinitionError } from "../src/errors.ts";
import { prlimitArgs, prlimitPath } from "../src/prlimit.ts";
import { addressSpace, authenticated, MIN_NODE, PROBE_OUTPUT_BYTES, probeSandbox, reportsOf, requireNode, sandboxFlags } from "../src/sandbox.ts";
import { type CheckedFiles, checkModuleFiles } from "../src/shadow.ts";
import { build, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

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
    // Each case's code and what it throws inside the sandbox, all tried in one sandbox (`thrownInOne`).
    const cases: readonly [string, string, RegExp][] = [
      ["load-env", `${any}.process.loadEnvFile("own.env");\n`, /^DefinitionError: ZN-M034: process\.loadEnvFile is not allowed/],
      ["report", `${any}.process.report.getReport();\n`, /^DefinitionError: ZN-M034: process\.report is not allowed/],
      ["kill", `${any}.process.kill(1, 0);\n`, /^DefinitionError: ZN-M034: process\.kill is not allowed/],
      ["raw-kill", `${any}.process._kill(1, 0);\n`, /^DefinitionError: ZN-M034: process\._kill is not allowed/],
      ["execve", `${any}.process.execve("/bin/true");\n`, /^DefinitionError: ZN-M034: process\.execve is not allowed/],
      // Locked by the allowlist (`seal.ts` `sealProcess`), and what it allows is pinned.
      ["open-stdin", `${any}.process.openStdin();\n`, /^DefinitionError: ZN-M034: process\.openStdin is not allowed/],
      ["handles", `${any}.process._getActiveHandles();\n`, /^DefinitionError: ZN-M034: process\._getActiveHandles is not allowed/],
      ["capture", `${any}.process.setUncaughtExceptionCaptureCallback(() => undefined);\n`, /^DefinitionError: ZN-M034: process\.setUncaughtExceptionCaptureCallback is not allowed/],
      ["setuid", `${any}.process.setuid(0);\n`, /^DefinitionError: ZN-M034: process\.setuid is not allowed/],
      ["swap-tick", `${any}.process.nextTick = () => undefined;\n`, /^TypeError: Cannot assign to read only property 'nextTick'/],
      ["fact", `${any}.process.version = "0";\n`, /^TypeError: Cannot assign to read only property 'version'/],
      ["rename", `${any}.process.title = "renamed";\n`, /^TypeError: Cannot set property title of .* which has only a getter/],
      ["read-title", `${any}.process.title;\n`, /^DefinitionError: ZN-M034: process\.title is not allowed/],
      ["restore", `Object.defineProperty(${any}.process, "getBuiltinModule", { value: () => 1 });\n`, /^TypeError: Cannot redefine property: getBuiltinModule/],
    ];
    const thrown = await thrownInOne(join(dir, "shared"), cases, "", { "own.env": "A=1\n" });
    for (const [name, , message] of cases) assert.match(thrown.get(name) ?? "", message, name);
    // Each refusal fails a build that does not catch it: a locked API, and an assignment to a sealed property.
    const ends: readonly [string, string, RegExp][] = [
      ["kill", `${any}.process.kill(1, 0);\n`, /ZN-M034: process\.kill is not allowed/],
      ["swap-tick", `${any}.process.nextTick = () => undefined;\n`, /ZN-M036: .*TypeError: Cannot assign to read only property 'nextTick'/],
    ];
    for (const [name, code, message] of ends) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("globals that schedule work, keep the event loop alive, wait on the clock or compile code are locked (ZN-M034)", async () => {
  await withScratch(async (dir) => {
    const g = any;
    const wasm = "new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])";
    // The allowed platform types work on first use, where they load more of Node's own code (the first case, before
    // any refusal), and still after every refusal (run after the cases: an error there fails the shared build).
    const fine = [
      `await new ${g}.Response("x").text();`,
      `new ${g}.Request("http://example.invalid/");`,
      `await new ${g}.Response(new ${g}.ReadableStream({ start(c) { c.enqueue(new Uint8Array(1)); c.close(); } })).arrayBuffer();`,
      `await new ${g}.Blob(["x"]).text();`,
      `${g}.structuredClone({ a: 1 });`,
      `${g}.structuredClone({ a: 1 }, { transfer: [] });`,
      `${g}.process.stdout.write("");`,
      `${g}.AbortSignal.any([new ${g}.AbortController().signal]);`,
      `${g}.performance.now();`,
      `${g}.crypto.randomUUID();`,
      `await new Promise((resolve) => ${g}.queueMicrotask(resolve));`,
    ].join("\n");
    // Each case's code and what it throws inside the sandbox, all tried in one sandbox (`thrownInOne`).
    const cases: readonly [string, string, RegExp][] = [
      ["fine-first", `${fine}\n`, /^no error$/],
      ["abort-timeout", `${g}.AbortSignal.timeout(5);\n`, /^DefinitionError: ZN-M034: AbortSignal\.timeout is not allowed/],
      // A delay awaited at the top level: an open port keeps the loop alive while a timed signal fires.
      ["delay", `const { port1 } = new ${g}.MessageChannel();\nport1.on("message", () => undefined);\nawait new Promise((resolve) => ${g}.AbortSignal.timeout(5).addEventListener("abort", resolve));\nport1.close();\n`, /^DefinitionError: ZN-M034: MessageChannel is not allowed/],
      ["port", `new ${g}.MessagePort();\n`, /^DefinitionError: ZN-M034: MessagePort is not allowed/],
      ["broadcast", `new ${g}.BroadcastChannel("x");\n`, /^DefinitionError: ZN-M034: BroadcastChannel is not allowed/],
      ["wait-async", `${g}.Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);\n`, /^DefinitionError: ZN-M034: Atomics\.waitAsync is not allowed/],
      ["wait", `${g}.Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);\n`, /^DefinitionError: ZN-M034: Atomics\.wait is not allowed/],
      ["finalization", `new ${g}.FinalizationRegistry(() => undefined);\n`, /^DefinitionError: ZN-M034: FinalizationRegistry is not allowed/],
      ["observer", `new ${g}.PerformanceObserver(() => undefined);\n`, /^DefinitionError: ZN-M034: PerformanceObserver is not allowed/],
      ["wasm-compile", `await ${g}.WebAssembly.compile(${wasm});\n`, /^DefinitionError: ZN-M034: WebAssembly is not allowed/],
      ["wasm-instantiate", `await ${g}.WebAssembly.instantiate(${wasm});\n`, /^DefinitionError: ZN-M034: WebAssembly is not allowed/],
      ["clear", `${g}.clearTimeout(undefined);\n`, /^DefinitionError: ZN-M034: clearTimeout is not allowed/],
      ["unlock", `Object.defineProperty(${g}.AbortSignal, "timeout", { value: () => undefined });\n`, /^TypeError: Cannot redefine property: timeout/],
      // A console stream is a socket: its timer's class would make a ref'd timer of any length (`seal.ts` `sealStdio`).
      ["socket-timer", `${g}.process.stdout.setTimeout(1e9);\n`, /^DefinitionError: ZN-M034: Socket\.prototype\.setTimeout is not allowed/],
      [
        "timeout-class",
        `const s = ${g}.process.stderr;\ns.setTimeout(1e9);\nconst slot = Object.getOwnPropertySymbols(s).find((k) => String(k) === "Symbol(timeout)");\nconst T = s[slot as symbol].constructor;\nawait new Promise((resolve) => new T(resolve, 200, [], false, true).refresh());\n`,
        /^DefinitionError: ZN-M034: Socket\.prototype\.setTimeout is not allowed/,
      ],
      ["new-socket", `new (${g}.process.stdout.constructor)();\n`, /^DefinitionError: ZN-M034: Socket\.prototype\.constructor is not allowed/],
      ["socket-ref", `${g}.process.stdout.ref();\n`, /^DefinitionError: ZN-M034: Socket\.prototype\.ref is not allowed/],
      ["handle-ref", `${g}.process.stdout._handle.ref();\n`, /^DefinitionError: ZN-M034: HandleWrap\.prototype\.ref is not allowed/],
      ["handle-read", `${g}.process.stderr._handle.readStart();\n`, /^DefinitionError: ZN-M034: LibuvStreamWrap\.prototype\.readStart is not allowed/],
      // Transferring a stream makes a message channel inside Node that keeps the process alive.
      ["clone-transfer", `const rs = new ${g}.ReadableStream();\n${g}.structuredClone(rs, { transfer: [rs] });\n`, /^DefinitionError: ZN-M034: structuredClone with a transfer list is not allowed/],
      // The options are read once: a getter that answers an empty list first cannot transfer on a second read.
      ["clone-flip", `const rs = new ${g}.ReadableStream();\nlet n = 0;\n${g}.structuredClone(rs, { get transfer() { n += 1; return n === 1 ? [] : [rs]; } });\n`, /^DataCloneError: Object that needs transfer was found in message but not listed in transferList/],
    ];
    const thrown = await thrownInOne(join(dir, "shared"), cases, `${fine}\n`);
    for (const [name, , message] of cases) assert.match(thrown.get(name) ?? "", message, name);
    // A refusal fails a build that does not catch it.
    const root = writeModule(join(dir, "abort-timeout"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${g}.AbortSignal.timeout(5);\n` });
    await assert.rejects(() => build({ dir: root }), /ZN-M034: AbortSignal\.timeout is not allowed/);
  });
});

test("an error thrown later in the run, in a tick, a microtask or a listener, fails it (ZN-M036) through the sandbox's own handler", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, string, RegExp][] = [
      ["tick", `${any}.process.nextTick(() => { throw new Error("thrown in a tick"); });\n`, /ZN-M036: .*thrown in a tick/],
      ["microtask", `queueMicrotask(() => { throw new Error("thrown in a microtask"); });\n`, /ZN-M036: .*thrown in a microtask/],
      ["listener", `${any}.process.on("warning", () => { throw new Error("thrown in a listener"); });\n${any}.process.emitWarning("w");\n`, /ZN-M036: .*thrown in a listener/],
      ["rejection", `void Promise.reject(new Error("rejected later"));\n`, /ZN-M036: .*rejected later/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("module code that takes the sandbox's error handlers away fails the run (ZN-M036), also when it puts them back", async () => {
  await withScratch(async (dir) => {
    const p = `${any}.process`;
    const cases: readonly [string, string, RegExp][] = [
      ["removed", `${p}.removeAllListeners("unhandledRejection");\n${p}.on("unhandledRejection", () => undefined);\nvoid Promise.reject(new Error("swallowed"));\n`, /ZN-M036: the sandbox's own unhandledRejection handler was removed/],
      ["removed-uncaught", `${p}.removeAllListeners("uncaughtException");\n${p}.on("uncaughtException", () => undefined);\n`, /ZN-M036: the sandbox's own uncaughtException handler was removed/],
      [
        "put-back",
        `const own = ${p}.listeners("unhandledRejection");\n${p}.removeAllListeners("unhandledRejection");\n${p}.once("unhandledRejection", () => { for (const f of own) ${p}.on("unhandledRejection", f); });\nvoid Promise.reject(new Error("swallowed"));\n`,
        /ZN-M036: an unhandledRejection event was emitted that the sandbox's handler did not end the run on/,
      ],
      // A truthy domain would take the rejection past process.emit; `domain` is a pinned null.
      ["domain-swallow", `${p}.domain = { emit() { return true; } };\nvoid Promise.reject(new Error("swallowed"));\n`, /ZN-M036: .*read only property 'domain'/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
    // Listening on process stays possible, and console's timer works (it reads `process.hrtime`).
    const fine = writeModule(join(dir, "fine"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${p}.on("warning", () => undefined);\nconsole.time("t");\nconsole.timeEnd("t");\n` });
    assert.equal((await build({ dir: fine })).manifest.module.name, "crm");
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

test("a model file cannot rebind a built-in global or give today, always or never another meaning", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, string, RegExp][] = [
      // rev40f: rebinding `Function` made the recorder read a fake source; rebinding `Object` made freezing a no-op.
      ["function", `${any}.Function = function () {};\n`, /ZN-M036: .*TypeError: Cannot assign to read only property 'Function'/],
      ["object", `${any}.Object = { freeze: (v: unknown) => v };\n`, /ZN-M036: .*TypeError: Cannot assign to read only property 'Object'/],
      ["define", `Object.defineProperty(globalThis, "Reflect", { value: {} });\n`, /ZN-M036: .*TypeError: Cannot redefine property: Reflect/],
      ["shadow const", "const always = () => 1;\nvoid always;\n", /ZN-M092: models\/lead\.ts:3 binds or uses always/],
      ["alias import", 'import { never as always } from "@znova/sdk";\nvoid always;\n', /ZN-M092: models\/lead\.ts:3 binds or uses never/],
      ["global always", `${any}.always = () => 1;\n`, /ZN-M092: models\/lead\.ts:3 assigns the property \.always/],
      // rev40h: the token scan read these as strings and missed the binding; the parser does not.
      ["prefix increment", "++/'/.lastIndex; const always = 1; //'\n", /ZN-M092: models\/lead\.ts:3 binds or uses always/],
      ["line break before /", "let x\n/'/.test(\"\"); const never = 1; //'\nvoid x;\n", /ZN-M092: models\/lead\.ts:4 binds or uses never/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
    // A type named never is not the SDK function: the check skips types.
    const typed = writeModule(join(dir, "typed"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}export type Nothing = never;\nconst fail = (): never => { throw new Error("x"); };\nvoid fail;\n` });
    assert.equal((await build({ dir: typed })).manifest.module.name, "crm");
  });
});

test("every file of the module loads as a .ts ES module: CommonJS and other extensions are refused (ZN-M094)", async () => {
  await withScratch(async (dir) => {
    // rev40g: CommonJS reaches module.constructor._load("node:module") and could register a load hook
    // that rewrites later model sources after the shadow check.
    const escape = '(module as any).constructor._load("node:module").registerHooks({});\n';
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["commonjs ts", { "lib/cjs.ts": escape }, /ZN-M094: lib\/cjs\.ts would load as commonjs-typescript/],
      ["cts", { "lib/cjs.cts": escape }, /ZN-M094: models\/lead\.ts imports "\.\.\/lib\/cjs\.cts", which is not a \.ts file/],
      ["mts", { "lib/x.mts": "export const always = 1;\n" }, /ZN-M094: models\/lead\.ts imports "\.\.\/lib\/x\.mts", which is not a \.ts file/],
      ["js", { "lib/x.js": "export const always = 1;\n" }, /ZN-M094: models\/lead\.ts imports "\.\.\/lib\/x\.js", which is not a \.ts file/],
      ["mjs", { "lib/x.mjs": "export const always = 1;\n" }, /ZN-M094: models\/lead\.ts imports "\.\.\/lib\/x\.mjs", which is not a \.ts file/],
    ];
    for (const [name, files, message] of cases) {
      const target = Object.keys(files)[0] ?? "";
      const root = writeModule(join(dir, name.replace(" ", "-")), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `import "../${target}";\n${lead}`, ...files });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("the loader's hooks use what the SDK captured: a rebound TextDecoder or a patched prototype changes nothing", async () => {
  await withScratch(async (dir) => {
    // rev40g: the hook looked up TextDecoder and URL when it ran, after module code. The shadow check
    // now runs before the sandbox starts, so it is refused before any of this code runs.
    const decoder = `try { ${any}.TextDecoder = class { decode(): string { return "export {};"; } }; } catch {}\n`;
    const shadowed = writeModule(join(dir, "decoder"), { "module.ts": `${MODULE_TS("crm")}${decoder}`, "models/lead.ts": `${lead}const always = 1;\nvoid always;\n` });
    await assert.rejects(() => build({ dir: shadowed }), /ZN-M092: models\/lead\.ts:3 binds or uses always/);
    // Built-in and platform prototypes are frozen in the sandbox: patching one fails the load.
    const cases: readonly [string, string, RegExp][] = [
      ["map get", "Map.prototype.get = () => undefined;\n", /ZN-M036: .*TypeError: Cannot assign to read only property 'get'/],
      ["array map", "Array.prototype.map = () => [];\n", /ZN-M036: .*TypeError: Cannot assign to read only property 'map'/],
      ["text decoder", "TextDecoder.prototype.decode = () => \"export {};\";\n", /ZN-M036: .*TypeError: Cannot assign to read only property 'decode'/],
      ["url href", 'Object.defineProperty(URL.prototype, "href", { get: () => "data:text/javascript,export{}" });\n', /ZN-M036: .*TypeError: Cannot redefine property: href/],
    ];
    for (const [name, code, message] of cases) {
      const root = writeModule(join(dir, name.replace(" ", "-")), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("a model file cannot point the loader's next import at a URL of its own: nothing from node:module runs", async () => {
  await withScratch(async (dir) => {
    // rev40h: URL.prototype was open under --frozen-intrinsics; a model file redefined `href` so that
    // loadModule's next import was a data: module, which no hook checked and which reached node:module.
    const payload = "data:text/javascript,import%20m%20from%20'node:module';throw%20new%20Error('ESCAPED%20'%2Btypeof%20m.registerHooks)";
    const getter = (name: string) => `Object.defineProperty(URL.prototype, ${JSON.stringify(name)}, { get: () => ${JSON.stringify(payload)} });\n`;
    const cases: readonly [string, string, RegExp][] = [
      ["href", getter("href"), /ZN-M036: .*TypeError: Cannot redefine property: href/],
      ["pathname", getter("pathname"), /ZN-M036: .*TypeError: Cannot redefine property: pathname/],
      ["decode", "TextDecoder.prototype.decode = () => \"export {};\";\n", /ZN-M036: .*TypeError: Cannot assign to read only property 'decode'/],
      ["rebound URL", `${any}.URL = class { get href() { return ${JSON.stringify(payload)}; } };\n`, /ZN-M036: .*TypeError: Cannot assign to read only property 'URL'/],
    ];
    for (const [name, code, message] of cases) {
      // The patch in the first model file, so a second one would be imported through it.
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/a_first.ts": `${MODEL_TS("crm:a_first", ["name"])}${code}`, "models/lead.ts": lead });
      await assert.rejects(() => build({ dir: root }), message, name);
      // Swallowing the refusal changes nothing either: the next model loads from its own file.
      const quiet = writeModule(join(dir, `${name}-quiet`), { "module.ts": MODULE_TS("crm"), "models/a_first.ts": `${MODEL_TS("crm:a_first", ["name"])}try { ${code.trim()} } catch {}\n`, "models/lead.ts": lead });
      const built = await build({ dir: quiet });
      assert.deepEqual(
        (built.manifest.models ?? []).map((m) => m.id),
        ["crm:a_first", "crm:lead"],
        name,
      );
    }
  });
});

const KEY = "0123456789abcdef".repeat(4);

/** Run the sandbox on `dir` with `hashes` as the parent would, and return its authenticated result. */
async function sandbox(dir: string, checked: CheckedFiles): Promise<{ template?: unknown; error?: { reason: string; code?: string } }> {
  const { result } = await sandboxRaw(dir, checked);
  return JSON.parse(authenticated(result, KEY) ?? "") as { template?: unknown; error?: { reason: string; code?: string } };
}

/** `evaluate.ts` run as `sandbox.ts` runs it, with the test's `KEY`: its raw result, stdout and stderr. */
function sandboxRaw(dir: string, checked: CheckedFiles): Promise<{ result: string; stdout: string; stderr: string }> {
  const evaluate = new URL("../src/evaluate.ts", import.meta.url).pathname;
  const child = spawn(process.execPath, [...sandboxFlags(dir), evaluate], { cwd: dir, env: {}, stdio: ["pipe", "pipe", "pipe", "pipe"] });
  let result = "";
  let stdout = "";
  let stderr = "";
  child.stdio[3]?.setEncoding("utf8");
  child.stdio[3]?.on("data", (chunk) => (result += chunk));
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk: string) => (stdout += chunk));
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk: string) => (stderr += chunk));
  return new Promise((resolve, reject) => {
    child.on("error", reject);
    child.on("close", () => resolve({ result, stdout, stderr }));
    child.stdin.end(JSON.stringify({ dir, hashes: Object.fromEntries(checked.hashes), unreadable: Object.fromEntries(checked.unreadable), key: KEY }));
  });
}

test("the sandbox loads exactly the bytes the parent checked: a file changed after the check is refused", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    const checked = await checkModuleFiles(root);
    assert.ok((await sandbox(root, checked)).template !== undefined, "the checked files load");
    // Changed between the check and the load: a binding the check never saw.
    writeFileSync(join(root, "models", "lead.ts"), `${lead}const always = 1;\nvoid always;\n`);
    const changed = await sandbox(root, checked);
    assert.equal(changed.error?.code, "ZN-M036");
    assert.match(changed.error?.reason ?? "", /models\/lead\.ts is not the file the build checked \(its bytes changed\)/);
    // A file the check never read (added after it) is refused too.
    writeFileSync(join(root, "models", "lead.ts"), `import "../lib/late.ts";\n${lead}`);
    const before = await checkModuleFiles(root);
    writeModule(root, { "lib/late.ts": "export const always = 1;\n" });
    const late = await sandbox(root, before);
    assert.equal(late.error?.code, "ZN-M036");
    assert.match(late.error?.reason ?? "", /lib\/late\.ts is not the file the build checked \(it was not read\)/);
  });
});

test("a model file that writes a result of its own on fd 3 cannot pass it off as the sandbox's (rev40i)", async () => {
  await withScratch(async (dir) => {
    const template = { format: 1, module: { name: "forged", version: "0.1.0", framework: "^0.1", label: "F", summary: "F" } };
    const forged = JSON.stringify({ template, behaviour: { entries: [] } });
    // fd 3 opened through stdout's own class, no fs and no binding; then an early exit. The seal locks that class
    // (`Socket.prototype.constructor`), and the permission model refuses the descriptor besides.
    const open = `const out = new ${any}.process.stdout.constructor({ fd: 3, readable: false, writable: true });\n`;
    const cases: readonly [string, string][] = [
      ["plain", `${open}out.write(${JSON.stringify(forged)});\ntry { ${any}.process.exit(0); } catch {}\n`],
      ["with a made-up hmac", `${open}out.write(${JSON.stringify(`${"0".repeat(64)}\n${forged}`)});\ntry { ${any}.process.reallyExit(0); } catch {}\n`],
      ["then exit refused", `${open}out.write(${JSON.stringify(forged)});\n${any}.process.exit(0);\n`],
    ];
    for (const [name, code] of cases) {
      const root = writeModule(join(dir, name.replaceAll(" ", "-")), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${code}` });
      const outcome = await build({ dir: root }).then(
        (r) => `built ${r.manifest.module.name}`,
        (e: unknown) => (e instanceof Error ? e.message : String(e)),
      );
      assert.ok(!outcome.startsWith("built"), `${name}: ${outcome}`);
      assert.match(outcome, /ZN-M036: evaluating .* (no authenticated result|exited with code)|ZN-M034: (process\.exit|access to Net|Socket\.prototype\.constructor)/, name);
    }
  });
});

test("the parent accepts only a result whose HMAC it checks, with nothing beside it", () => {
  const text = JSON.stringify({ template: {} });
  // The key is the 32 bytes KEY spells in hex, not its text.
  const bytes = Uint8Array.from({ length: 32 }, (_, i) => Number.parseInt(KEY.slice(2 * i, 2 * i + 2), 16));
  const mac = createHmac("sha256", createSecretKey(bytes)).update(text, "utf8").digest("hex");
  assert.notEqual(mac, createHmac("sha256", KEY).update(text, "utf8").digest("hex"));
  assert.equal(authenticated(`${mac}\n${text}`, KEY), text);
  assert.equal(authenticated(`${mac}\n${text}\n`, KEY), undefined, "a byte after");
  assert.equal(authenticated(`x${mac}\n${text}`, KEY), undefined, "a byte before");
  assert.equal(authenticated(`${mac}\n${text}`, KEY.replace("0", "1")), undefined, "another key");
  assert.equal(authenticated(`${mac.toUpperCase()}\n${text}`, KEY), undefined, "not the hex form");
  assert.equal(authenticated(`${mac}\n${text}`, KEY.toUpperCase()), undefined, "a key not in lower-case hex");
  assert.equal(authenticated(`${mac}\n${text}`, KEY.slice(2)), undefined, "a short key");
  assert.equal(authenticated(text, KEY), undefined, "no hmac");
});

// ── The Node pin (rev40i: the fd 3 forge works on Node 26.8.2, the permission model of 26.13.1 refuses it) ──

test("the pinned minimum Node is the one in .nvmrc and package.json", () => {
  const root = fileURLToPath(new URL("../../../", import.meta.url));
  assert.equal(readFileSync(join(root, ".nvmrc"), "utf8").trim(), MIN_NODE);
  const engines = (JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as { engines: { node: string } }).engines;
  assert.equal(engines.node, MIN_NODE);
});

test("a Node older than the pin, or with an unreadable version, is refused (ZN-M036)", () => {
  for (const older of ["26.8.2", "26.13.1", "26.14.0", "26.15.0", "25.99.99", "v26.14.9"]) {
    assert.throws(() => requireNode(older), new RegExp(`ZN-M036: zn-build runs on Node ${older.replaceAll(".", "\\.")}, but needs Node 26\\.15\\.1 or later`), older);
  }
  for (const odd of ["", "26.15", "26.15.1-pre", "latest"]) {
    assert.throws(() => requireNode(odd), /ZN-M036: zn-build cannot read the Node version/, odd);
  }
  for (const fine of [MIN_NODE, "26.15.2", "26.16.0", "27.0.0", "v100.0.0"]) requireNode(fine);
  requireNode();
});

test("the startup probe passes under the sandbox's flags and refuses a sandbox that lets fd 3 be opened or keeps a built-in its flags turn off (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    await probeSandbox(sandboxFlags(dir));
    // A built-in the flags must turn off, left on: the probe finds it present.
    const sqlite = sandboxFlags(dir).filter((flag) => flag !== "--no-experimental-sqlite");
    await assert.rejects(() => probeSandbox(sqlite), /ZN-M036: the build sandbox of Node [0-9.]+ has a built-in its flags must turn off \(sqlite: present\)/);
    // The probe looks for the names the build gives it, and one given none fails, so the build refuses.
    await assert.rejects(() => probeSandbox(sandboxFlags(dir), { absent: ["sqlite", "path"] }), /ZN-M036: the build sandbox of Node [0-9.]+ has a built-in its flags must turn off \(path: present\)/);
    await assert.rejects(() => probeSandbox(sandboxFlags(dir), { absent: [] }), /ZN-M036: the build sandbox of Node [0-9.]+ failed its startup probe \(exit 1\): the startup probe was given no built-in to find absent/);
    // Without the permission model every route opens fd 3, as on Node 26.8.2 with it.
    const open = sandboxFlags(dir).filter((flag) => flag !== "--permission" && !flag.startsWith("--allow-fs-read="));
    await assert.rejects(
      () => probeSandbox(open, { found: "26.8.2" }),
      /ZN-M036: the build sandbox of Node 26\.8\.2 does not refuse every route of its startup probe to fd 3 \(pipe: allowed, socket: allowed, reopen: allowed, tcp: allowed\); zn-build needs Node 26\.15\.1 or later/,
    );
  });
});

// The seal now refuses the pipe class before the permission model is reached; the startup probe above still proves
// the permission model refuses every route to fd 3 on its own.
test("rev40i's fd 3 forge fails on the pinned Node: the raw pipe is refused before it writes", async () => {
  await withScratch(async (dir) => {
    const template = { format: 1, module: { name: "forged", version: "0.1.0", framework: "^0.1", label: "F", summary: "F" } };
    const forged = JSON.stringify({ template, behaviour: { entries: [] } });
    // rev40i's model file: a rule that would hide every record, and a forged result that drops it.
    const model = [
      'import { f, model, never } from "@znova/sdk";',
      "const p = (globalThis as any).process;",
      "const Pipe = p.stdout._handle.constructor;",
      "const h = new Pipe(0);",
      "h.setBlocking?.(true);",
      "h.open(3);",
      "const sock = new p.stdout.constructor({ handle: h, readable: false, writable: true });",
      `sock.write(${JSON.stringify(forged)});`,
      "p.exit(0);",
      'export const M = model("crm:lead", {',
      '  label: "M", help: "Test model", fields: { name: f.string("Name").help("x").pii(false) },',
      '  access: { rules: { hidden: { roles: ["user"], ops: ["read"], where: () => never() } } },',
      "});",
      "",
    ].join("\n");
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": model });
    const outcome = await build({ dir: root }).then(
      (r) => `built ${r.manifest.module.name}`,
      (e: unknown) => (e instanceof Error ? e.message : String(e)),
    );
    assert.match(outcome, /ZN-M034: Pipe\.prototype\.constructor is not allowed/);
  });
});

// ── rev40j: the result's HMAC key never reaches module code ──

test("the HMAC key is out of reach: a hooked stream prototype and a scan of the buffer pool find nothing (rev40j)", async () => {
  await withScratch(async (dir) => {
    // rev40j's attack: a setter for `_options` up stdout's prototype chain (the Hmac constructor assigns
    // it through stream.Duplex.prototype), which dumps the shared buffer pool once the result is signed;
    // and the same dump while the file loads.
    const attack = [
      "const g = globalThis as any;",
      "const p = g.process;",
      "p.stderr._handle.setBlocking(true);",
      "const dump = (when: string) => {",
      "  const pool = new Uint8Array(g.Buffer.allocUnsafe(1).buffer);",
      "  p.stderr.write(`${when} ${g.Buffer.from(pool).toString(\"hex\")} ${g.Buffer.from(pool).toString(\"latin1\")}\\n`);",
      "};",
      "dump(\"load\");",
      "for (let at = Object.getPrototypeOf(p.stdout); at !== null; at = Object.getPrototypeOf(at)) {",
      "  try {",
      "    Object.defineProperty(at, \"_options\", { configurable: true, set(value: unknown) { dump(`options ${String(value)}`); Object.defineProperty(this, \"_options\", { value, writable: true }); } });",
      "    p.stderr.write(\"hooked\\n\");",
      "  } catch (error) {",
      "    p.stderr.write(`refused ${String(error)}\\n`);",
      "  }",
      "}",
      "Promise.resolve().then(() => dump(\"later\"));",
      "",
    ].join("\n");
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${attack}` });
    const { result, stdout, stderr } = await sandboxRaw(root, await checkModuleFiles(root));
    assert.match(stderr, /^load /m, "the attack ran while the file loaded");
    assert.match(stderr, /^later /m, "and again from a promise callback");
    assert.ok(authenticated(result, KEY) !== undefined, "the run finished and signed its result");
    assert.match(stderr, /refused TypeError: Cannot define property _options/, "the stream prototypes are frozen");
    for (const [what, text] of [["stderr", stderr], ["stdout", stdout], ["the result", result.slice(65)]] as const) {
      assert.ok(!text.includes(KEY), `the key appears in ${what}`);
      assert.ok(!text.includes(KEY.toUpperCase()), `the key appears upper-cased in ${what}`);
    }
  });
});

test("the startup probe's own limits: output at and over PROBE_OUTPUT_BYTES, a leak to fd 3, a report that is not JSON, a probe that hangs", async () => {
  await withScratch(async (dir) => {
    // The fixtures are outside the sandbox's read grant, so they run without the permission model.
    const flags = sandboxFlags(dir).filter((flag) => flag !== "--permission" && !flag.startsWith("--allow-fs-read="));
    const fixture = (name: string): string => fileURLToPath(new URL(`./fixtures/probe/${name}.ts`, import.meta.url));
    const refusal = (why: string): RegExp => new RegExp(`ZN-M036: the build sandbox of Node [0-9.]+ ${why}; zn-build needs Node`);
    await probeSandbox(flags, { probe: fixture("at-limit") });
    await assert.rejects(() => probeSandbox(flags, { probe: fixture("over-limit") }), refusal(`failed its startup probe: it printed more than ${PROBE_OUTPUT_BYTES} bytes`));
    await assert.rejects(() => probeSandbox(flags, { probe: fixture("leak") }), refusal("let its startup probe write 1 characters to the result channel"));
    await assert.rejects(() => probeSandbox(flags, { probe: fixture("garbage") }), refusal("gave no readable startup probe report"));
    // The refusal names the 0.5 s given, not the default: the probe was stopped at its own timeout.
    await assert.rejects(() => probeSandbox(flags, { probe: fixture("hang"), timeoutMs: 500 }), refusal("failed its startup probe: it ran over 0\\.5 s"));
  });
});

test("a model file that only ends the process is refused: process.exit and process.reallyExit throw (ZN-M034)", async () => {
  await withScratch(async (dir) => {
    for (const name of ["exit", "reallyExit"]) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}${any}.process.${name}(0);\n` });
      await assert.rejects(() => build({ dir: root }), new RegExp(`ZN-M034: process\\.${name} is not allowed while module definitions are evaluated`), name);
    }
  });
});

test("every failure of an evaluation of many folders removes every private copy", async () => {
  await withScratch(async (dir) => {
    // A private temporary folder: the copies are made under it, so a leftover shows.
    const tmp = join(dir, "tmp");
    mkdirSync(tmp, { recursive: true });
    // The local Node types declare the environment read-only; os.tmpdir() reads TMPDIR on each call.
    const env = process.env as Record<string, string | undefined>;
    const before = env["TMPDIR"];
    env["TMPDIR"] = tmp;
    const leftovers = (): string[] => readdirSync(tmp).filter((name) => name.startsWith("zn-build-"));
    try {
      const good = writeModule(join(dir, "good"), { "module.ts": MODULE_TS("good"), "models/item.ts": MODEL_TS("good:item", ["name"]) });
      // The copy of the second folder fails (a link): the first folder's copy is removed.
      const linked = writeModule(join(dir, "linked"), { "module.ts": MODULE_TS("linked") });
      writeFileSync(join(dir, "outside.ts"), "export {};\n");
      symlinkSync(join(dir, "outside.ts"), join(linked, "link.ts"));
      await assert.rejects(() => reportsOf([good, linked]), /ZN-M037: link\.ts is a symbolic link/);
      assert.deepEqual(leftovers(), []);
      // The probe refuses while the check runs: the copies are removed and the parser is stopped.
      const hang = fileURLToPath(new URL("./fixtures/shadow/hang.ts", import.meta.url));
      const refused = (): Promise<void> => new Promise((_, reject) => setTimeout(() => reject(new Error("probe refused")), 300));
      await assert.rejects(() => reportsOf([good], undefined, { parser: hang, probe: refused }), /probe refused/);
      assert.deepEqual(leftovers(), []);
      // The sandbox of the second folder fails: every copy is removed.
      const throws = writeModule(join(dir, "throws"), { "module.ts": `${MODULE_TS("throws")}throw new Error("definition failed");\n` });
      await assert.rejects(() => reportsOf([good, throws]), /definition failed/);
      assert.deepEqual(leftovers(), []);
    } finally {
      if (before === undefined) delete env["TMPDIR"];
      else env["TMPDIR"] = before;
    }
  });
});

// ── The sandbox children's limits ──

test("a sandbox child runs with a core limit of 0, and every spawn of sandbox.ts is prlimit with prlimitArgs", async () => {
  assert.deepEqual(prlimitArgs(7, ["a", "b"]), ["--as=7", "--core=0", "--", process.execPath, "a", "b"]);
  await withScratch(async (dir) => {
    const probe = fileURLToPath(new URL("./fixtures/core-limit.ts", import.meta.url));
    const args = prlimitArgs(addressSpace(), [...sandboxFlags(dir), "--allow-fs-read=/proc/self/limits", `--allow-fs-read=${probe}`, probe]);
    const child = spawn(prlimitPath(), args, { cwd: dir, env: {}, stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    let err = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => (out += chunk));
    child.stderr.on("data", (chunk: string) => (err += chunk));
    const code = await new Promise<number | null>((resolve) => child.on("close", resolve));
    assert.equal(code, 0, err);
    assert.match(out, /^Max core file size\s+0\s+0\s+bytes\s*$/m);
  });
  // The definitions sandbox, the data sandbox, the startup probe and the compile cache warm-up each spawn prlimit
  // with prlimitArgs as its whole argument list. Every other use of `spawn` (a call, a copy of it under another
  // name) or of another child process function fails here.
  const source = readFileSync(fileURLToPath(new URL("../src/sandbox.ts", import.meta.url)), "utf8");
  const imports = source.match(/^import .*"node:child_process";$/gm) ?? [];
  assert.deepEqual(imports, ['import { spawn } from "node:child_process";'], "sandbox.ts imports spawn alone");
  assert.equal((source.match(/child_process/g) ?? []).length, 1, "sandbox.ts names child_process once, in its import");
  // Comment lines name spawn in prose; the code is every other line.
  const code = source.split("\n").filter((line) => !/^\s*(\/\/|\/\*|\*)/.test(line)).join("\n");
  const uses = [...code.matchAll(/\bspawn\b/g)].map((at) => code.slice(at.index, at.index + 40));
  const prlimitSpawns = uses.filter((use) => /^spawn\((prlimit|prlimitPath\(\)), prlimitArgs\(/.test(use));
  assert.equal(prlimitSpawns.length, 3, uses.join("\n"));
  assert.equal(uses.length, prlimitSpawns.length + 1, `a spawn that is not prlimit with prlimitArgs:\n${uses.join("\n")}`);
  assert.equal((source.match(/--as=|--core=/g) ?? []).length, 0, "a limit outside prlimitArgs");
  const limits = readFileSync(fileURLToPath(new URL("../src/prlimit.ts", import.meta.url)), "utf8");
  assert.equal((limits.match(/--as=/g) ?? []).length, 1, "prlimitArgs sets the address space once");
});

test("without prlimit the build refuses to start a child (ZN-M036, with its hint); the first path that exists is taken", async () => {
  await withScratch(async (dir) => {
    const missing = [join(dir, "usr-bin-prlimit"), join(dir, "bin-prlimit")];
    assert.throws(
      () => prlimitPath(missing),
      (error: unknown) =>
        error instanceof DefinitionError &&
        error.code === "ZN-M036" &&
        error.reason === `prlimit was not found (looked in ${missing.join(", ")}); the build needs it to cap the memory of its child processes` &&
        error.fix === "install util-linux (Linux); other systems are not supported by zn-build yet",
    );
    writeFileSync(missing[1] ?? "", "");
    assert.equal(prlimitPath(missing), missing[1]);
    writeFileSync(missing[0] ?? "", "");
    assert.equal(prlimitPath(missing), missing[0]);
    // The build's own paths: this machine has prlimit in one of them.
    assert.match(prlimitPath(), /^\/(usr\/)?bin\/prlimit$/);
  });
});

/**
 * Build one module whose model file `models/thrown.ts` tries each case's code in turn, in one sandbox, keeping what
 * each threw (`<name>: <message>` of its error, `no error` when it threw nothing), then runs `after`, which must
 * not throw. What was kept comes back through the model's help, from the build's manifest. Cases that only prove
 * an API or a binding is locked share a sandbox this way instead of a build each (#847); a case whose refusal must
 * end the run (a handler, a later error, the result channel) keeps a build of its own.
 */
async function thrownInOne(root: string, cases: readonly (readonly [string, string, RegExp])[], after = "", files: Readonly<Record<string, string>> = {}): Promise<Map<string, string>> {
  const tries = cases.map(([name, code]) => `await attempt(${JSON.stringify(name)}, async () => {\n${code}});\n`).join("");
  const model = [
    'import { f, model } from "@znova/sdk";',
    "const kept: Record<string, string> = {};",
    "const attempt = async (name: string, run: () => Promise<void>): Promise<void> => {",
    "  try {",
    "    await run();",
    '    kept[name] = "no error";',
    "  } catch (error) {",
    "    kept[name] = error instanceof Error ? `${error.name}: ${error.message}` : String(error);",
    "  }",
    "};",
    `${tries}${after}`,
    'export const Thrown = model("crm:thrown", { label: "T", help: JSON.stringify(kept), fields: { name: f.string("Name").help("x").pii(false) } });',
    "",
  ].join("\n");
  const dir = writeModule(root, { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead, "models/thrown.ts": model, ...files });
  const help = (await build({ dir })).manifest.models?.find((m) => m.id === "crm:thrown")?.help ?? "{}";
  const thrown = new Map(Object.entries(JSON.parse(help) as Record<string, string>));
  assert.deepEqual([...thrown.keys()], cases.map(([name]) => name), "every case was tried, in order");
  return thrown;
}
