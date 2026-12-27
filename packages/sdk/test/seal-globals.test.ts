// The sandbox's globals seal (`seal.ts` `sealGlobals`) is an allowlist: these tests enumerate the globals of a
// process started with the sandbox's own flags on the pinned Node, and fail on a global that is in neither
// `GLOBALS_ALLOWED` nor `GLOBALS_LOCKED`, so a Node release that adds one is reviewed before it ships.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { sandboxFlags } from "../src/sandbox.ts";
import { GLOBALS_ALLOWED, GLOBALS_LOCKED, MEMBERS_LOCKED } from "../src/seal.ts";
import { REPO } from "./helpers.ts";

const SDK_SRC = fileURLToPath(new URL("../src/", import.meta.url));
const PROBE = fileURLToPath(new URL("./fixtures/seal-globals-probe.ts", import.meta.url));

/** Globals that reach outside the process, schedule work for later, keep the event loop alive or compile code: never allowed. */
const NEVER_ALLOWED = [
  "fetch", "WebSocket", "setTimeout", "setInterval", "setImmediate", "localStorage", "sessionStorage", "MessageChannel", "MessagePort",
  "BroadcastChannel", "FinalizationRegistry", "PerformanceObserver", "WebAssembly",
];

interface Probed {
  readonly node: string;
  readonly before: readonly string[];
  readonly states: Readonly<Record<string, string>>;
  readonly members: Readonly<Record<string, string>>;
  readonly statics: Readonly<Record<string, readonly string[]>>;
}

/** What became of every global once sealed, in a process started with the sandbox's flags. */
async function probe(...args: string[]): Promise<Probed> {
  const child = spawn(process.execPath, [...sandboxFlags(SDK_SRC), `--allow-fs-read=${PROBE}`, PROBE, ...args], { cwd: SDK_SRC, env: {}, stdio: ["ignore", "pipe", "pipe"] });
  let out = "";
  let err = "";
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk: string) => (out += chunk));
  child.stderr.on("data", (chunk: string) => (err += chunk));
  const code = await new Promise<number | null>((resolve) => child.on("close", resolve));
  assert.equal(code, 0, `the probe failed: ${err}`);
  return JSON.parse(out) as Probed;
}

test("every global of the sandbox is allowed or locked, and the seal does what each list says", async () => {
  const { node, before, states } = await probe();
  assert.equal(node, readFileSync(join(REPO, ".nvmrc"), "utf8").trim());
  const allowed = Object.keys(GLOBALS_ALLOWED);
  const locked = Object.keys(GLOBALS_LOCKED);
  const unlisted = before.filter((name) => !allowed.includes(name) && !locked.includes(name));
  assert.deepEqual(unlisted, [], "a global in neither list: review it and add it to GLOBALS_ALLOWED with its reason, or to GLOBALS_LOCKED");
  assert.deepEqual([...allowed, ...locked].filter((name) => !before.includes(name)), [], "a listed global this Node no longer has: remove it");
  assert.deepEqual(allowed.filter((name) => locked.includes(name)), [], "a global in both lists");
  for (const name of allowed) assert.equal(states[name], name === "structuredClone" ? "wrapped" : "pinned", name);
  for (const name of locked) assert.equal(states[name], "locked", name);
  for (const [name, why] of [...Object.entries(GLOBALS_ALLOWED), ...Object.entries(GLOBALS_LOCKED), ...Object.entries(MEMBERS_LOCKED)]) assert.ok(why.length > 10, `${name} needs its reason`);
});

test("the members that wait on the clock are locked, and the holders have no other member to review", async () => {
  const { members, statics } = await probe();
  assert.deepEqual(Object.keys(MEMBERS_LOCKED).sort(), ["AbortSignal.timeout", "Atomics.wait", "Atomics.waitAsync"]);
  for (const name of Object.keys(MEMBERS_LOCKED)) assert.equal(members[name], "locked", name);
  // A new static on either holder may schedule too: review it, then add it here.
  assert.deepEqual(statics["AbortSignal"], ["abort", "any", "length", "name", "prototype", "timeout"]);
  assert.deepEqual(statics["Atomics"], [
    "Symbol(Symbol.toStringTag)", "add", "and", "compareExchange", "exchange", "isLockFree", "load", "notify", "or", "pause", "store", "sub", "wait",
    "waitAsync", "xor",
  ]);
});

test("a global no list names, as a later Node may add, is locked: the seal allows only what it lists", async () => {
  const { states } = await probe("later");
  assert.equal(states["laterFunction"], "locked");
  assert.equal(states["laterValue"], "locked");
});

test("no global that reaches outside, schedules for later, keeps the loop alive or compiles code is allowed", () => {
  for (const name of NEVER_ALLOWED) {
    assert.ok(!Object.hasOwn(GLOBALS_ALLOWED, name), `${name} must never be allowed`);
    assert.ok(Object.hasOwn(GLOBALS_LOCKED, name), `${name} is locked`);
  }
});
