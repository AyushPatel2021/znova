// The shipped data of every module in modules/ passes `checkData`, and `checkData` refuses each kind of
// bad file (fixtures in a scratch folder, so a checker that passed everything would fail here).

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { checkData, checkLoaded, type DataFile, type DataRecord, MAX_FILE_BYTES, renderDataFile } from "./data_check.ts";

test("shipped data of modules/ passes", async () => {
  assert.deepEqual(await checkData(import.meta.dirname), []);
});

// ── Fixtures ──

const LOGIC = [
  "export function codeUpper(batch) {",
  '  return batch.cols.code.flatMap((c, row) => (c !== null && c !== c.toUpperCase() ? [{ row, field: "code", message: `${c} is not upper case` }] : []));',
  "}",
  "export function levelOk(batch) {",
  '  return Array.from(batch.cols.level).flatMap((l, row) => (l > 10n ? [{ row, field: "level", message: `level ${l} is above 10` }] : []));',
  "}",
  "",
].join("\n");

const field = (name: string, type: object, extra: object = {}): object => ({ name, stable_id: 1, label: name, help: name, type, ...extra });
const text = (name: string, extra: object = {}): object => field(name, { kind: "string", max: 8 }, { pii: false, ...extra });
const ref = (name: string, target: string, extra: object = {}): object => field(name, { kind: "ref", target }, extra);
const model = (id: string, fields: readonly object[], extra: object = {}): object => ({ id, stable_id: 1, label: id, help: id, fields, ...extra });

interface Variant {
  readonly depends?: readonly string[];
  /** Extra constraints on shop:color. */
  readonly constraints?: readonly object[];
}

function manifest(variant: Variant): object {
  const depends = variant.depends ?? [];
  const color = [
    text("code", { required: true }),
    text("name", { required: true }),
    field("active", { kind: "bool" }, { default: true }),
    field("count", { kind: "int" }, { compute: { function: "codeUpper", depends: ["code"] } }),
    ref("best", "shop:shade"),
    field("level", { kind: "int" }),
    field("weight", { kind: "decimal", precision: 4, scale: 2 }),
    field("tone", { kind: "enum", values: [{ key: "warm", label: "Warm" }] }),
    field("since", { kind: "date" }, { pii: false }),
    field("at", { kind: "datetime" }, { pii: false }),
  ];
  return {
    format: 1,
    module: { name: "shop", version: "0.1.0", framework: "^0.1", label: "shop", summary: "shop", ...(depends.length > 0 ? { depends } : {}) },
    models: [
      model("shop:color", color, {
        constraints: [
          { kind: "unique", name: "code_unique", fields: ["code"], message: "Codes are unique" },
          { kind: "logic", name: "code_upper", function: "codeUpper", depends: ["code"], message: "Codes are upper case" },
          { kind: "logic", name: "level_ok", function: "levelOk", depends: ["level"], message: "Levels are at most 10" },
          ...(variant.constraints ?? []),
        ],
      }),
      model("shop:shade", [ref("color", "shop:color", { required: true }), text("name"), ref("parent", "shop:shade")]),
      model("shop:member", [text("login", { required: true }), field("grants", { kind: "ref_many", target: "shop:grant" })]),
      model("shop:grant", [text("key", { required: true })]),
    ],
    principal: { model: "shop:member", login: "login", active: "login", roles: "grants.key", company: "login", companies: "login" },
    logic: { file: "dist/logic.js", sha256: createHash("sha256").update(LOGIC, "utf8").digest("hex"), exports: ["codeUpper", "levelOk"], files: [{ path: "logic/color.ts", line: 1 }] },
  };
}

type Body = { model: string; records: DataRecord[] } | string;

const GOOD: Record<string, Body> = {
  "data/color.json": {
    model: "shop:color",
    records: [
      { key: "red", values: { code: "RED", name: "Red", level: 3, weight: "12.50", tone: "warm", since: "2026-01-31", at: "2026-01-31T10:00:00Z" } },
      { key: "blue", values: { code: "BLUE", name: "Blue", active: false } },
    ],
  },
  "data/shade.json": { model: "shop:shade", records: [{ key: "dark_red", values: { color: { $key: "shop.red" }, name: "Dark" } }, { key: "darker_red", values: { color: { $key: "shop.red" }, parent: { $key: "shop.dark_red" } } }] },
  "demo/shade.json": { model: "shop:shade", records: [{ key: "pale_blue", values: { color: { $key: "shop.blue" } } }] },
};

/** Findings for module `shop` holding GOOD with `change` applied (`null` removes a file; a path may leave `shop/`). */
async function findings(change: Record<string, Body | null> = {}, variant: Variant = {}, links: Record<string, string> = {}, extra: (shop: string) => void = () => {}): Promise<string[]> {
  const root = mkdtempSync(join(tmpdir(), "zn-data-test-"));
  try {
    for (const name of ["shop", "other"]) {
      mkdirSync(join(root, name, "dist"), { recursive: true });
      writeFileSync(join(root, name, "module.ts"), "");
    }
    writeFileSync(join(root, "shop", "dist", "manifest.json"), JSON.stringify(manifest(variant)));
    writeFileSync(join(root, "shop", "dist", "logic.js"), LOGIC);
    writeFileSync(join(root, "other", "dist", "manifest.json"), JSON.stringify({ format: 1, module: { name: "other", version: "0.1.0", framework: "^0.1", label: "o", summary: "o" } }));
    for (const [path, body] of Object.entries({ ...GOOD, ...change })) {
      if (body === null) continue;
      const file = join(root, "shop", path);
      mkdirSync(join(file, ".."), { recursive: true });
      writeFileSync(file, typeof body === "string" ? body : renderDataFile(body.model, body.records));
    }
    // Symbolic links (path inside shop/ -> target path inside shop/), made after the files.
    for (const [path, target] of Object.entries(links)) symlinkSync(join(root, "shop", target), join(root, "shop", path));
    extra(join(root, "shop"));
    return await checkData(root);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const colors = (...records: DataRecord[]): Body => ({ model: "shop:color", records });
const shades = (...records: DataRecord[]): Body => ({ model: "shop:shade", records });
const red = (values: Readonly<Record<string, unknown>>): DataRecord => ({ key: "red", values: { code: "RED", name: "Red", ...values } });

test("the good fixture passes", async () => {
  assert.deepEqual(await findings(), []);
});

test("checkData refuses each kind of bad data file", async () => {
  const cases: readonly [string, Record<string, Body | null>, RegExp, Variant?][] = [
    ["forward reference", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.red" }, parent: { $key: "shop.b" } } }, { key: "b", values: { color: { $key: "shop.red" } } }) }, /b comes later in the same file/],
    ["cycle between files", { "data/color.json": colors(red({ best: { $key: "shop.dark_red" } })) }, /reference each other in a cycle/],
    ["demo hides no data cycle", { "data/color.json": colors(red({ best: { $key: "shop.dark_red" } })), "demo/color.json": colors({ key: "green", values: { code: "GREEN", name: "Green" } }) }, /reference each other in a cycle/],
    [
      "demo cycle beside data files",
      {
        "demo/color.json": colors({ key: "green", values: { code: "GREEN", name: "Green", best: { $key: "shop.pale_green" } } }),
        "demo/shade.json": shades({ key: "pale_green", values: { color: { $key: "shop.green" } } }),
      },
      /reference each other in a cycle/,
    ],
    ["principal model", { "data/member.json": { model: "shop:member", records: [{ key: "a", values: { login: "a" } }] } }, /principal or its role model/],
    ["role model", { "data/grant.json": { model: "shop:grant", records: [{ key: "a", values: { key: "shop:user" } }] } }, /principal or its role model/],
    ["unknown field", { "data/color.json": colors(red({ shade: "x" })) }, /has no field shade/],
    ["system field", { "data/color.json": colors(red({ id: 4 })) }, /id is a system column/],
    ["computed field", { "data/color.json": colors(red({ count: 1 })) }, /count is computed or secret/],
    ["file named after another model", { "data/colors.json": colors(red({})) }, /holds shop:color; a module ships records of its own models only/],
    ["file name not snake_case", { "data/Color.json": colors(red({})) }, /data files are <entity>.json/],
    ["model the module lacks", { "data/thing.json": { model: "shop:thing", records: [] } }, /shop has no model shop:thing/],
    ["another module's model", { "data/other_thing.json": { model: "other:thing", records: [] } }, /own models only/],
    ["not JSON", { "data/color.json": "{" }, /not JSON/],
    ["$key outside depends", { "data/shade.json": shades({ key: "a", values: { color: { $key: "other.red" } } }) }, /other.red names neither this module nor one in its depends/],
    ["missing target", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.green" } } }) }, /shop.green is no shop:color record/],
    ["data into demo", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.red" }, parent: { $key: "shop.pale_blue" } } }) }, /shop.pale_blue is no shop:shade record in modules\/shop\/data$/],
    ["duplicate key", { "data/color.json": colors(red({}), { key: "red", values: { code: "ROSE", name: "Rose" } }) }, /key red appears twice/],
    ["key in data and demo", { "demo/color.json": colors({ key: "red", values: { code: "ROSE", name: "Rose" } }) }, /key red is also in modules\/shop\/data\/color.json/],
    ["unique broken", { "data/color.json": colors(red({}), { key: "rose", values: { code: "RED", name: "Rose" } }) }, /rose: breaks code_unique/],
    ["unique broken across data and demo", { "demo/color.json": colors({ key: "rose", values: { code: "RED", name: "Rose" } }) }, /demo\/color.json rose: breaks code_unique/],
    ["required missing", { "data/color.json": colors({ key: "red", values: { code: "RED" } }) }, /required name is missing/],
    ["required null", { "data/color.json": colors(red({ name: null })) }, /required name is null/],
    ["bool", { "data/color.json": colors(red({ active: "yes" })) }, /active: true or false/],
    ["int, not run by logic", { "data/color.json": colors(red({ level: 2.5 })) }, /level: a whole number/],
    ["decimal", { "data/color.json": colors(red({ weight: 12.5 })) }, /weight: a decimal string/],
    ["decimal fit", { "data/color.json": colors(red({ weight: "123.4" })) }, /123.4 does not fit decimal\(4, 2\)/],
    ["decimal scale", { "data/color.json": colors(red({ weight: "1.234" })) }, /1.234 does not fit decimal\(4, 2\)/],
    ["enum", { "data/color.json": colors(red({ tone: "cold" })) }, /tone: one of warm/],
    ["date", { "data/color.json": colors(red({ since: "31/01/2026" })) }, /since: an ISO date/],
    ["datetime", { "data/color.json": colors(red({ at: "2026-01-31T10:00" })) }, /at: an ISO date-time with an offset/],
    ["too long", { "data/color.json": colors(red({ code: "REDREDRED" })) }, /code: longer than 8 characters/],
    ["bad key", { "data/color.json": colors({ key: "Red", values: { code: "RED", name: "Red" } }) }, /key "Red" is not snake_case/],
    ["logic constraint", { "data/color.json": colors(red({ code: "Red" })) }, /red: breaks code_upper: Red is not upper case/],
    ["logic constraint on an int", { "data/color.json": colors(red({ level: 11 })) }, /red: breaks level_ok: level 11 is above 10/],
    ["constraint it cannot batch", {}, /constraint best_named depends on best.name, which modules\/data_check.ts cannot build a batch for/, { constraints: [{ kind: "logic", name: "best_named", function: "codeUpper", depends: ["best.name"], message: "m" }] }],
    ["function not exported", {}, /missingFunction is not exported by dist\/logic.js/, { constraints: [{ kind: "logic", name: "gone", function: "missingFunction", depends: ["code"], message: "m" }] }],
    ["layout", { "data/color.json": JSON.stringify({ format: 1, ...(colors(red({})) as object) }, null, 2) }, /not in the canonical layout/],
    ["shape", { "data/color.json": '{"format": 2, "model": "shop:color", "records": []}\n' }, /a data file is/],
    ["stale bundle", { "dist/logic.js": `${LOGIC}\n` }, /does not match the manifest's sha256/],
    ["module not built", { "../ghost/module.ts": "" }, /modules\/ghost: not built/],
  ];
  for (const [name, change, expected, variant] of cases) {
    const found = await findings(change, variant);
    assert.ok(
      found.some((f) => expected.test(f)),
      `${name}: expected ${String(expected)} in ${JSON.stringify(found)}`,
    );
  }
});

test("a reference into a module listed in depends passes the visibility check", async () => {
  const found = await findings({ "data/shade.json": shades({ key: "a", values: { color: { $key: "other.red" } } }) }, { depends: ["other"] });
  assert.deepEqual(found, ["modules/shop/data/shade.json a: other.red is no shop:color record in modules/other/data"]);
});

// ── Module base: one base unit per unit category (SDK-12) ──

interface UnitValues {
  readonly category: { readonly $key: string };
  readonly factor: string;
  readonly base?: boolean;
}

test("base ships exactly one base unit per unit category, with the factor 1", () => {
  const read = <V>(file: string): { records: { key: string; values: V }[] } => JSON.parse(readFileSync(join(import.meta.dirname, "base", "data", file), "utf8")) as never;
  const categories = read<object>("unit_category.json").records.map((r) => `base.${r.key}`);
  const units = read<UnitValues>("unit.json").records;
  for (const category of categories) {
    const bases = units.filter((u) => u.values.category.$key === category && u.values.base === true);
    assert.equal(bases.length, 1, `${category} has ${String(bases.length)} base units`);
    assert.equal(bases[0]?.values.factor, "1", `the base unit of ${category}`);
  }
  // Every unit belongs to a shipped category, so no base unit sits outside the loop above.
  for (const unit of units) assert.ok(categories.includes(unit.values.category.$key), unit.key);
});

test("a symlinked data file is refused like a regular one is accepted", async () => {
  assert.deepEqual(await findings(), []);
  const linked = await findings({ "data/color.json": null }, {}, { "data/color.json": "demo/shade.json" });
  assert.ok(linked.some((e) => /data\/color\.json: ZN-M076: a data file must be a regular file/.test(e)), linked.join("\n"));
});

test("a symlinked data folder and a non-regular entry are refused", async () => {
  const folder = await findings({ "data/color.json": null, "data/shade.json": null }, {}, { data: "demo" });
  assert.ok(folder.some((e) => /modules\/shop\/data: ZN-M076: a data folder must be a regular folder/.test(e)), folder.join("\n"));
  const dangling = await findings({ "data/color.json": null, "data/shade.json": null }, {}, { data: "nowhere" });
  assert.ok(dangling.some((e) => /modules\/shop\/data: ZN-M076/.test(e)), dangling.join("\n"));
  const dir = await findings({}, {}, {}, (shop: string): void => {
    mkdirSync(join(shop, "data", "x.json"), { recursive: true });
  });
  assert.ok(dir.some((e) => /data\/x\.json: ZN-M076/.test(e)), dir.join("\n"));
  const fifo = await findings({}, {}, {}, (shop: string): void => {
    execFileSync("mkfifo", [join(shop, "data", "y.json")], { encoding: "utf8" });
  });
  assert.ok(fifo.some((e) => /data\/y\.json: ZN-M076/.test(e)), fifo.join("\n"));
});

test("a linked module.ts, manifest or logic bundle is refused", async () => {
  const swap = (path: string) => (shop: string): void => {
    rmSync(join(shop, path), { force: true });
    symlinkSync(join(shop, "..", "other", "module.ts"), join(shop, path));
  };
  const module = await findings({}, {}, {}, swap("module.ts"));
  assert.ok(module.some((e) => /modules\/shop\/module\.ts: ZN-M076/.test(e)), module.join("\n"));
  const manifest = await findings({}, {}, {}, swap("dist/manifest.json"));
  assert.ok(manifest.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M076/.test(e)), manifest.join("\n"));
  const logic = await findings({}, {}, {}, swap("dist/logic.js"));
  assert.ok(logic.some((e) => /modules\/shop\/dist\/logic\.js: ZN-M076/.test(e)), logic.join("\n"));
  const dist = await findings({}, {}, {}, (shop: string): void => {
    renameSync(join(shop, "dist"), join(shop, "built"));
    symlinkSync(join(shop, "built"), join(shop, "dist"));
  });
  assert.ok(dist.some((e) => /modules\/shop\/dist: ZN-M076/.test(e)), dist.join("\n"));
});

test("a missing logic bundle is named, and a dist that is a file is refused", async () => {
  const missing = await findings({}, {}, {}, (shop: string): void => {
    rmSync(join(shop, "dist", "logic.js"), { recursive: true, force: true });
  });
  assert.ok(missing.some((e) => /modules\/shop\/dist\/logic\.js: is missing \(rebuild\)/.test(e)), missing.join("\n"));
  const file = await findings({}, {}, {}, (shop: string): void => {
    rmSync(join(shop, "dist"), { recursive: true, force: true });
    writeFileSync(join(shop, "dist"), "");
  });
  assert.ok(file.some((e) => /modules\/shop\/dist: ZN-M076/.test(e)), file.join("\n"));
});

test("a stale or linked logic bundle is reported and never run", async () => {
  const marker = globalThis as { znDataCheckRan?: boolean };
  const bad = { "data/color.json": colors(red({ code: "Red" })) };
  const stale = await findings(bad, {}, {}, (shop: string): void => {
    writeFileSync(join(shop, "dist", "logic.js"), `${LOGIC}\nglobalThis.znDataCheckRan = true;\n`);
  });
  assert.ok(stale.some((e) => /dist\/logic\.js: does not match the manifest's sha256/.test(e)), stale.join("\n"));
  const linked = await findings(bad, {}, {}, (shop: string): void => {
    writeFileSync(join(shop, "elsewhere.js"), `${LOGIC}\nglobalThis.znDataCheckRan = true;\n`);
    rmSync(join(shop, "dist", "logic.js"), { recursive: true, force: true });
    symlinkSync(join(shop, "elsewhere.js"), join(shop, "dist", "logic.js"));
  });
  assert.ok(linked.some((e) => /dist\/logic\.js: ZN-M076/.test(e)), linked.join("\n"));
  assert.equal(marker.znDataCheckRan, undefined);
  for (const found of [stale, linked]) assert.ok(!found.some((e) => /breaks code_upper/.test(e)), found.join("\n"));
  // The happy path still runs the checked bundle: the same data's violation is found.
  const good = await findings(bad);
  assert.ok(good.some((e) => /red: breaks code_upper: Red is not upper case/.test(e)), good.join("\n"));
});

test("a bundle that throws while loading is a finding, not a crash", async () => {
  const thrown = await findings({ "data/color.json": colors(red({ code: "Red" })) }, {}, {}, (shop: string): void => {
    const text = `throw new Error("boom");\n${LOGIC}`;
    writeFileSync(join(shop, "dist", "logic.js"), text);
    const path = join(shop, "dist", "manifest.json");
    const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { sha256: string } };
    built.logic.sha256 = createHash("sha256").update(text, "utf8").digest("hex");
    writeFileSync(path, JSON.stringify(built));
  });
  assert.equal(thrown.filter((e) => /dist\/logic\.js: cannot be loaded \(boom\)/.test(e)).length, 1, thrown.join("\n"));
});

// ── Limits and linear work (rule 18) ──

test("a manifest that is not JSON, or a logic.file that leaves dist/, is a finding, not a crash", async () => {
  const garbage = await findings({}, {}, {}, (shop: string): void => {
    writeFileSync(join(shop, "dist", "manifest.json"), "{");
  });
  assert.ok(garbage.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M076: not a JSON manifest/.test(e)), garbage.join("\n"));
  const notObject = await findings({}, {}, {}, (shop: string): void => {
    writeFileSync(join(shop, "dist", "manifest.json"), "null");
  });
  assert.ok(notObject.some((e) => /not a JSON manifest/.test(e)), notObject.join("\n"));
  for (const file of ["../module.ts", "dist/../module.ts", "/etc/hostname", "dist", "", "dist/", "dist/.", "dist/..", "dist/sub/logic.js", "./dist/logic.js", "dist/other.js", "dist/logic.js\u0000", "dist/logic.js/"]) {
    const escaped = await findings({}, {}, {}, (shop: string): void => {
      const path = join(shop, "dist", "manifest.json");
      const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { file: string } };
      built.logic.file = file;
      writeFileSync(path, JSON.stringify(built));
    });
    assert.ok(escaped.some((e) => /ZN-M076: logic\.file .* is not dist\/logic\.js, the one bundle file the build writes/.test(e)), `${JSON.stringify(file)}: ${escaped.join("\n")}`);
  }
});

test("a file over the byte limit is refused with ZN-M095 and never read", async () => {
  const big = (path: string) => (shop: string): void => writeFileSync(join(shop, path), new Uint8Array(MAX_FILE_BYTES + 1));
  const data = await findings({}, {}, {}, big("data/color.json"));
  assert.ok(data.some((e) => /modules\/shop\/data\/color\.json: ZN-M095: the file is larger than 33554432 bytes/.test(e)), data.join("\n"));
  const manifest = await findings({}, {}, {}, big("dist/manifest.json"));
  assert.ok(manifest.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M095: the file is larger than 33554432 bytes/.test(e)), manifest.join("\n"));
  const bundle = await findings({}, {}, {}, big("dist/logic.js"));
  assert.ok(bundle.some((e) => /modules\/shop\/dist\/logic\.js: ZN-M095: the file is larger than 33554432 bytes/.test(e)), bundle.join("\n"));
  // At the limit exactly, a file is read (and fails on its own content, not the size).
  const at = await findings({}, {}, {}, (shop: string): void => writeFileSync(join(shop, "data", "color.json"), new Uint8Array(MAX_FILE_BYTES)));
  assert.ok(!at.some((e) => /ZN-M095/.test(e)), at.join("\n"));
});

test("references, unique keys and load order do linear work: no key is searched for by scanning", () => {
  const n = 20_000;
  let reads = 0;
  const record = (key: string, values: Record<string, unknown>): DataRecord => ({
    get key(): string {
      reads += 1;
      return key;
    },
    values,
  });
  const ids = Array.from({ length: n }, (_, i) => `k${String(i)}`);
  const model = (id: string, fields: object[]): never => ({ id, fields, constraints: [{ kind: "unique", name: "u", fields: ["name"], message: "m" }] }) as never;
  const colorModel = model("shop:color", [{ name: "name", type: { kind: "string" } }]);
  const shadeModel = model("shop:shade", [{ name: "name", type: { kind: "string" } }, { name: "color", type: { kind: "ref", target: "shop:color" } }, { name: "parent", type: { kind: "ref", target: "shop:shade" } }]);
  const file = (kind: string, name: string, m: never, records: DataRecord[]): DataFile => ({ module: "shop", kind, where: `modules/shop/${kind}/${name}.json`, model: m, records, clean: true });
  const files = [
    file("data", "color", colorModel, ids.map((k, i) => record(k, { name: `c${String(i)}` }))),
    file("data", "shade", shadeModel, ids.map((k, i) => record(`s${k}`, { name: `s${String(i)}`, color: { $key: `shop.${k}` }, ...(i > 0 ? { parent: { $key: `shop.s${ids[i - 1] ?? ""}` } } : {}) }))),
    file("demo", "shade", shadeModel, ids.map((k, i) => record(`d${k}`, { name: `d${String(i)}`, color: { $key: `shop.${k}` }, parent: { $key: `shop.s${k}` } }))),
  ];
  const errors: string[] = [];
  checkLoaded(files, new Map([["shop", { format: 1, module: { name: "shop" } } as never]]), errors);
  assert.deepEqual(errors, []);
  // Each key is read to build an index and once more in the unique pass and the order pass: a small constant per record.
  assert.ok(reads <= 8 * 3 * n, `${String(reads)} key reads for ${String(3 * n)} records`);
});

test("a logic.file through a symlinked folder inside dist/ is refused, never followed", async () => {
  // O_NOFOLLOW guards only the last component: a linked subfolder holding a matching bundle would be read (review 2026-12-21).
  const marker = globalThis as { znDataCheckLinkedRan?: boolean };
  const text = `${LOGIC}\nglobalThis.znDataCheckLinkedRan = true;\n`;
  const linked = await findings({ "data/color.json": colors(red({ code: "Red" })) }, {}, {}, (shop: string): void => {
    mkdirSync(join(shop, "elsewhere"), { recursive: true });
    writeFileSync(join(shop, "elsewhere", "logic.js"), text);
    symlinkSync(join(shop, "elsewhere"), join(shop, "dist", "sub"));
    const path = join(shop, "dist", "manifest.json");
    const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { file: string; sha256: string } };
    built.logic.file = "dist/sub/logic.js";
    built.logic.sha256 = createHash("sha256").update(text, "utf8").digest("hex");
    writeFileSync(path, JSON.stringify(built));
  });
  assert.ok(linked.some((e) => /ZN-M076: logic\.file "dist\/sub\/logic\.js" is not dist\/logic\.js, the one bundle file the build writes/.test(e)), linked.join("\n"));
  assert.equal(marker.znDataCheckLinkedRan, undefined);
  assert.ok(!linked.some((e) => /breaks code_upper/.test(e)), linked.join("\n"));
});

test("a symlinked module folder is refused, never followed", async () => {
  // Every later check lstats a path below modules/<name>: a linked module folder would carry them all elsewhere (review 2026-12-22).
  const linked = await findings({}, {}, {}, (shop: string): void => {
    mkdirSync(join(shop, "..", "stash"), { recursive: true });
    renameSync(shop, join(shop, "..", "stash", "shop"));
    symlinkSync(join(shop, "..", "stash", "shop"), shop);
  });
  assert.deepEqual(linked, ["modules/shop: ZN-M076: a symbolic link under modules/ is refused: a module must be a real folder"]);
  // A file beside the modules (a test or a config file) is still no module and no finding.
  assert.deepEqual(await findings({}, {}, {}, (shop: string): void => writeFileSync(join(shop, "..", "notes.ts"), "")), []);
});
