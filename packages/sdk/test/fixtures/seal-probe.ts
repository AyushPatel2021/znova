// Run by `seal.test.ts` under the sandbox's own flags (`sandbox.ts` `sandboxFlags`): seals the process as the
// sandboxes do (`freezeExit`, then `sealGlobals`) and prints, as one JSON line on stdout, what became of every
// member of `process`. A member whose value is still the original is never called, so a member the seal
// missed is reported as open, never run.

import process from "node:process";

import { freezeExit, processMembers, sealGlobals } from "../../src/seal.ts";

// With "later" as its argument: two members a later Node might add, a method and a value, which the seal must lock
// since neither is allowed.
if (process.argv.includes("later")) {
  Object.defineProperty(process, "laterMethod", { value: () => 1, writable: true, configurable: true });
  Object.defineProperty(process, "laterValue", { value: 1, writable: true, configurable: true });
}
const before = processMembers();
freezeExit();
sealGlobals();
const after = processMembers();

const states: Record<string, string> = {};
for (const [name, { key, found }] of after) {
  const old = before.get(name)?.found;
  const own = Object.getOwnPropertyDescriptor(process, key);
  const fixed = own !== undefined && own.configurable === false && (!Object.hasOwn(own, "value") || own.writable === false);
  const wasData = old !== undefined && Object.hasOwn(old, "value") && typeof old.value !== "function";
  if (wasData && Object.hasOwn(found, "value")) {
    states[name] = fixed ? "pinned" : "data";
    continue;
  }
  const same = old !== undefined && (Object.hasOwn(found, "value") ? old.value === found.value : old.get === found.get);
  if (same) {
    states[name] = fixed ? "pinned" : "open";
    continue;
  }
  try {
    if (Object.hasOwn(found, "value")) (found.value as () => unknown)();
    else Reflect.get(process, key);
    states[name] = "replaced, not refusing";
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    states[name] = fixed && message.startsWith(`ZN-M034: process.${name} is not allowed`) ? "locked" : `replaced: ${message.split("\n")[0] ?? ""}`;
  }
}
process.stdout.write(`${JSON.stringify({ node: process.versions.node, before: [...before.keys()], states })}\n`);
