// zn-build's volume generators (decisions 7.26 part 5, "As built (DD4, the zn-build half)"): `generators/*.ts` evaluated in
// the sandbox, read back and checked by the parent (`readGenerators`, `requireGeneratorFiles`), and written to
// `dist/generators.json` outside the manifest, one entry per definition sorted by file; none without generators; the
// build cache's stamp covers the file; the refusals carry ZN-E505 (a recipe) and ZN-E509 (a definition).

import assert from "node:assert/strict";
import { existsSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { toJson } from "../src/build.ts";
import { CODES, DefinitionError } from "../src/errors.ts";
import { recipe } from "../src/generate-recipe.ts";
import { extendGenerator, generator, generatorFile, GENERATORS_FILE, readGenerators } from "../src/generator.ts";
import { requireGeneratorFiles } from "../src/load.ts";
import { sentence } from "../src/emit.ts";
import { build, buildMany, copyExample, EXAMPLES, MODEL_TS, MODULE_TS, SPEC, withScratch, writeModule } from "./helpers.ts";

const coded = (code: string, message: RegExp) => (error: unknown) => error instanceof DefinitionError && error.code === code && message.test(error.message);

/** An extension file of `target` adding string fields. */
const EXTEND_TS = (target: string, fields: readonly string[]): string =>
  `import { extend, f } from "@znova/sdk";\nexport const E = extend(${JSON.stringify(target)}, { fields: { ${fields.map((n) => `${n}: f.string(${JSON.stringify(sentence(n))}).help("x").pii(false)`).join(", ")} } });\n`;

/** A module `own` with model `own:item` (and `own:tag`), and a module `ext` that extends `own:item`. */
function ownAndExt(dir: string, ownFiles: Readonly<Record<string, string>> = {}, extFiles: Readonly<Record<string, string>> = {}): { own: string; ext: string } {
  const own = writeModule(join(dir, "own"), { "module.ts": MODULE_TS("own"), "models/item.ts": MODEL_TS("own:item", ["name", "code"]), "models/tag.ts": MODEL_TS("own:tag", ["name"]), ...ownFiles });
  const ext = writeModule(join(dir, "ext"), { "module.ts": MODULE_TS("ext", ["own"]), "models/own_item.ts": EXTEND_TS("own:item", ["note"]), ...extFiles });
  return { own, ext };
}

const ITEM_GENERATOR = `import { generator, recipe } from "@znova/sdk";
export const Items = generator("own:item", { fields: { name: recipe.fake("company"), code: recipe.pattern("IT-{n:5}") }, trashed: 0.05 });
`;
const TAG_GENERATOR = `import { generator, recipe } from "@znova/sdk";
export const Tags = generator("own:tag", { fields: { name: recipe.text(1, 3) } });
`;
const NOTE_EXTENSION = `import { extendGenerator, recipe } from "@znova/sdk";
export const Notes = extendGenerator("own:item", { fields: { note: recipe.text(3, 12, { null: 0.5 }) } });
`;

test("GENERATORS_FILE is dist/generators.json, and each generators/ file is named after its model", () => {
  assert.equal(GENERATORS_FILE, "dist/generators.json");
  assert.equal(generatorFile(generator("sales:order_line", { fields: { description: recipe.text(1, 2) } })), "generators/order_line.ts");
  assert.equal(generatorFile(extendGenerator("contacts:contact", { fields: { credit_limit: recipe.decimal("0", "1") } })), "generators/contacts_contact.ts");
});

test("the build writes one entry per definition, sorted by file, outside the manifest; an extension has no trashed_bp", async () => {
  await withScratch(async (dir) => {
    // Written in the reverse of their file order: the build sorts them.
    const { own, ext } = ownAndExt(dir, { "generators/tag.ts": TAG_GENERATOR, "generators/item.ts": ITEM_GENERATOR }, { "generators/own_item.ts": NOTE_EXTENSION });
    const [ownBuilt, extBuilt] = await buildMany({ dirs: [own, ext] });
    assert.equal(ownBuilt?.generatorsPath, join(own, GENERATORS_FILE));
    const written = JSON.parse(readFileSync(join(own, GENERATORS_FILE), "utf8")) as unknown;
    assert.deepEqual(written, [
      { kind: "generator", json: { model: "own:item", fields: { name: { kind: "fake", fake: "company" }, code: { kind: "pattern", pattern: "IT-{n:5}" } }, trashed_bp: 500 } },
      { kind: "generator", json: { model: "own:tag", fields: { name: { kind: "text", min: 1, max: 3 } } } },
    ]);
    const extension = JSON.parse(readFileSync(join(ext, GENERATORS_FILE), "utf8")) as [{ kind: string; json: Record<string, unknown> }];
    assert.deepEqual(extension, [{ kind: "extend_generator", json: { model: "own:item", fields: { note: { kind: "text", min: 3, max: 12, null_bp: 5000 } } } }]);
    assert.equal(Object.hasOwn(extension[0].json, "trashed_bp"), false);
    // Outside the manifest: neither the manifest nor its text names the generators.
    for (const result of [ownBuilt, extBuilt]) {
      assert.ok(result !== undefined);
      assert.equal(/generator|recipe|trashed/.test(readFileSync(result.manifestPath, "utf8")), false, result.manifestPath);
    }
    assert.equal(readFileSync(join(own, GENERATORS_FILE), "utf8"), toJson(written), "two-space JSON with a final line break");
  });
});

test("the file is byte-stable: a second build, a reused one and a --frozen rebuild write the same bytes", async () => {
  await withScratch(async (dir) => {
    const { own } = ownAndExt(dir, { "generators/item.ts": ITEM_GENERATOR, "generators/tag.ts": TAG_GENERATOR });
    const cache = join(dir, "cache");
    // The first build writes schema.lock.json, so only the second leaves a stamp to reuse.
    for (let i = 0; i < 2; i += 1) await build({ dir: own, cache });
    const first = readFileSync(join(own, GENERATORS_FILE), "utf8");
    const reused = await build({ dir: own, cache, frozen: true });
    assert.equal(reused.reused, true);
    assert.equal(reused.generatorsPath, join(own, GENERATORS_FILE), "a reused module reports its file too");
    const rebuilt = await build({ dir: own, cache, frozen: true, rebuild: true });
    assert.equal(rebuilt.reused, false);
    assert.equal(readFileSync(join(own, GENERATORS_FILE), "utf8"), first);
    // The stamp covers the file: one edited by hand, or removed, makes the next build build again and restore it.
    writeFileSync(join(own, GENERATORS_FILE), "[]\n");
    const edited = await build({ dir: own, cache });
    assert.equal(edited.reused, false, "an edited generators.json is not reused");
    assert.equal(readFileSync(join(own, GENERATORS_FILE), "utf8"), first);
    rmSync(join(own, GENERATORS_FILE), { force: true });
    const removed = await build({ dir: own, cache });
    assert.equal(removed.reused, false, "a missing generators.json is not reused");
    assert.equal(readFileSync(join(own, GENERATORS_FILE), "utf8"), first);
  });
});

test("a module without generators writes no file, and a build removes one left from before", async () => {
  await withScratch(async (dir) => {
    const { own } = ownAndExt(dir, { "generators/item.ts": ITEM_GENERATOR });
    const cache = join(dir, "cache");
    await build({ dir: own, cache });
    assert.ok(existsSync(join(own, GENERATORS_FILE)));
    rmSync(join(own, "generators"), { recursive: true, force: true });
    const none = await build({ dir: own, cache });
    assert.equal(none.generatorsPath, undefined);
    assert.equal(existsSync(join(own, GENERATORS_FILE)), false);
    // Reused with no file: the stamp says none, and one put there by hand is not what the build wrote.
    assert.equal((await build({ dir: own, cache })).reused, true);
    writeFileSync(join(own, GENERATORS_FILE), "[]\n");
    const stray = await build({ dir: own, cache });
    assert.equal(stray.reused, false);
    assert.equal(existsSync(join(own, GENERATORS_FILE)), false);
  });
});

test("every committed example's dist/generators.json is what the build writes, and the examples give recipes", async () => {
  await withScratch(async (dir) => {
    const copies = EXAMPLES.map((name) => copyExample(name, dir));
    const results = await buildMany({ dirs: copies, frozen: true, rebuild: true });
    const withGenerators = results.filter((r) => r.generatorsPath !== undefined);
    assert.equal(withGenerators.length, EXAMPLES.length, "every example has recipes");
    for (const result of results) {
      const name = result.manifest.module.name;
      const committed = join(SPEC, "examples", name, GENERATORS_FILE);
      assert.equal(readFileSync(result.generatorsPath ?? "", "utf8"), readFileSync(committed, "utf8"), `${name}: ${GENERATORS_FILE} is stale; run pnpm build:examples`);
    }
  });
});

test("the SDK's refusals carry ZN-E505 for a recipe and ZN-E509 for a definition", () => {
  assert.equal(CODES.recipe, "ZN-E505");
  assert.equal(CODES.generator, "ZN-E509");
  assert.throws(() => recipe.int(2, 1), coded("ZN-E505", /min 2 is above max 1/));
  assert.throws(() => recipe.bool(1.5), coded("ZN-E505", /share 1.5/));
  assert.throws(() => generator("sales:order", { fields: { a: { kind: "nope" } as never } }), coded("ZN-E505", /recipe kind "nope"/));
  assert.throws(() => generator("sales:order", { fields: {}, colour: 1 } as never), coded("ZN-E509", /unknown option "colour"/));
  assert.throws(() => generator("sales:order", { fields: {} }), coded("ZN-E509", /gives no recipe/));
  assert.throws(() => generator("not a model", { fields: { a: recipe.bool(0.5) } } as never), coded("ZN-E509", /is not a model id/));
  assert.throws(() => generator("sales:order", { fields: { Bad: recipe.bool(0.5) } } as never), coded("ZN-E509", /field "Bad"/));
  // The trashed share is the definition's option, not a recipe's.
  assert.throws(() => generator("sales:order", { fields: { a: recipe.bool(0.5) }, trashed: 1.5 } as never), coded("ZN-E509", /trashed: share 1.5/));
  assert.throws(() => generator("sales:order", { fields: {}, children: { lines: { min: 2, max: 1 } } } as never), coded("ZN-E509", /max 1 is not a whole number from min/));
  // An extension takes no trashed share.
  assert.throws(() => extendGenerator("sales:order", { fields: { a: recipe.bool(0.5) }, trashed: 0.1 } as never), coded("ZN-E509", /unknown option "trashed"/));
});

test("readGenerators takes back only what generator(...) writes, for the module's own and extended models", () => {
  const own = generator("own:item", { fields: { name: recipe.fake("company") }, trashed: 0.05 });
  const ext = extendGenerator("other:thing", { fields: { note: recipe.text(1, 2) } });
  const models = new Set(["own:item"]);
  const extended = new Set(["other:thing"]);
  const plain = (value: unknown): unknown => JSON.parse(JSON.stringify(value));
  // Sorted by file whatever the order reported: generators/item.ts before generators/other_thing.ts.
  assert.deepEqual(readGenerators(plain([ext, own]), "own", models, extended), plain([own, ext]));
  assert.deepEqual(readGenerators(undefined, "own", models, extended), []);
  const refuse = (value: unknown, code: string, message: RegExp): void => {
    assert.throws(() => readGenerators(plain(value), "own", models, extended), coded(code, message), String(message));
  };
  refuse({}, "ZN-E509", /are not a list/);
  refuse([{ kind: "generator" }], "ZN-E509", /is not \{ "kind", "json" \}/);
  refuse([{ kind: "model", json: own.json }], "ZN-E509", /has kind "model"/);
  refuse([{ ...own, extra: 1 }], "ZN-E509", /is not \{ "kind", "json" \}/);
  refuse([{ kind: "extend_generator", json: { ...ext.json, trashed_bp: 100 } }], "ZN-E509", /unknown key "trashed_bp"/);
  refuse([{ kind: "generator", json: { ...own.json, trashed_bp: 10_001 } }], "ZN-E509", /trashed_bp 10001/);
  refuse([{ kind: "generator", json: { ...own.json, colour: "red" } }], "ZN-E509", /unknown key "colour"/);
  // A recipe in another form than recipe.* writes (an option out of order) is refused, as is a malformed one.
  refuse([{ kind: "generator", json: { model: "own:item", fields: { name: { fake: "company", kind: "fake" } } } }], "ZN-E509", /is not in the form generator\(\.\.\.\) writes/);
  refuse([{ kind: "generator", json: { model: "own:item", fields: { name: { kind: "fake", fake: "celebrity" } } } }], "ZN-E505", /fake kind "celebrity"/);
  refuse([{ kind: "generator", json: { model: "own:item", fields: {}, children: {} } }], "ZN-E509", /gives no recipe/);
  refuse([{ kind: "generator", json: { ...own.json, model: "own:gone" } }], "ZN-E509", /own defines no model own:gone/);
  refuse([{ kind: "generator", json: { ...own.json, model: "other:thing" } }], "ZN-E509", /other:thing is a model of another module/);
  refuse([{ kind: "extend_generator", json: { ...ext.json, model: "own:item" } }], "ZN-E509", /own:item is a model of own itself/);
  refuse([{ kind: "extend_generator", json: { ...ext.json, model: "other:else" } }], "ZN-E509", /own does not extend other:else/);
  refuse([own, own], "ZN-E509", /is reported twice for generators\/item\.ts/);
});

test("requireGeneratorFiles: every generators/ file of the real folder has its entry, and every entry its file (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "own"), { "generators/item.ts": "x", "tests/generators/item.test.ts": "x" });
    const item = generator("own:item", { fields: { name: recipe.fake("company") } });
    requireGeneratorFiles(root, [item]);
    assert.throws(() => requireGeneratorFiles(root, []), coded(CODES.evaluation, /reported no generator for generators\/item\.ts/));
    const tag = generator("own:tag", { fields: { name: recipe.text(1, 2) } });
    assert.throws(() => requireGeneratorFiles(root, [item, tag]), coded(CODES.evaluation, /generators of no file: generators\/tag\.ts/));
    requireGeneratorFiles(join(dir, "none"), []);
    // Anything but snake_case .ts files directly in generators/ is refused, so no recipe vanishes quietly (ZN-E509).
    const strays: [string, Readonly<Record<string, string>>, RegExp][] = [
      ["a note", { "generators/readme.md": "x" }, /generators\/readme\.md is not a snake_case \.ts file/],
      ["a nested folder", { "generators/more/item.ts": "x" }, /generators\/more is a folder/],
      ["a name in capitals", { "generators/Item.ts": "x" }, /generators\/Item\.ts is not a snake_case \.ts file/],
      ["a test", { "generators/item.test.ts": "x" }, /generators\/item\.test\.ts is not a snake_case \.ts file/],
      ["a compiled file", { "generators/item.js": "x" }, /generators\/item\.js is not a snake_case \.ts file/],
    ];
    for (const [name, files, message] of strays) {
      const stray = writeModule(join(dir, name.replaceAll(" ", "_")), { "generators/item.ts": "x", ...files });
      assert.throws(() => requireGeneratorFiles(stray, [item]), coded("ZN-E509", message), name);
    }
    const file = join(dir, "file");
    writeModule(file, { generators: "x" });
    assert.throws(() => requireGeneratorFiles(file, []), coded("ZN-E509", /generators is not a folder/));
    const dangling = writeModule(join(dir, "dangling"), { "module.ts": "x" });
    symlinkSync("gone", join(dangling, "generators"));
    assert.throws(() => requireGeneratorFiles(dangling, []), coded("ZN-E509", /generators is not a folder/));
  });
});

test("the build refuses a misnamed file, two definitions in one file, another module's model and an fn function not exported", async () => {
  await withScratch(async (dir) => {
    const cases: [string, Readonly<Record<string, string>>, Readonly<Record<string, string>>, string, RegExp][] = [
      ["misnamed", { "generators/items.ts": ITEM_GENERATOR }, {}, "ZN-E509", /the generator of own:item is defined in generators\/items\.ts[\s\S]*move it to generators\/item\.ts/],
      ["two in one file", { "generators/item.ts": `${ITEM_GENERATOR}export const More = generator("own:item", { fields: { code: recipe.pattern("X{n}") } });\n` }, {}, "ZN-E509", /generators\/item\.ts exports 2 generator definitions/],
      ["none in a file", { "generators/item.ts": "export const x = 1;\n" }, {}, "ZN-E509", /generators\/item\.ts exports 0 generator definitions/],
      ["another module's model", {}, { "generators/item.ts": ITEM_GENERATOR }, "ZN-E509", /generator own:item: own:item is a model of another module/],
      ["an extension of a model not extended", {}, { "generators/own_tag.ts": NOTE_EXTENSION.replace("own:item", "own:tag") }, "ZN-E509", /ext does not extend own:tag/],
      [
        "the module's own model file disabled",
        { "module.ts": MODULE_TS("own").replace('"depends":[]', '"depends":[],"disabled":["models/tag.ts"]'), "generators/tag.ts": TAG_GENERATOR },
        {},
        "ZN-E509",
        /generator own:tag: own defines no model own:tag \(a file module\.ts disables defines nothing\)[\s\S]*move generators\/tag\.ts out while its model file is disabled/,
      ],
      ["a nested folder in generators/", { "generators/item.ts": ITEM_GENERATOR, "generators/old/tag.ts": TAG_GENERATOR }, {}, "ZN-E509", /generators\/old is a folder/],
      [
        "an fn function not exported",
        { "generators/item.ts": `import { generator, recipe } from "@znova/sdk";\nexport const Items = generator("own:item", { fields: { name: recipe.fn("names") } });\nfunction names() { return []; }\nexport const unused = names;\n` },
        {},
        "ZN-E505",
        /generators\/item\.ts: field name: the fn recipe names names, which generators\/item\.ts does not export as a function/,
      ],
    ];
    for (const [i, [name, ownFiles, extFiles, code, message]] of cases.entries()) {
      const { own, ext } = ownAndExt(join(dir, String(i)), ownFiles, extFiles);
      await assert.rejects(() => buildMany({ dirs: [own, ext] }), coded(code, message), name);
    }
    // An fn recipe whose function the file exports builds, and names the function in the file.
    const { own } = ownAndExt(join(dir, "fn"), {
      "generators/item.ts": `import { generator, recipe } from "@znova/sdk";\nexport const Items = generator("own:item", { fields: { name: recipe.fn("names") } });\nexport function names(): string[] { return []; }\n`,
    });
    await build({ dir: own });
    assert.deepEqual(JSON.parse(readFileSync(join(own, GENERATORS_FILE), "utf8")), [{ kind: "generator", json: { model: "own:item", fields: { name: { kind: "fn", function: "names" } } } }]);
  });
});
