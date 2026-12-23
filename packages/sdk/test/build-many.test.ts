// A build of many module folders (`build.ts` `buildMany`): dependency order, what it refuses before writing
// (ZN-M120, ZN-M121, ZN-M032), where a module built in the run is read from, and one parser for all.

import assert from "node:assert/strict";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { build, buildMany, copyExample, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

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
