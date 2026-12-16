import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { build, buildMany } from "../src/build.ts";
import { HELP, parseArgs } from "../src/cli/build.ts";
import { copyExample, EXAMPLES, MODEL_TS, MODULE_TS, readJson, SPEC, withScratch, writeModule } from "./helpers.ts";

test("every committed example manifest and lockfile is what the build produces, built concurrently", async () => {
  await withScratch(async (dir) => {
    const copies = EXAMPLES.map((name) => copyExample(name, dir));
    for (const copy of copies) rmSync(join(copy, "dist"), { recursive: true, force: true });
    // A module's glue is typed by its dependencies' built manifests, so the examples build in waves: every
    // module whose dependencies are built, at once. Builds share no state: a wave gives the same result as
    // one by one.
    const depends = new Map(EXAMPLES.map((name) => [name, (readJson(join(SPEC, "examples", name, "dist/manifest.json")) as { module: { depends?: string[] } }).module.depends ?? []]));
    const built = new Set<string>();
    const results = new Map<string, Awaited<ReturnType<typeof build>>>();
    let widest = 0;
    while (built.size < EXAMPLES.length) {
      const wave = EXAMPLES.filter((name) => !built.has(name) && (depends.get(name) ?? []).every((d) => built.has(d)));
      assert.ok(wave.length > 0, "the examples depend on each other in a cycle");
      widest = Math.max(widest, wave.length);
      const done = await Promise.all(wave.map((name) => build({ dir: join(dir, name), frozen: true })));
      wave.forEach((name, i) => {
        built.add(name);
        const result = done[i];
        if (result !== undefined) results.set(name, result);
      });
    }
    assert.ok(widest > 1, "some wave builds more than one module at once");
    for (const name of EXAMPLES) {
      const result = results.get(name);
      assert.ok(result !== undefined, name);
      assert.equal(result.lockChanged, false, `${name}: schema.lock.json is stale; run pnpm build:examples`);
      assert.equal(
        readFileSync(result.manifestPath, "utf8"),
        readFileSync(join(SPEC, "examples", name, "dist/manifest.json"), "utf8"),
        `${name}: dist/manifest.json is stale; run pnpm build:examples`,
      );
      const committed = join(SPEC, "examples", name, "dist/logic.js");
      assert.equal(result.logicPath !== undefined, existsSync(committed), `${name}: dist/logic.js is stale; run pnpm build:examples`);
      if (result.logicPath !== undefined) {
        assert.equal(readFileSync(result.logicPath, "utf8"), readFileSync(committed, "utf8"), `${name}: dist/logic.js is stale; run pnpm build:examples`);
      }
    }
  });
});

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

test("a first build writes the lockfile; --frozen refuses to", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name"]) });
    await assert.rejects(() => build({ dir: root, frozen: true }), /ZN-M030: schema\.lock\.json of crm is out of date: new crm:lead/);
    const first = await build({ dir: root });
    assert.equal(first.lockChanged, true);
    assert.deepEqual(readJson(first.lockPath), first.lock);
    const second = await build({ dir: root, frozen: true });
    assert.equal(second.lockChanged, false);
  });
});

test("a rename needs a decision, and the decision keeps the stable id", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name", "fee"]) });
    await build({ dir: root });
    writeFileSync(join(root, "models/lead.ts"), MODEL_TS("crm:lead", ["name", "amount"]));
    await assert.rejects(() => build({ dir: root }), /ZN-M031: [^]*--rename crm:lead\.fee=crm:lead\.amount/);
    const args = parseArgs([root, "--rename", "crm:lead.fee=amount"]);
    assert.ok(args !== undefined);
    const result = await build({ dir: root, decisions: args.decisions });
    const fields = result.manifest.models?.[0]?.fields.map((field) => [field.name, field.stable_id]);
    assert.deepEqual(fields, [
      ["name", 1],
      ["amount", 2],
    ]);
  });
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
    // Run a probe directly under the sandbox flags: no import hook, no replaced globals.
    writeFileSync(
      join(dir, "probe.ts"),
      `const p = (globalThis as any).process;
const tries: Record<string, () => unknown> = {
  write: () => p.getBuiltinModule("node:fs").writeFileSync(${JSON.stringify(join(dir, "written"))}, "x"),
  readOutside: () => p.getBuiltinModule("node:fs").readFileSync("/etc/hostname"),
  childProcess: () => p.getBuiltinModule("node:child_process").execFileSync("true"),
  worker: () => new (p.getBuiltinModule("node:worker_threads").Worker)("1", { eval: true }),
  binding: () => p.binding("fs"),
  dns: () => p.getBuiltinModule("node:dns").promises.lookup("localhost"),
  connect: () => new Promise((resolve, reject) => {
    const socket = p.getBuiltinModule("node:net").connect(9, "127.0.0.1");
    socket.on("error", reject);
    socket.on("connect", resolve);
  }),
};
const out: Record<string, string> = {};
for (const [name, fn] of Object.entries(tries)) {
  try { await fn(); out[name] = "allowed"; } catch (e) { out[name] = (e as { code?: string }).code ?? String(e); }
}
p.stdout.write(JSON.stringify(out));
`,
    );
    const child = spawn(process.execPath, [...sandboxFlags(dir), join(dir, "probe.ts")], { cwd: dir, env: {}, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
    });
    child.stdin.end("");
    await new Promise<void>((resolve) => child.on("close", () => resolve()));
    assert.deepEqual(JSON.parse(out), {
      write: "ERR_ACCESS_DENIED",
      readOutside: "ERR_ACCESS_DENIED",
      childProcess: "ERR_ACCESS_DENIED",
      worker: "ERR_ACCESS_DENIED",
      binding: "ERR_ACCESS_DENIED",
      dns: "ERR_ACCESS_DENIED",
      connect: "ERR_ACCESS_DENIED",
    });
  });
});

test("module layout and cross-module rules are enforced", async () => {
  await withScratch(async (dir) => {
    const ext = `import { extendModel, f } from "@znova/sdk";\nexport const E = extendModel("contacts:contact", { fields: { x: f.int({ help: "x" }) } });\n`;
    const ref = `import { defineModel, f } from "@znova/sdk";\nexport const M = defineModel("crm:lead", { label: "L", help: "h", fields: { customer: f.ref({ help: "x", target: "contacts:contact" }) } });\n`;
    const param = `import { action, defineModel, f } from "@znova/sdk";\nexport const M = defineModel("crm:lead", { label: "L", help: "h", fields: { name: f.string({ help: "x", pii: false }) } }, { actions: [action({ name: "assign", label: "Assign", help: "Assigns", function: "assign", ai: "never", records: "one", params: { customer: f.ref({ help: "x", target: "contacts:contact" }) } })] });\n`;
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["no-module", { "models/lead.ts": MODEL_TS("crm:lead", ["name"]) }, /has no module\.ts/],
      ["bad-default", { "module.ts": "export default 1;\n" }, /module\.ts has no default export of a module definition/],
      ["file-name", { "module.ts": MODULE_TS("crm"), "models/leads.ts": MODEL_TS("crm:lead", ["name"]) }, /move it to models\/lead\.ts/],
      ["two-per-file", { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${MODEL_TS("crm:lead", ["name"])}export const N = M;\nexport const O = { ...M };\n` }, /exports 2 model definitions/],
      ["foreign-id", { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("sales:lead", ["name"]) }, /model sales:lead must be named crm:<entity>/],
      ["no-depends-ext", { "module.ts": MODULE_TS("crm"), "models/contacts_contact.ts": ext }, /extended model contacts:contact belongs to module contacts, which crm does not depend on/],
      ["no-depends-ref", { "module.ts": MODULE_TS("crm"), "models/lead.ts": ref }, /target of crm:lead\.customer contacts:contact belongs to module contacts/],
      ["no-depends-param", { "module.ts": MODULE_TS("crm"), "models/lead.ts": param }, /target of argument customer of action crm:lead\.assign contacts:contact belongs to module contacts, which crm does not depend on/],
    ];
    for (const [name, files, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name), files) }), message, name);
    }
    // A dependency must be built beside the module or on the module path; an extension needs its owner's lockfile.
    const lonely = writeModule(join(dir, "alone", "crm"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": ext });
    await assert.rejects(() => build({ dir: lonely }), /ZN-M121: module crm depends on contacts, which is neither among the folders being built nor built on the module path/);
    mkdirSync(join(dir, "alone", "contacts", "dist"), { recursive: true });
    writeFileSync(join(dir, "alone", "contacts", "dist", "manifest.json"), readFileSync(join(SPEC, "examples", "contacts", "dist", "manifest.json")));
    await assert.rejects(() => build({ dir: lonely }), /ZN-M035: no schema\.lock\.json for module contacts/);
    copyExample("contacts", dir);
    const nobody = ext.replace("contacts:contact", "contacts:nobody");
    const missing = writeModule(join(dir, "missing"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_nobody.ts": nobody });
    await assert.rejects(() => build({ dir: missing }), /ZN-M035: contacts:nobody is not a model in .*contacts\/schema\.lock\.json/);
    const viaPath = await build({ dir: lonely, modulePath: [dir] });
    assert.deepEqual(viaPath.lock.extensions, [{ module: "contacts", model: 1, target: "contacts:contact", fields: { x: 1 }, retired_fields: [] }]);
    const ok = writeModule(join(dir, "ok"), { "module.ts": MODULE_TS("crm", ["contacts"]), "models/contacts_contact.ts": ext, "models/lead.ts": ref });
    const result = await build({ dir: ok });
    assert.deepEqual(result.manifest.extensions?.[0]?.fields[0]?.stable_id, 1);
  });
});

test("zn-build arguments", () => {
  assert.equal(parseArgs(["--help"]), undefined);
  assert.match(HELP, /^usage: zn-build <module-dir>/);
  const args = parseArgs(["mod", "--rename", "crm:lead=crm:deal", "--rename", "crm:deal.fee=crm:deal.amount", "--retire", "crm:deal.notes", "--frozen"]);
  assert.deepEqual(args?.decisions.renames, new Map([["crm:lead", "crm:deal"], ["crm:deal.fee", "crm:deal.amount"]]));
  assert.deepEqual(args?.decisions.retires, new Set(["crm:deal.notes"]));
  assert.equal(args?.frozen, true);
  assert.equal(args?.rebuild, false);
  assert.equal(parseArgs(["a", "--rebuild"])?.rebuild, true);
  assert.throws(() => parseArgs([]), /no module folder given/);
  assert.deepEqual(parseArgs(["a", "--frozen", "b"])?.dirs, ["a", "b"]);
  assert.throws(() => parseArgs(["a", "--rename"]), /--rename needs a value/);
  assert.throws(() => parseArgs(["a", "--rename", "x"]), /is not OLD=NEW/);
  assert.throws(() => parseArgs(["a", "--rename", "crm:lead.fee=crm:deal.fee"]), /moves a field to another model/);
  assert.throws(() => parseArgs(["a", "--force"]), /unknown option --force/);
});

test("many folders build in dependency order, so a module never reads its dependency's stale manifest", async () => {
  await withScratch(async (dir) => {
    const [base, contacts, sales] = (["base", "contacts", "sales"] as const).map((name) => copyExample(name, dir));
    assert.ok(base !== undefined && contacts !== undefined && sales !== undefined);
    // The glue of sales lists the contact fields a compute does not read (a related record's absent
    // fields), from the built manifest of contacts: a new contact field changes the logic of sales.
    const model = join(contacts, "models/contact.ts");
    const anchor = '    website: f.url("Website")';
    assert.equal(readFileSync(model, "utf8").split(anchor).length, 2);
    writeFileSync(model, readFileSync(model, "utf8").replace(anchor, `    rank: f.int("Rank").help("Sort rank"),\n${anchor}`));
    const logic = join(sales, "dist/logic.js");
    // Built before its dependency, as one folder at a time in the wrong order would: the stale glue.
    await build({ dir: sales });
    assert.equal(readFileSync(logic, "utf8").includes('"rank"'), false, "sales built against the old contacts manifest");
    // Given dependents first, one build still writes contacts before sales.
    const written: string[] = [];
    const results = await buildMany({ dirs: [sales, contacts, base], onBuilt: (r) => written.push(r.manifest.module.name) });
    assert.match(glueData(readFileSync(logic, "utf8")), /"customer":\{"k":"ref","s":\{"credit_limit":\{"k":"decimal"\}\},"a":\[[^\]]*"rank"/);
    assert.deepEqual(written, ["base", "contacts", "sales"]);
    assert.deepEqual(
      results.map((r) => r.manifest.module.name),
      written,
    );
    // Folders that do not depend on each other keep the order given; in a diamond each module is written once.
    const [invoicing, bridge] = (["invoicing", "sales_invoicing"] as const).map((name) => copyExample(name, dir));
    assert.ok(invoicing !== undefined && bridge !== undefined);
    const independent = await buildMany({ dirs: [invoicing, sales, contacts, base], frozen: true });
    assert.deepEqual(
      independent.map((r) => r.manifest.module.name),
      ["base", "contacts", "invoicing", "sales"],
    );
    const diamond = await buildMany({ dirs: [bridge, invoicing, sales, contacts, base], frozen: true });
    assert.deepEqual(
      diamond.map((r) => r.manifest.module.name),
      ["base", "contacts", "sales", "invoicing", "sales_invoicing"],
    );
  });
});

test("a build of many folders refuses a cycle, a folder twice, one module twice and a missing dependency before writing", async () => {
  await withScratch(async (dir) => {
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one", ["two"]) });
    const two = writeModule(join(dir, "two"), { "module.ts": MODULE_TS("two", ["three"]) });
    const three = writeModule(join(dir, "three"), { "module.ts": MODULE_TS("three", ["one"]) });
    await assert.rejects(() => buildMany({ dirs: [one, two, three] }), /ZN-M120: the modules being built depend on each other in a cycle: one -> two -> three -> one/);
    await assert.rejects(() => buildMany({ dirs: [one, one] }), /ZN-M120: the module folder .*one is given twice/);
    const copy = writeModule(join(dir, "copies", "one"), { "module.ts": MODULE_TS("one") });
    await assert.rejects(() => buildMany({ dirs: [one, copy, two, three] }), /ZN-M120: .*one and .*one are both module one/);
    // `two` depends on `three`, which is neither given nor on the module path (`dir/three` is unbuilt).
    await assert.rejects(() => buildMany({ dirs: [one, two] }), /ZN-M121: module two depends on three, which is neither among the folders being built nor built on the module path/);
    for (const folder of [one, two, three]) assert.equal(existsSync(join(folder, "dist")), false, folder);
    assert.equal(existsSync(join(one, "schema.lock.json")), false);
    // --rename and --retire name one module's keys.
    const decisions = { renames: new Map([["one:a", "one:b"]]), retires: new Set<string>() };
    await assert.rejects(() => buildMany({ dirs: [one, two], decisions }), /ZN-M032: --rename and --retire apply to one module folder; got 2/);
    // A dependency counts as built on the module path with its lockfile alone.
    writeFileSync(join(three, "schema.lock.json"), `${JSON.stringify({ format: 1, models: {}, retired_models: [], extensions: [] }, null, 2)}\n`);
    const built = await buildMany({ dirs: [one, two] });
    assert.deepEqual(
      built.map((r) => r.manifest.module.name),
      ["two", "one"],
    );
  });
});

test("a module built in the run is read from its own folder, never from a copy on the dependent's module path", async () => {
  await withScratch(async (dir) => {
    // p1 holds the new base and contacts; p2 holds sales beside stale copies of both.
    const [base, contacts] = (["base", "contacts"] as const).map((name) => copyExample(name, join(dir, "p1")));
    const [staleBase, staleContacts, sales] = (["base", "contacts", "sales"] as const).map((name) => copyExample(name, join(dir, "p2")));
    assert.ok(base !== undefined && contacts !== undefined && staleBase !== undefined && staleContacts !== undefined && sales !== undefined);
    const model = join(contacts, "models/contact.ts");
    const anchor = '    website: f.url("Website")';
    assert.equal(readFileSync(model, "utf8").split(anchor).length, 2);
    writeFileSync(model, readFileSync(model, "utf8").replace(anchor, `    rank: f.int("Rank").help("Sort rank"),\n${anchor}`));
    // The stale copy of contacts on the module path of sales differs from what the run writes: refused.
    await assert.rejects(
      () => buildMany({ dirs: [sales, contacts, base] }),
      /ZN-M120: module contacts is built in this run at .*p1\/contacts\/dist\/manifest\.json, but the module path of .*p2\/sales also holds .*p2\/contacts\/dist\/manifest\.json, which differs from it/,
    );
    assert.equal(readFileSync(join(sales, "dist/logic.js"), "utf8").includes('"rank"'), false);
    // Without the copies, sales reads base and contacts from the run's own folders, outside its module path.
    rmSync(staleBase, { recursive: true, force: true });
    rmSync(staleContacts, { recursive: true, force: true });
    const results = await buildMany({ dirs: [sales, contacts, base] });
    assert.deepEqual(
      results.map((r) => r.manifest.module.name),
      ["base", "contacts", "sales"],
    );
    assert.match(glueData(readFileSync(join(sales, "dist/logic.js"), "utf8")), /"customer":\{"k":"ref","s":\{"credit_limit":\{"k":"decimal"\}\},"a":\[[^\]]*"rank"/);
  });
});

test("a build of many folders starts one parser for all of them", async () => {
  await withScratch(async (dir) => {
    const log = join(dir, "parser.log");
    const parser = new URL("./fixtures/shadow/count.ts", import.meta.url).pathname;
    const folder = (name: string, depends: readonly string[]): string =>
      writeModule(join(dir, name), { "module.ts": MODULE_TS(name, depends), "models/item.ts": MODEL_TS(`${name}:item`, ["name"]), "parser-log.ts": `// ${log}\n` });
    const dirs = [folder("one", []), folder("two", ["one"]), folder("three", ["one", "two"])];
    const results = await buildMany({ dirs, parser });
    assert.deepEqual(
      results.map((r) => r.manifest.module.name),
      ["one", "two", "three"],
    );
    assert.equal(readFileSync(log, "utf8"), "started\n");
    // One folder alone starts its own.
    await build({ dir: dirs[0] ?? "", parser });
    assert.equal(readFileSync(log, "utf8"), "started\nstarted\n");
  });
});

/** The JSON text the glue hands `__znRecords.frozenJson`: the shapes and formula trees, as written. */
function glueData(bundle: string): string {
  const literal = /__znRecords\.frozenJson\(("(?:[^"\\]|\\.)*")\)/.exec(bundle)?.[1];
  assert.ok(literal !== undefined, "the bundle holds the glue's data");
  return JSON.parse(literal) as string;
}
