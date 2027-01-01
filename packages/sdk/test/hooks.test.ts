// The sandbox's loader hooks fail closed on the importer: only the module folder, the SDK and the
// typescript package import anything, each within its own rules (hooks.ts).

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";

import { CODES, DefinitionError } from "../src/errors.ts";
import { importHooks } from "../src/hooks.ts";
import { P } from "../src/primordials.ts";

const sha256 = (text: string): string => createHash("sha256").update(text, "utf8").digest("hex");

const ROOT = "file:///tmp/zn-build-x/";
const SDK = "file:///repo/packages/sdk/src/";
const TS = "file:///repo/node_modules/typescript/";
const BUNDLE = { parent: `${SDK}bundle.ts`, prefix: "data:text/javascript;charset=utf-8," };
const hooks = importHooks({
  rootUrl: ROOT,
  trusted: [SDK, TS],
  entries: new Set([`${ROOT}module.ts`, `${ROOT}models/lead.ts`]),
  unreadable: new Map([["models/broken.ts", { reason: "models/broken.ts:2 does not parse (x)", fix: "fix it" }]]),
  hashes: new Map([["models/lead.ts", sha256("export {};\n")], ["cjs.ts", sha256("")], ["models/lead test.ts", sha256("export {};\n")]]),
  sdk: new Map([["@znova/sdk", `${SDK}index.ts`]]),
  bundle: BUNDLE,
  refused: () => new Set(["models/off.ts"]),
  impure: (what) => new DefinitionError(`${what} is not allowed`, undefined, CODES.impure),
});

/** Resolve `specifier` from `parent` with a next hook that resolves URLs as they are written. */
function resolve(specifier: string, parent: string | undefined): string {
  const next = (s: string, context?: { readonly parentURL?: string }) => ({ url: s.startsWith(".") ? new URL(s, context?.parentURL).href : s });
  return hooks.resolve(specifier, parent === undefined ? {} : { parentURL: parent }, next).url;
}

test("the SDK and typescript import built-ins, each other and the named entries, and nothing else", () => {
  assert.equal(resolve("node:fs", `${SDK}load.ts`), "node:fs");
  assert.equal(resolve("./errors.ts", `${SDK}load.ts`), `${SDK}errors.ts`);
  assert.equal(resolve(`${TS}dist/ast/index.js`, `${SDK}scan.ts`), `${TS}dist/ast/index.js`);
  assert.equal(resolve(`${ROOT}models/lead.ts`, `${SDK}load.ts`), `${ROOT}models/lead.ts`);
  assert.equal(resolve(`${BUNDLE.prefix}export%20%7B%7D`, BUNDLE.parent), `${BUNDLE.prefix}export%20%7B%7D`);
  // rev40h: a patched URL getter turned load.ts's import into a data: URL that reached node:module.
  for (const [specifier, parent] of [
    ["data:text/javascript,import 'node:module'", `${SDK}load.ts`],
    [`${BUNDLE.prefix}export%20%7B%7D`, `${SDK}load.ts`],
    ["file:///etc/hostname", `${SDK}load.ts`],
    [`${ROOT}lib/other.ts`, `${SDK}load.ts`],
    ["https://example.test/x.js", `${TS}dist/ast/index.js`],
  ] as const) {
    assert.throws(() => resolve(specifier, parent), /ZN-M034: the SDK importing/, specifier);
  }
});

test("any other importer is refused, whatever it imports", () => {
  for (const parent of ["data:text/javascript,export{}", "https://example.test/a.js", "file:///repo/other/x.ts", "node:module", undefined]) {
    assert.throws(() => resolve("node:module", parent), /ZN-M034: an import of "node:module"/, String(parent));
  }
});

test("a module file imports the SDK and .ts files of its folder that module.ts does not disable", () => {
  assert.equal(resolve("@znova/sdk", `${ROOT}models/lead.ts`), `${SDK}index.ts`);
  assert.equal(resolve("../lib/a.ts", `${ROOT}models/lead.ts`), `${ROOT}lib/a.ts`);
  assert.throws(() => resolve("node:fs", `${ROOT}models/lead.ts`), /ZN-M034: models\/lead\.ts importing "node:fs"/);
  assert.throws(() => resolve("../../x.ts", `${ROOT}models/lead.ts`), /ZN-M034/);
  assert.throws(() => resolve("../lib/a.js", `${ROOT}models/lead.ts`), /ZN-M094/);
  assert.throws(() => resolve("./lead.test.ts", `${ROOT}models/lead.ts`), /ZN-M094: models\/lead\.ts imports "\.\/lead\.test\.ts", a test file/);
  // tests/ is not in the copy, so the author reads this and not "module not found".
  assert.throws(() => resolve("../tests/models/lead.test.ts", `${ROOT}models/lead.ts`), /ZN-M094: models\/lead\.ts imports "\.\.\/tests\/models\/lead\.test\.ts", a test file/);
  assert.throws(() => resolve("../tests/helper.ts?a", `${ROOT}models/lead.ts`), /ZN-M094: models\/lead\.ts imports "\.\.\/tests\/helper\.ts\?a", a test file[^]*move what both need to a lib\/ file/);
  // Decoded as Node opens it: a percent-encoded test file is still a test file.
  assert.throws(() => resolve("./lead.tes%74.ts", `${ROOT}models/lead.ts`), /ZN-M094: models\/lead\.ts imports "\.\/lead\.tes%74\.ts", a test file/);
  assert.throws(() => resolve("./off.ts", `${ROOT}models/lead.ts`), /ZN-M042: models\/lead\.ts imports models\/off\.ts, which module.ts disables/);
});

test("load runs only module-folder .ts files as ES modules, and trusted code", () => {
  const next = (url: string) => ({ format: url.endsWith(".ts") ? "module-typescript" : "module", source: "export {};\n" });
  assert.equal(hooks.load(`${ROOT}models/lead.ts`, {}, next).format, "module-typescript");
  assert.equal(hooks.load("node:fs", {}, next).format, "module");
  assert.throws(() => hooks.load(`${ROOT}x.js`, {}, next), /ZN-M094/);
  assert.throws(() => hooks.load(`${ROOT}models/lead.test.ts`, {}, next), /ZN-M094: models\/lead\.test\.ts imports/);
  assert.throws(() => hooks.load(`${ROOT}tests/helper.ts`, {}, next), /ZN-M094: tests\/helper\.ts imports/);
  assert.throws(() => hooks.load(`${ROOT}models/lead.tes%74.ts`, {}, next), /ZN-M094: models\/lead\.test\.ts imports/);
  assert.throws(() => hooks.load(`${ROOT}cjs.ts`, {}, () => ({ format: "commonjs-typescript", source: "" })), /ZN-M094: cjs\.ts would load as commonjs-typescript/);
  // The bytes the parent checked, as a string or as bytes, and a percent-encoded name.
  assert.equal(hooks.load(`${ROOT}models/lead.ts`, {}, () => ({ format: "module-typescript", source: new TextEncoder().encode("export {};\n") })).format, "module-typescript");
  assert.equal(hooks.load(`${ROOT}models/lead%20test.ts`, {}, next).format, "module-typescript");
  assert.throws(() => hooks.load("https://example.test/a.js", {}, next), /ZN-M034: loading/);
  assert.throws(() => hooks.load("file:///repo/other/x.js", {}, next), /ZN-M034: loading/);
});

test("the SDK loads its own JSON by an import attribute, and a module file imports none", () => {
  const table = resolve("./view-options.json", `${SDK}view-options.ts`);
  assert.equal(table, `${SDK}view-options.json`);
  assert.equal(hooks.load(table, {}, () => ({ format: "json", source: "{}" })).format, "json");
  assert.throws(() => resolve("./table.json", `${ROOT}models/lead.ts`), /ZN-M094: models\/lead\.ts imports "\.\/table\.json", which is not a \.ts file/);
});

test("a module file loads only with the bytes the parent checked", () => {
  const with_ = (source: string) => () => ({ format: "module-typescript", source });
  assert.throws(() => hooks.load(`${ROOT}models/lead.ts`, {}, with_("export const always = 1;\n")), /ZN-M036: models\/lead\.ts is not the file the build checked \(its bytes changed\)/);
  assert.throws(() => hooks.load(`${ROOT}models/lead.ts`, {}, with_("export {};\n ")), /its bytes changed/);
  assert.throws(() => hooks.load(`${ROOT}lib/new.ts`, {}, with_("export {};\n")), /ZN-M036: lib\/new\.ts is not the file the build checked \(it was not read\)/);
  assert.throws(() => hooks.load(`${ROOT}models/lead.ts`, {}, () => ({ format: "module-typescript", source: null })), /ZN-M036/);
  // A file the parent could not read is refused with its reason, before Node reads it.
  assert.throws(() => hooks.load(`${ROOT}models/broken.ts`, {}, () => { throw new Error("not loaded"); }), /ZN-M092: models\/broken\.ts:2 does not parse \(x\)/);
  assert.equal(P.sha256("export {};\n"), sha256("export {};\n"));
});
