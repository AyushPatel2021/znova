// The sandbox's console streams seal (`seal.ts` `sealStdio`) is an allowlist: these tests enumerate the chain of
// `process.stdout` and `process.stderr` (a socket and its native pipe handle) in a process started with the
// sandbox's own flags on the pinned Node, fail on a member that is in neither `STDIO_ALLOWED` nor `STDIO_LOCKED`,
// and fail when one of Node's timer classes is reachable from anything module code holds.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { sandboxFlags } from "../src/sandbox.ts";
import { STDIO_ALLOWED, STDIO_LOCKED } from "../src/seal.ts";

const SDK_SRC = fileURLToPath(new URL("../src/", import.meta.url));
const PROBE = fileURLToPath(new URL("./fixtures/seal-stdio-probe.ts", import.meta.url));

/** Members that make a timer, keep the loop alive, read, connect or make new sockets or handles: never allowed. */
const NEVER_ALLOWED = [
  "Socket.prototype.constructor", "Socket.prototype.setTimeout", "Socket.prototype.connect", "Socket.prototype.ref", "Socket.prototype.resume",
  "Socket.prototype.read", "Socket.prototype._read", "Pipe.prototype.constructor", "Pipe.prototype.bind", "Pipe.prototype.listen",
  "Pipe.prototype.connect", "Pipe.prototype.open", "LibuvStreamWrap.prototype.readStart", "HandleWrap.prototype.ref",
];

interface Probed {
  readonly before: readonly string[];
  readonly states: Readonly<Record<string, string>>;
  readonly timers: readonly string[];
  readonly walked: number;
}

/** What became of the console streams' chain once sealed, in a process started with the sandbox's flags. */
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

test("every member of the console streams' chain is allowed or locked, and the seal does what each list says", async () => {
  const { before, states } = await probe();
  const allowed = Object.keys(STDIO_ALLOWED);
  const locked = Object.keys(STDIO_LOCKED);
  const unlisted = before.filter((name) => !allowed.includes(name) && !locked.includes(name));
  assert.deepEqual(unlisted, [], "a member in neither list: review it and add it to STDIO_ALLOWED with its reason, or to STDIO_LOCKED");
  assert.deepEqual([...allowed, ...locked].filter((name) => !before.includes(name)), [], "a listed member this Node no longer has: remove it");
  assert.deepEqual(allowed.filter((name) => locked.includes(name)), [], "a member in both lists");
  assert.deepEqual(Object.entries(states).filter(([, state]) => state === "new").map(([name]) => name), [], "the seal added a member");
  for (const name of allowed) assert.ok(states[name] === "pinned" || states[name] === "fixed", `${name} is allowed but ${String(states[name])}`);
  for (const name of locked) assert.equal(states[name], "locked", name);
  for (const [name, why] of [...Object.entries(STDIO_ALLOWED), ...Object.entries(STDIO_LOCKED)]) assert.ok(why.length > 10, `${name} needs its reason`);
});

test("no timer class is reachable from anything module code holds, also after it tries a console stream's setTimeout", async () => {
  const { timers, walked } = await probe();
  assert.deepEqual(timers, []);
  assert.ok(walked > 1000, `the walk reached only ${String(walked)} objects`);
  // The walk finds one when there is one: a socket timer made before the seal.
  const control = await probe("control");
  assert.ok(control.timers.some((path) => path.startsWith("process.stdout.Symbol(timeout)")), control.timers.join("\n"));
});

test("no member that makes a timer, keeps the loop alive, reads, connects or makes sockets is allowed", () => {
  for (const name of NEVER_ALLOWED) {
    assert.ok(!Object.hasOwn(STDIO_ALLOWED, name), `${name} must never be allowed`);
    assert.ok(Object.hasOwn(STDIO_LOCKED, name), `${name} is locked`);
  }
});
