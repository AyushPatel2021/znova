// The sandbox's process seal (`seal.ts` `sealProcess`) is an allowlist: these tests enumerate the live `process`
// of a process started with the sandbox's own flags on the pinned Node, and fail on a member that is in neither
// `PROCESS_ALLOWED` nor `PROCESS_LOCKED`, so a Node release that adds one is reviewed before it ships.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { sandboxFlags } from "../src/sandbox.ts";
import { PROCESS_ALLOWED, PROCESS_LOCKED, PROCESS_PINNED } from "../src/seal.ts";
import { REPO } from "./helpers.ts";

const SDK_SRC = fileURLToPath(new URL("../src/", import.meta.url));
const PROBE = fileURLToPath(new URL("./fixtures/seal-probe.ts", import.meta.url));

/** Members that end the process, reach outside it, read the machine or take its error path: never on the allowlist. */
const NEVER_ALLOWED = [
  "exit", "reallyExit", "abort", "kill", "_kill", "execve", "getBuiltinModule", "binding", "_linkedBinding", "dlopen",
  "loadEnvFile", "chdir", "umask", "report", "_debugProcess", "_debugEnd", "setuid", "seteuid", "setgid", "setegid",
  "setgroups", "initgroups", "openStdin", "stdin", "_getActiveHandles", "_getActiveRequests", "getActiveResourcesInfo",
  "setUncaughtExceptionCaptureCallback", "addUncaughtExceptionCaptureCallback", "_tickCallback", "finalization", "ref",
  "unref", "title",
];

interface Probed {
  readonly node: string;
  readonly before: readonly string[];
  readonly states: Readonly<Record<string, string>>;
}

/** What became of every member of `process` once sealed, in a process started with the sandbox's flags. */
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

test("the seal is checked on the pinned Node, the one .nvmrc names", () => {
  assert.equal(process.versions.node, readFileSync(join(REPO, ".nvmrc"), "utf8").trim(), "run the tests with the Node of .nvmrc (nvm use): another Node's process has other members");
});

test("every member of the sandbox's process is allowed or locked, and the seal does what each list says", async () => {
  const { node, before, states } = await probe();
  assert.equal(node, readFileSync(join(REPO, ".nvmrc"), "utf8").trim());
  const allowed = Object.keys(PROCESS_ALLOWED);
  const locked = Object.keys(PROCESS_LOCKED);
  const unlisted = before.filter((name) => !allowed.includes(name) && !locked.includes(name));
  assert.deepEqual(unlisted, [], "a member in neither list: review it and add it to PROCESS_ALLOWED with its reason, or to PROCESS_LOCKED");
  assert.deepEqual([...allowed, ...locked].filter((name) => !before.includes(name)), [], "a listed member this Node no longer has: remove it");
  assert.deepEqual(allowed.filter((name) => locked.includes(name)), [], "a member in both lists");
  for (const name of allowed) assert.ok(states[name] === "pinned" || states[name] === "data", `${name} is allowed but ${String(states[name])}`);
  for (const name of locked) assert.equal(states[name], "locked", name);
  // The facts Node never writes are pinned values; each is allowed. The test names them itself, so dropping one from
  // PROCESS_PINNED fails here.
  const facts = ["version", "versions", "arch", "platform", "release", "config", "features", "execPath", "execArgv", "argv", "argv0", "pid", "ppid", "moduleLoadList", "domain"];
  for (const name of facts) assert.ok(PROCESS_PINNED.includes(name), `${name} is a fact Node never writes: pin it`);
  for (const name of PROCESS_PINNED) {
    assert.ok(allowed.includes(name), `${name} is pinned, so it is allowed`);
    assert.equal(states[name], "pinned", name);
  }
  for (const [name, why] of [...Object.entries(PROCESS_ALLOWED), ...Object.entries(PROCESS_LOCKED)]) assert.ok(why.length > 10, `${name} needs its reason`);
});

test("a member no list names, as a later Node may add, is locked: the seal allows only what it lists", async () => {
  const { states } = await probe("later");
  assert.equal(states["laterMethod"], "locked");
  assert.equal(states["laterValue"], "locked");
});

test("no member that ends the process, reaches outside it, reads the machine or takes its error path is allowed", () => {
  for (const name of NEVER_ALLOWED) {
    assert.ok(!Object.hasOwn(PROCESS_ALLOWED, name), `${name} must not be allowed`);
    assert.ok(Object.hasOwn(PROCESS_LOCKED, name), `${name} is locked`);
  }
});
