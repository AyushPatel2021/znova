// Run by `seal-globals.test.ts` under the sandbox's own flags (`sandbox.ts` `sandboxFlags`): seals the process as
// the sandboxes do (`freezeExit`, then `sealGlobals`) and prints, as one JSON line on stdout, what became of every
// global and of each locked member. Only a replaced global or member is called, so one the seal missed is reported
// as open, never run.

import process from "node:process";

import { freezeExit, sealGlobals } from "../../src/seal.ts";

// With "later" as its argument: two globals a later Node might add, a function and a value, which the seal must lock
// since neither is allowed.
if (process.argv.includes("later")) {
  Object.defineProperty(globalThis, "laterFunction", { value: () => 1, writable: true, configurable: true });
  Object.defineProperty(globalThis, "laterValue", { value: 1, writable: true, configurable: true });
}
const SKIPPED = new Set(["process", "globalThis", "global"]);
const before = new Map<string, PropertyDescriptor>();
for (const key of Reflect.ownKeys(globalThis)) {
  const found = Object.getOwnPropertyDescriptor(globalThis, key);
  if (found !== undefined && !SKIPPED.has(String(key))) before.set(String(key), found);
}
const statics = { AbortSignal: Reflect.ownKeys(AbortSignal).map(String).sort(), Atomics: Reflect.ownKeys(Atomics).map(String).sort() };
const members = { "AbortSignal.timeout": [AbortSignal, "timeout"], "Atomics.waitAsync": [Atomics, "waitAsync"], "Atomics.wait": [Atomics, "wait"] } as const;
const membersBefore = new Map(Object.entries(members).map(([name, [holder, key]]) => [name, Object.getOwnPropertyDescriptor(holder, key)?.value as unknown]));
freezeExit();
sealGlobals();

/** "locked" when calling the replacement throws this name's ZN-M034 refusal. */
const refusal = (name: string, call: () => unknown): string => {
  try {
    call();
    return "replaced, not refusing";
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    return message.startsWith(`ZN-M034: ${name} is not allowed`) ? "locked" : `replaced: ${message.split("\n")[0] ?? ""}`;
  }
};
const states: Record<string, string> = {};
for (const [name, old] of before) {
  const key = Reflect.ownKeys(globalThis).find((at) => String(at) === name);
  const found = key === undefined ? undefined : Object.getOwnPropertyDescriptor(globalThis, key);
  if (key === undefined || found === undefined) {
    states[name] = "gone";
    continue;
  }
  const fixed = found.configurable === false && (!Object.hasOwn(found, "value") || found.writable === false);
  const replaced = Object.hasOwn(found, "get") || (Object.hasOwn(old, "value") && !Object.is(old.value, found.value));
  if (!replaced) states[name] = fixed ? "pinned" : "open";
  else if (!fixed) states[name] = "replaced, not fixed";
  // Replaced by one that refuses only a transfer list (`seal.ts` `cloneWithoutTransfer`).
  else if (name === "structuredClone") states[name] = refusal("structuredClone with a transfer list", () => (found.value as (value: unknown, options: unknown) => unknown)(new ArrayBuffer(1), { transfer: [new ArrayBuffer(1)] })) === "locked" ? "wrapped" : "replaced, not refusing a transfer";
  else states[name] = refusal(name, Object.hasOwn(found, "get") ? () => Reflect.get(globalThis, key) : () => (found.value as () => unknown)());
}
const memberStates: Record<string, string> = {};
for (const [name, [holder, key]] of Object.entries(members)) {
  const found = Object.getOwnPropertyDescriptor(holder, key);
  const value: unknown = found?.value;
  memberStates[name] = found?.configurable !== false || found.writable !== false ? "open" : value === membersBefore.get(name) ? "pinned" : refusal(name, () => (value as () => unknown)());
}
process.stdout.write(`${JSON.stringify({ node: process.versions.node, before: [...before.keys()], states, members: memberStates, statics })}\n`);
