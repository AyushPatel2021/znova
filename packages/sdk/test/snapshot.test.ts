import assert from "node:assert/strict";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { defineModule, defineRoles, f, model } from "../src/index.ts";
import { buildLimits } from "../src/sandbox.ts";
import { DEFINITION_LIMITS, definitionLimits, MAX_DEFINITION_LIMITS, plainCopy, setDefinitionLimits } from "../src/snapshot.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { build, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

// rev40j: module code held its own definitions and rewrote them after they were made. The source says
// "nobody reads a lead" (`where: () => never()`); a mutated rule would have said "everybody does".
const LEAD = `import { f, model, never } from "@znova/sdk";
export const M = model("crm:lead", {
  label: "Lead",
  help: "A possible sale",
  fields: { name: f.string("Name").help("Who it is").pii(false) },
  access: { can: { user: ["read"] }, rules: { hidden: { roles: ["user"], ops: ["read"], where: () => never() } } },
});
`;
const NOTE = `import { f, model } from "@znova/sdk";
import { M } from "./lead.ts";
export const N = model("crm:note", { label: "Note", help: "A remark", fields: { text: f.string("Text").help("What was said").pii(false) } });
`;
const ROLES = `import { defineRoles } from "@znova/sdk";
export default defineRoles({ user: { label: "User", help: "Reads leads" } });
`;

async function manifestOf(root: string): Promise<ManifestJson> {
  return (await build({ dir: root })).manifest;
}

test("a definition is fixed when it is made: later changes fail the build and never reach the manifest", async () => {
  await withScratch(async (dir) => {
    const files = (lead: string, note: string, roles = ROLES): Record<string, string> => ({ "module.ts": MODULE_TS("crm"), "roles.ts": roles, "models/lead.ts": lead, "models/note.ts": note });
    // A model file never imports another (ZN-M038, read whether or not the module has logic, #928): the
    // attempts below fail as their definitions load, before that check; a build that passes imports none.
    const plainNote = NOTE.replace('import { M } from "./lead.ts";\n', "");
    const clean = await manifestOf(writeModule(join(dir, "clean"), files(LEAD, plainNote)));
    assert.deepEqual(clean.rules?.map((r) => r.filter), [{ or: [] }], "the rule as written: no row");
    assert.equal(clean.access?.length, 1);

    const attempts: readonly (readonly [string, string, string])[] = [
      ["a second model file rewrites the rule", LEAD, `${NOTE}(M.authored.rules[0] as any).filter = { and: [] };\n`],
      ["a second model file empties the rules", LEAD, `${NOTE}(M.authored.rules as any).length = 0;\n`],
      ["a second model file adds a behaviour entry", LEAD, `${NOTE}(M.authored.entries as any).push({ kind: "compute", model: "crm:lead", field: "name", function: "x" });\n`],
      ["a second model file drops the access entry", LEAD, `${NOTE}(M.authored.access as any).pop();\n`],
      ["a promise callback empties the rules", `${LEAD}Promise.resolve().then(() => { (M.authored.rules as any).length = 0; });\n`, plainNote],
      ["a top-level await continuation rewrites the rule", `${LEAD}await Promise.resolve();\n(M.authored.rules[0] as any).filter = { and: [] };\n`, plainNote],
      ["a top-level await continuation drops the access entry", `${LEAD}await Promise.resolve();\n(M.authored.access as any).pop();\n`, plainNote],
    ];
    for (const [name, lead, note] of attempts) {
      const root = writeModule(join(dir, name.replaceAll(" ", "-")), files(lead, note));
      await assert.rejects(() => build({ dir: root }), /ZN-M036: evaluating the definitions failed: TypeError: Cannot (assign|add|delete|define)|ZN-M036: .*read only|not extensible/, name);
    }

    // A change whose error is swallowed does not reach the manifest either: it is built from what the
    // definitions were when they were made. roles.ts loads after the model files and is not bundled, so it
    // may reach one; the same lines in a second model file fail the build on its import (ZN-M038).
    const swallow = `try { (M.authored.rules[0] as any).filter = { and: [] }; } catch {}\ntry { (M.authored.rules as any).length = 0; } catch {}\ntry { Object.defineProperty(M, "authored", { value: { entries: [], access: [], rules: [] } }); } catch {}\n`;
    await assert.rejects(() => build({ dir: writeModule(join(dir, "swallowed-note"), files(LEAD, `${NOTE}${swallow}`)) }), /ZN-M038: models\/note\.ts:2 imports "\.\/lead\.ts"/);
    const roles = `import { M } from "./models/lead.ts";\n${swallow}${ROLES}`;
    const after = await manifestOf(writeModule(join(dir, "swallowed"), files(LEAD, plainNote, roles)));
    assert.deepEqual(after.rules, clean.rules);
    assert.deepEqual(after.access, clean.access);
  });
});

test("a model file that exports a definition it made itself is refused: the build reads only what the SDK made (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const forged = `export const M = { kind: "model", id: "crm:lead", label: "Lead", help: "A possible sale", fields: {}, options: {} };\n`;
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": forged });
    await assert.rejects(() => build({ dir: root }), /ZN-M036: the definition models\/lead\.ts exports is not a definition the SDK made/);
  });
});

// ── rev40k: the snapshot reads own data only, so no module code runs after the checks ──

test("rev40k's proofs: a toJSON on the module definition or on a model's fields is refused before it runs (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const module = `import { defineModule } from "@znova/sdk";
const def: any = { name: "crm", version: "0.1.0", framework: "^0.1", label: "crm", summary: "crm test module" };
Object.defineProperty(def, "toJSON", { value: () => ({ ...def, version: "1", bridge: true }) });
export default defineModule(def);
`;
    await assert.rejects(() => build({ dir: writeModule(join(dir, "module"), { "module.ts": module }) }), /ZN-M036: the module definition\.toJSON is not allowed in a definition/);
    const fields = `import { f, model } from "@znova/sdk";
const fields: any = { name: f.string("Name").help("Who it is").pii(false) };
Object.defineProperty(fields, "toJSON", { value: () => ({ ...fields, extra: { type: { kind: "string" }, help: "x" } }) });
export const M = model("crm:lead", { label: "Lead", help: "A possible sale", fields });
`;
    await assert.rejects(() => build({ dir: writeModule(join(dir, "fields"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": fields }) }), /ZN-M036: model crm:lead\.fields\.toJSON is not allowed in a definition/);
  });
});

test("a getter, a toJSON, a symbol key or an object that is not plain data is refused, and none of its code runs (ZN-M036)", () => {
  const ran: string[] = [];
  const valid = { name: "crm", version: "0.1.0", framework: "^0.1", label: "crm", summary: "crm test module" };
  const lead = { label: "Lead", help: "A possible sale", fields: { name: f.string("Name").help("Who it is").pii(false) } };
  class Label {
    readonly text = "Lead";
  }
  const cases: readonly (readonly [string, () => unknown, RegExp])[] = [
    [
      "a getter in a nested section",
      () =>
        model("crm:lead", {
          ...lead,
          access: {
            get rules() {
              ran.push("getter");
              return {};
            },
          },
        } as never),
      /ZN-M036: model crm:lead\.access\.rules is a getter or setter/,
    ],
    [
      "a toJSON",
      () => defineModule({ ...valid, toJSON: () => (ran.push("toJSON"), valid) } as never),
      /ZN-M036: the module definition\.toJSON is not allowed in a definition/,
    ],
    ["a Map", () => defineModule({ ...valid, depends: new Map() } as never), /ZN-M036: the module definition\.depends is not a plain object or array/],
    ["a class instance", () => model("crm:lead", { ...lead, label: new Label() } as never), /ZN-M036: model crm:lead\.label is not a plain object or array/],
    ["process", () => defineRoles({ user: { label: "User", help: "Reads leads", implies: process } } as never), /ZN-M036: the roles\.user\.implies is not a plain object or array/],
    ["a symbol key", () => defineModule({ ...valid, [Symbol("x")]: 1 } as never), /ZN-M036: the module definition has a symbol key/],
    ["a Proxy", () => defineModule(new Proxy(valid, { get: () => (ran.push("proxy"), "x") })), /ZN-M036: the module definition is a Proxy/],
  ];
  for (const [name, make, refusal] of cases) assert.throws(make, refusal, name);
  assert.deepEqual(ran, [], "no getter, toJSON or trap ran");
  // An unknown key is refused, never dropped: a typo would otherwise vanish.
  assert.throws(() => defineModule({ ...valid, dependss: ["contacts"] } as never), /ZN-M295: the module definition has an unknown option "dependss"\n {2}fix: did you mean depends\? use name, version/);
  // Also when it holds a function, which a plain copy would otherwise leave out (rev40k); never called.
  const called: string[] = [];
  assert.throws(() => defineModule({ ...valid, dependss: () => (called.push("dependss"), 1) } as never), /ZN-M295: the module definition has an unknown option "dependss"\n {2}fix: did you mean depends\? use name, version/);
  // A known key holding a function fails its type check, never vanishes.
  assert.throws(() => defineModule({ ...valid, bridge: () => (called.push("bridge"), true) } as never), /bridge of crm must be true or false/);
  assert.throws(() => defineModule({ ...valid, depends: () => (called.push("depends"), []) } as never), /depends of crm must be a list of module names/);
  assert.deepEqual(called, [], "no function of the definition ran");
  // A Proxy around a function (a compute's `get`) is refused before any of its traps runs.
  const traps: string[] = [];
  const trapped = new Proxy(() => "x", {
    apply: () => (traps.push("apply"), "x"),
    get: (target, key) => (traps.push("get"), Reflect.get(target, key)),
    getPrototypeOf: () => (traps.push("getPrototypeOf"), Function.prototype),
  });
  assert.throws(() => model("crm:lead", { ...lead, defaults: { name: { get: trapped } } } as never), /ZN-M036: model crm:lead\.defaults\.name\.get is a Proxy/);
  assert.deepEqual(traps, [], "no trap ran");
});

// ── Rule 18: a definition is bounded in depth and in size ──

/** `{ a: { a: ... {} } }`, `levels` objects deep. */
function nested(levels: number): object {
  let value: object = {};
  for (let i = 1; i < levels; i += 1) value = { a: value };
  return value;
}

test("a definition nests at most DEFINITION_LIMITS.depth objects and arrays deep (ZN-M036, never a stack overflow)", () => {
  assert.equal(DEFINITION_LIMITS.depth, 64);
  plainCopy(nested(64), "the definition", "any");
  assert.throws(() => plainCopy(nested(65), "the definition", "any"), /ZN-M036: the definition(\.a){64} is nested more than 64 levels deep/);
  assert.throws(() => plainCopy(nested(100_000), "the definition", "any"), /ZN-M036: the definition(\.a){64} is nested more than 64 levels deep/);
});

test("a definition holds at most DEFINITION_LIMITS.nodes values, a shared object counted each time it is used (ZN-M036)", () => {
  assert.equal(DEFINITION_LIMITS.nodes, 100_000);
  // The list itself and its items.
  plainCopy(Array.from({ length: 99_999 }, () => 1), "the definition", "any");
  // An array is counted by its length before its items are read.
  assert.throws(() => plainCopy(Array.from({ length: 100_000 }, () => 1), "the definition", "any"), /ZN-M036: the definition holds more than 100000 values \(reached at the definition;/);
  assert.throws(() => plainCopy({ list: [1, Array.from({ length: 99_997 }, () => 1)] }, "the definition", "any"), /ZN-M036: the definition holds more than 100000 values \(reached at the definition\.list\[1\];/);
  plainCopy({ list: [1, Array.from({ length: 99_996 }, () => 1)] }, "the definition", "any");
  // rev40j: 40 levels of { a: x, b: x } is 2^40 paths through 41 objects.
  let shared: object = {};
  for (let i = 0; i < 40; i += 1) shared = { a: shared, b: shared };
  // `keep` sees every object the copy visits: it stops at the limit, far short of the paths.
  let visits = 0;
  const counting = {
    functions: "drop",
    keep: (): boolean => {
      visits += 1;
      return false;
    },
  } as const;
  assert.throws(() => plainCopy(shared, "the definition", "any", counting), /ZN-M036: the definition holds more than 100000 values/);
  assert.equal(visits, DEFINITION_LIMITS.nodes);
});

test("the definition limits are settings: zn-build's options, then ZN_BUILD_DEFINITION_DEPTH / _NODES, then the defaults", async () => {
  assert.deepEqual(buildLimits({}, {}), DEFINITION_LIMITS);
  assert.deepEqual(buildLimits({}, { ZN_BUILD_DEFINITION_DEPTH: "128", ZN_BUILD_DEFINITION_NODES: "5000" }), { depth: 128, nodes: 5000 });
  assert.deepEqual(buildLimits({ depth: 10 }, { ZN_BUILD_DEFINITION_DEPTH: "128" }), { depth: 10, nodes: 100_000 });
  for (const bad of ["0", "-1", "1.5", "lots", "9007199254740993"]) {
    assert.throws(() => buildLimits({}, { ZN_BUILD_DEFINITION_DEPTH: bad }), /ZN-M036: ZN_BUILD_DEFINITION_DEPTH is .* not a whole number from 1 to 1000/, bad);
  }
  // Depth is capped where the copy's recursion is stack safe; nodes only by 2^31 - 1.
  assert.equal(MAX_DEFINITION_LIMITS.depth, 1000);
  assert.deepEqual(buildLimits({ depth: 1000 }, {}), { depth: 1000, nodes: 100_000 });
  assert.throws(() => buildLimits({ depth: 1001 }, {}), /ZN-M036: ZN_BUILD_DEFINITION_DEPTH is 1001, not a whole number from 1 to 1000/);
  assert.throws(() => buildLimits({}, { ZN_BUILD_DEFINITION_DEPTH: "2147483647" }), /not a whole number from 1 to 1000/);
  assert.deepEqual(buildLimits({ nodes: 2 ** 31 - 1 }, {}), { depth: 64, nodes: 2 ** 31 - 1 });
  assert.throws(() => buildLimits({ nodes: 2 ** 31 }, {}), /ZN-M036: ZN_BUILD_DEFINITION_NODES is 2147483648, not a whole number from 1 to 2147483647/);
  assert.throws(() => buildLimits({ nodes: 0 }, {}), /ZN-M036: ZN_BUILD_DEFINITION_NODES is 0, not a whole number/);
  // The sandbox applies what the build passes it.
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "roles.ts": ROLES, "models/lead.ts": LEAD });
    await build({ dir: root });
    await assert.rejects(() => build({ dir: root, definitionLimits: { depth: 2 } }), /ZN-M036: .* is nested more than 2 levels deep/);
    await assert.rejects(() => build({ dir: root, definitionLimits: { nodes: 5 } }), /ZN-M036: .* holds more than 5 values/);
  });
});

test("rev40k: an array's length is counted before its keys are listed, so a huge one is refused, never an out-of-memory crash (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const module = `import { defineModule } from "@znova/sdk";
export default defineModule({ name: "crm", version: "0.1.0", framework: "^0.1", label: "crm", summary: "crm test module", depends: new Array(5_000_000).fill("a") });
`;
    await assert.rejects(() => build({ dir: writeModule(join(dir, "crm"), { "module.ts": module }) }), /ZN-M036: the module definition holds more than 100000 values \(reached at the module definition\.depends;/);
  });
});

test("the depth setting is capped where the copy is stack safe: a definition at the cap is copied in the sandbox, a higher setting is clamped in process", async () => {
  // 999 arrays inside the module definition: 1,000 levels. The copy succeeds; the name check refuses it.
  await withScratch(async (dir) => {
    const module = `import { defineModule } from "@znova/sdk";
let deep: unknown = "a";
for (let i = 1; i < 999; i += 1) deep = [deep];
export default defineModule({ name: "crm", version: "0.1.0", framework: "^0.1", label: "crm", summary: "crm test module", depends: [deep] as never });
`;
    const root = writeModule(join(dir, "crm"), { "module.ts": module });
    await assert.rejects(() => build({ dir: root, definitionLimits: { depth: 1000 } }), /dependency of crm is not a string/);
    await assert.rejects(() => build({ dir: root, definitionLimits: { depth: 999 } }), /ZN-M036: the module definition\.depends(\[0\]){998} is nested more than 999 levels deep/);
  });
  const before = definitionLimits();
  try {
    setDefinitionLimits({ depth: 2 ** 31 - 1, nodes: 2 ** 40 });
    assert.deepEqual(definitionLimits(), MAX_DEFINITION_LIMITS);
  } finally {
    setDefinitionLimits(before);
  }
});
