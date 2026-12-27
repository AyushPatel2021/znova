// Run by `seal-stdio.test.ts` under the sandbox's own flags (`sandbox.ts` `sandboxFlags`), with stdout and stderr as
// pipes as the sandbox's parent gives them: seals the process as the sandboxes do (`freezeExit`, then `sealGlobals`)
// and prints, as one JSON line on stdout, what became of every member of the console streams' chain, and every path
// from an allowed object to one of Node's timer classes. A member whose value is still the original is never called.

import process from "node:process";

import { freezeExit, sealGlobals, stdioMembers } from "../../src/seal.ts";

const TIMER_CLASSES = new Set(["Timeout", "Immediate", "TimersList"]);
// With "control" as its argument: a socket timer made before the seal, which the walk below must find.
/** A console stream's `setTimeout`, which the local types do not declare: a socket's. */
const setTimeoutOn = (stream: object, ms: number): unknown => (Reflect.get(stream, "setTimeout") as (this: object, ms: number) => unknown).call(stream, ms);
if (process.argv.includes("control")) setTimeoutOn(process.stdout, 1e9);
const before = stdioMembers();
freezeExit();
sealGlobals();
// The route a model file would take: a timer on a console stream, whose class makes more.
for (const stream of [process.stdout, process.stderr]) {
  try {
    setTimeoutOn(stream, 1);
  } catch {
    // Refused: what the seal is for.
  }
}
const after = stdioMembers();

const states: Record<string, string> = {};
for (const [name, { found }] of after) {
  const old = before.get(name)?.found;
  if (old === undefined) {
    states[name] = "new";
    continue;
  }
  if (old.configurable !== true) {
    states[name] = "fixed";
    continue;
  }
  const same = Object.hasOwn(found, "value") ? old.value === found.value : old.get === found.get && old.set === found.set;
  const pinned = found.configurable === false && (!Object.hasOwn(found, "value") || found.writable === false);
  if (same) {
    states[name] = pinned ? "pinned" : "open";
    continue;
  }
  try {
    if (Object.hasOwn(found, "value")) (found.value as () => unknown)();
    else (found.get as () => unknown)();
    states[name] = "replaced, not refusing";
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    states[name] = pinned && message.startsWith(`ZN-M034: ${name} is not allowed`) ? "locked" : `replaced: ${message.split("\n")[0] ?? ""}`;
  }
}

// Every object reachable from what module code holds: the global object, `process`, the console streams and their
// handles, through own values, getter and setter functions and prototypes; no getter is called.
const roots: [unknown, string][] = [
  [globalThis, "globalThis"],
  [process, "process"],
  [process.stdout, "process.stdout"],
  [process.stderr, "process.stderr"],
  [Reflect.get(process.stdout, "_handle"), "process.stdout._handle"],
  [Reflect.get(process.stderr, "_handle"), "process.stderr._handle"],
];
const seen = new Set<unknown>();
const timers: string[] = [];
for (let at = 0; at < roots.length; at += 1) {
  const [value, path] = roots[at] ?? [undefined, ""];
  if ((typeof value !== "object" && typeof value !== "function") || value === null || seen.has(value)) continue;
  seen.add(value);
  if (typeof value === "function" && TIMER_CLASSES.has(String(Object.getOwnPropertyDescriptor(value, "name")?.value))) timers.push(path);
  roots.push([Object.getPrototypeOf(value), `${path}.[[Prototype]]`]);
  for (const key of Reflect.ownKeys(value)) {
    const found = Object.getOwnPropertyDescriptor(value, key);
    if (found === undefined) continue;
    // oxlint-disable-next-line typescript/unbound-method -- the accessors are walked as objects, never called
    for (const part of [found.value, found.get, found.set] as unknown[]) roots.push([part, `${path}.${String(key)}`]);
  }
}
process.stdout.write(`${JSON.stringify({ before: [...before.keys()], states, timers, walked: seen.size })}\n`);
