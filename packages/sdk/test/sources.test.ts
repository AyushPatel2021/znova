// `dist/sources.json` (`sources.ts`): the source positions of a module's declarations joined to its manifest.
// Exact places on the sales example, coverage of every named node of every built manifest, the same bytes
// whatever order the positions come in, module-relative paths only, the build cache, ZN-M205 and the schema.

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { SchemaSet } from "../src/json-schema.ts";
import type { ManifestJson } from "../src/manifest.ts";
import { readSources } from "../src/shadow.ts";
import { checkSources, namedPointers, NO_SOURCE, SECTIONS, SOURCE_FILE, SOURCES_FILE, sourcesJson, sourcesOf } from "../src/sources.ts";
import { build, EXAMPLES, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

/** Every committed module build: the examples, the modules and each version of the upgrade fixture. */
const BUILT: readonly string[] = [
  ...EXAMPLES.map((name) => join(SPEC, "examples", name)),
  ...readdirSync(join(REPO, "modules"))
    .map((name) => join(REPO, "modules", name))
    .filter((dir) => existsSync(join(dir, "dist", "manifest.json"))),
  ...readdirSync(join(SPEC, "upgrade", "fixture")).map((version) => join(SPEC, "upgrade", "fixture", version, "upgrade_fixture")),
];

interface Table {
  readonly format: number;
  readonly files: readonly string[];
  readonly at: Readonly<Record<string, readonly [number, number, number]>>;
}

function tableOf(dir: string): Table {
  return readJson(join(dir, SOURCES_FILE)) as Table;
}

function manifestOf(dir: string): ManifestJson {
  return readJson(join(dir, "dist", "manifest.json")) as ManifestJson;
}

interface Place {
  readonly file: string;
  readonly line: number;
  readonly column: number;
}

/** The place of `pointer` by its longest prefix with an entry, as a reader looks it up. */
function placeOf(table: Table, pointer: string): Place | undefined {
  for (let at = pointer; ; at = at.slice(0, at.lastIndexOf("/"))) {
    const entry = table.at[at];
    if (entry !== undefined) return { file: table.files[entry[0]] ?? "", line: entry[1], column: entry[2] };
    if (at === "") return undefined;
  }
}

/** Where `needle` starts in the module file `file` of `dir`, which holds it once. */
function sourceOf(dir: string, file: string, needle: string): Place {
  const text = readFileSync(join(dir, file), "utf8");
  const at = text.indexOf(needle);
  assert.ok(at >= 0 && text.indexOf(needle, at + 1) < 0, `${needle} occurs once in ${file}`);
  const before = text.slice(0, at);
  return { file, line: before.split("\n").length, column: at - (before.lastIndexOf("\n") + 1) + 1 };
}

/** Every pointer of `value`, in document order. */
function pointersOf(value: unknown, pointer = ""): string[] {
  const below = Array.isArray(value)
    ? (value as readonly unknown[]).flatMap((item, i) => pointersOf(item, `${pointer}/${String(i)}`))
    : typeof value === "object" && value !== null
      ? Object.entries(value).flatMap(([key, item]) => pointersOf(item, `${pointer}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`))
      : [];
  return [pointer, ...below];
}

/** The module files of `dir` a definer may declare in, read as the check of the module files reads them. */
async function positionsOf(dir: string): Promise<Awaited<ReturnType<typeof readSources>>["positions"]> {
  const files = ["module.ts", "roles.ts", ...readdirSync(join(dir, "models")).map((name) => `models/${name}`)].filter((file) => file.endsWith(".ts") && !file.endsWith(".test.ts") && existsSync(join(dir, file)));
  const read = await readSources(new Map(files.map((file) => [file, readFileSync(join(dir, file), "utf8")])));
  return read.positions;
}

test("the sales example: the model, a field, a compute, a check, an action, an access entry, a rule, an extension, the roles and the module at their keys", () => {
  const sales = join(SPEC, "examples", "sales");
  const manifest = manifestOf(sales);
  const table = tableOf(sales);
  const models = manifest.models ?? [];
  const order = models.findIndex((m) => m.id === "sales:order");
  const fields = models[order]?.fields ?? [];
  const field = (name: string): number => fields.findIndex((f) => f.name === name);
  const at = (pointer: string): Place | undefined => placeOf(table, pointer);
  const model = `/models/${String(order)}`;
  const file = "models/order.ts";
  const called = sourceOf(sales, file, 'model("sales:order"');
  assert.deepEqual(at(model), { ...called, column: called.column + "model(".length });
  assert.deepEqual(at(`${model}/fields/${String(field("customer"))}`), sourceOf(sales, file, "customer: f.ref"));
  assert.deepEqual(at(`${model}/fields/${String(field("total"))}/compute`), sourceOf(sales, file, "total: { formula"));
  assert.deepEqual(at(`${model}/fields/${String(field("quoted_on"))}/default_function`), sourceOf(sales, file, "quoted_on: { get"));
  const constraint = models[order]?.constraints?.findIndex((c) => c.name === "within_credit_limit") ?? -1;
  assert.deepEqual(at(`${model}/constraints/${String(constraint)}`), sourceOf(sales, file, "within_credit_limit: {"));
  const action = models[order]?.actions?.findIndex((a) => a.name === "confirm") ?? -1;
  assert.deepEqual(at(`${model}/actions/${String(action)}`), sourceOf(sales, file, "confirm: {"));
  const access = manifest.access?.findIndex((a) => a.model === "sales:order" && a.role === "sales:user") ?? -1;
  assert.deepEqual(at(`/access/${String(access)}`), sourceOf(sales, file, 'user: ["read"'));
  const rule = manifest.rules?.findIndex((r) => r.name === "own_orders") ?? -1;
  assert.deepEqual(at(`/rules/${String(rule)}`), sourceOf(sales, file, "own_orders:"));
  const extension = manifest.extensions?.findIndex((e) => e.target === "contacts:contact") ?? -1;
  assert.deepEqual(at(`/extensions/${String(extension)}`), sourceOf(sales, "models/contacts_contact.ts", '"contacts:contact"'));
  const roles = manifest.roles ?? [];
  assert.deepEqual(at(`/roles/${String(roles.findIndex((r) => r.id === "sales:user"))}`), sourceOf(sales, "roles.ts", "user: {"));
  assert.deepEqual(at(`/roles/${String(roles.findIndex((r) => r.id === "sales:manager"))}`), sourceOf(sales, "roles.ts", "manager: {"));
  const opened = sourceOf(sales, "module.ts", "defineModule({");
  assert.deepEqual(at("/module"), { ...opened, column: opened.column + "defineModule(".length });
  assert.deepEqual(at("/module/name"), sourceOf(sales, "module.ts", 'name: "sales"'));
  // A pointer below the last recorded key (the field's type) is answered by the nearest recorded parent.
  assert.deepEqual(at(`${model}/fields/${String(field("customer"))}/type/target`), sourceOf(sales, file, "customer: f.ref"));
});

test("every named node of every built manifest has a position, and every section is mapped or has a reason", () => {
  for (const [key, why] of [...SECTIONS, ...NO_SOURCE]) assert.ok(why.trim() !== "", `${key} has a reason`);
  for (const key of SECTIONS.keys()) assert.equal(NO_SOURCE.has(key), false, `${key} is in one table`);
  assert.ok(BUILT.length >= 9, "the examples, the modules and the upgrade fixture's versions");
  for (const dir of BUILT) {
    const manifest = manifestOf(dir);
    const table = tableOf(dir);
    for (const key of Object.keys(manifest)) {
      assert.ok(SECTIONS.has(key) || NO_SOURCE.has(key), `${dir}: the manifest section ${key} has no source mapping; add it to SECTIONS (sources.ts) or to NO_SOURCE with a reason`);
    }
    const named = namedPointers(manifest);
    assert.ok(named.length > 1, `${dir} has named nodes`);
    for (const pointer of named) assert.ok(table.at[pointer] !== undefined, `${dir}: ${pointer} has no entry in ${SOURCES_FILE}`);
  }
});

test("the same positions give the same bytes in any order, entries in manifest document order", async () => {
  const sales = join(SPEC, "examples", "sales");
  const manifest = manifestOf(sales);
  const committed = readFileSync(join(sales, SOURCES_FILE), "utf8");
  const positions = await positionsOf(sales);
  assert.equal(sourcesJson(sourcesOf(manifest, positions)), committed, "the join of the parser's positions is the committed file");
  const shuffled = { lines: positions.lines, found: [...positions.found].reverse().map(([file, list]) => [file, [...list].reverse()] as const) };
  assert.equal(sourcesJson(sourcesOf(manifest, shuffled)), committed, "files and positions in another order");
  const order = new Map(pointersOf(manifest).map((pointer, i) => [pointer, i]));
  const listed = Object.keys(tableOf(sales).at).map((pointer) => order.get(pointer) ?? -1);
  assert.deepEqual(
    listed,
    [...listed].sort((a, b) => a - b),
    "in document order",
  );
  assert.ok(!listed.includes(-1), "every pointer is one of the manifest");
  // The fields come before the model's order in the manifest, though `order` is written above them.
  assert.ok((order.get("/models/0/fields") ?? 0) < (order.get("/models/0/order") ?? 0));
  assert.ok(Object.keys(tableOf(sales).at).indexOf("/models/0/fields") < Object.keys(tableOf(sales).at).indexOf("/models/0/order"));
});

test("the file holds module-relative paths only, never the private copy's folder, and a reused module never shows a stale or missing file", async () => {
  await withScratch(async (dir) => {
    const canary = "zn-canary-c1-folder";
    const root = writeModule(join(dir, canary, "shop"), {
      "module.ts": MODULE_TS("shop"),
      "models/item.ts": 'import { f, model } from "@znova/sdk";\nexport const Item = model("shop:item", { label: "Item", help: "A thing sold", fields: { code: f.string("Code").help("Code of the item").pii(false) } });\n',
    });
    const cache = join(dir, "cache");
    const first = await build({ dir: root, cache });
    assert.equal(first.reused, false);
    assert.equal(first.sourcesPath, join(root, SOURCES_FILE));
    const text = readFileSync(join(root, SOURCES_FILE), "utf8");
    assert.ok(!text.includes(canary) && !text.includes(tmpdir()) && !text.includes(dir), "no folder of the machine");
    const table = JSON.parse(text) as Table;
    assert.deepEqual(table.files, ["models/item.ts", "module.ts"]);
    for (const file of table.files) assert.match(file, SOURCE_FILE);
    assert.ok(table.at["/models/0/fields/0"] !== undefined && table.at["/module/name"] !== undefined);
    // The first build wrote the lockfile, so only the second is stamped.
    assert.equal((await build({ dir: root, cache })).reused, false);
    const again = await build({ dir: root, cache });
    assert.equal(again.reused, true);
    assert.equal(again.sourcesPath, join(root, SOURCES_FILE), "a reused module reports its file too");
    // Edited or removed after the build: the module is built again and the file is what the build writes.
    writeFileSync(join(root, SOURCES_FILE), text.replace('"format": 1', '"format": 1 '));
    assert.equal((await build({ dir: root, cache })).reused, false, "an edited file is built again");
    assert.equal(readFileSync(join(root, SOURCES_FILE), "utf8"), text);
    rmSync(join(root, SOURCES_FILE), { force: true });
    assert.equal((await build({ dir: root, cache })).reused, false, "a removed file is built again");
    assert.equal(readFileSync(join(root, SOURCES_FILE), "utf8"), text);
    assert.equal((await build({ dir: root, cache })).reused, true);
  });
});

test("a position the build cannot trust refuses the build (ZN-M205); one outside the definers' files declares nothing", () => {
  const manifest = manifestOf(join(SPEC, "examples", "sales"));
  const module = { path: ["module"], line: 3, column: 29 };
  const nine = Array.from({ length: 9 }, () => 40);
  assert.throws(() => sourcesOf(manifest, { lines: new Map([["module.ts", [40, 40]]]), found: [["module.ts", [module]]] }), /ZN-M205: .*puts module at line 3 of module\.ts, which has 2 lines/);
  assert.throws(
    () => sourcesOf(manifest, { lines: new Map([["module.ts", [40, 40, 28]]]), found: [["module.ts", [module]]] }),
    /ZN-M205: .*puts module at column 29 of line 3 of module\.ts, which is 28 UTF-16 code units long/,
    "a column past its line's end",
  );
  assert.deepEqual(sourcesOf(manifest, { lines: new Map([["module.ts", [40, 40, 29]]]), found: [["module.ts", [module]]] }).at, [["/module", 0, 3, 29]], "the line's last code unit is on it");
  assert.throws(() => sourcesOf(manifest, { lines: new Map(), found: [["module.ts", [module]]] }), /ZN-M205: .*names module\.ts, which the check of the module files did not read/);
  const model = { path: ["model", "sales:order"], line: 1, column: 1 };
  const elsewhere = sourcesOf(manifest, {
    lines: new Map([
      ["generators/order.ts", nine],
      ["module.ts", nine],
      ["lib/helpers.ts", nine],
    ]),
    found: [
      ["generators/order.ts", [model]],
      ["module.ts", [model]],
      ["lib/helpers.ts", [model]],
    ],
  });
  assert.deepEqual(elsewhere, { files: [], at: [] }, "model() is read from models/ only");
  const kept = sourcesOf(manifest, { lines: new Map([["module.ts", nine]]), found: [["module.ts", [module, { ...module, line: 5 }]]] });
  assert.deepEqual(kept, { files: ["module.ts"], at: [["/module", 0, 3, 29]] }, "of two positions for one node, the first is kept");
});

test("every written file matches spec/sources.schema.json, whose SDK copy is byte-identical; the build checks what it writes", () => {
  const spec = readFileSync(join(SPEC, "sources.schema.json"), "utf8");
  assert.equal(readFileSync(join(REPO, "packages", "sdk", "schema", "sources.schema.json"), "utf8"), spec);
  const schemas = new SchemaSet(SPEC);
  for (const dir of BUILT) {
    const text = readFileSync(join(dir, SOURCES_FILE), "utf8");
    assert.deepEqual(schemas.validate("sources.schema.json", JSON.parse(text)), [], dir);
    checkSources(text);
  }
  assert.throws(() => checkSources(sourcesJson({ files: ["/tmp/copy/module.ts"], at: [["/module", 0, 1, 1]] })), /ZN-M205: .*does not match @znova\/sdk\/sources\.schema\.json/);
  assert.throws(() => checkSources(sourcesJson({ files: ["../module.ts"], at: [["/module", 0, 1, 1]] })), /ZN-M205/);
  assert.throws(() => checkSources(sourcesJson({ files: ["module.ts"], at: [["/module", 0, 0, 1]] })), /ZN-M205/);
});
