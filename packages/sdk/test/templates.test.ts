// Templates (decisions 7.24): `report(...)` writes the manifest entry and refuses what `zn check` would;
// the reports/, partials/ and patches/ folders hold exactly their files; a build reads every template
// file from the real folder into the manifest (mail bodies, stylesheets and text parts, layouts and asset
// names, partials, patches) with its size and encoding checked; `capabilities.brand` names three fields;
// and the SDK's copies of the contract limits equal zn-template's.

import assert from "node:assert/strict";
import { mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { report } from "../src/index.ts";
import { subjectSlots } from "../src/mail.ts";
import { SchemaSet } from "../src/json-schema.ts";
import { MAX_REPORT_READS, type ReportDef } from "../src/report.ts";
import { reportAssets, reportFolders, templateFolder, templateText } from "../src/template-files.ts";
import { MAX_CSS_BYTES, MAX_FILENAME_BYTES, MAX_REPORT_ASSETS, MAX_SUBJECT_CHARS, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_FILES } from "../src/template-limits.ts";
import { build, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

const SHEET: ReportDef = {
  label: "Lead sheet",
  help: "One lead on a page",
  model: "crm:lead",
  roles: ["user"],
  records: "one",
  ai: "never",
};

// ── report(...) ──

test("report() writes the manifest entry, role names as ids and defaults left out", () => {
  assert.deepEqual(report("crm:sheet", SHEET).json, {
    id: "crm:sheet",
    label: "Lead sheet",
    help: "One lead on a page",
    model: "crm:lead",
    roles: ["crm:user"],
    records: "one",
    ai: "never",
  });
  assert.deepEqual(
    report("crm:sheet", {
      ...SHEET,
      roles: ["user", "contacts:user"],
      records: "many",
      language: "owner.language",
      filename: "Lead {name}",
      data: "sheetData",
      reads: ["name", "owner.name"],
      customize: ["manager"],
    }).json,
    {
      id: "crm:sheet",
      label: "Lead sheet",
      help: "One lead on a page",
      model: "crm:lead",
      roles: ["crm:user", "contacts:user"],
      records: "many",
      language: "owner.language",
      filename: "Lead {name}",
      data: "sheetData",
      reads: ["name", "owner.name"],
      customize: ["crm:manager"],
      ai: "never",
    },
  );
  assert.ok(Object.isFrozen(report("crm:sheet", SHEET).json), "a definition is fixed when it is made");
});

test("report() refuses what zn check refuses, with ZN-E499", () => {
  const cases: readonly [string, Partial<Record<keyof ReportDef | "paper", unknown>>, RegExp][] = [
    ["unknown option", { paper: "a4" }, /unknown option "paper"/],
    ["blank label", { label: " " }, /label must be a non-empty string/],
    ["blank help", { help: "" }, /help must be a non-empty string/],
    ["White_Space label", { label: "\u2028" }, /label must be a non-empty string/],
    ["model", { model: "lead" }, /model "lead" is not a model id/],
    ["records", { records: "all" }, /records "all"/],
    ["ai confirm", { ai: "confirm" }, /ai "confirm"\n {2}fix: use ai "never"/],
    ["no roles", { roles: [] }, /roles must list the roles that may print it/],
    ["roles not a list", { roles: "user" }, /roles must be a list/],
    ["bad role", { roles: ["Lead User"] }, /role 0 "Lead User" is not a role/],
    ["bad customize role", { customize: ["Lead Manager"] }, /customize role 0 "Lead Manager" is not a role/],
    ["language", { language: "Owner.Language" }, /language "Owner\.Language" is not a field path/],
    ["blank filename", { filename: " " }, /filename must be a non-empty string/],
    // Blank is Unicode White_Space, as zn check's Rust trim reads it (JavaScript's trim() keeps U+0085).
    ["White_Space filename", { filename: "\u0085" }, /filename must be a non-empty string/],
    ["filename brace", { filename: "Lead {name" }, /has a "\{" that starts no slot/],
    ["long filename", { filename: "x".repeat(MAX_FILENAME_BYTES + 1) }, /filename is 201 bytes long, more than 200/],
    ["long filename in bytes", { filename: "é".repeat(MAX_FILENAME_BYTES / 2 + 1) }, /filename is 202 bytes long/],
    ["data", { data: "sheet-data" }, /data "sheet-data" is not a function name/],
    ["reads without data", { reads: ["name"] }, /reads without a data function/],
    ["reads twice", { reads: ["name", "name"], data: "sheetData" }, /reads lists name twice/],
    ["reads not a path", { reads: ["Name"], data: "sheetData" }, /reads\/0 "Name" is not a field path/],
    ["too many reads", { reads: Array.from({ length: MAX_REPORT_READS + 1 }, (_, i) => `f${i}`), data: "sheetData" }, /reads lists 65 paths, over the 64/],
  ];
  for (const [name, change, message] of cases) {
    assert.throws(() => report("crm:sheet", { ...SHEET, ...change } as ReportDef), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-E499: report crm:sheet: ") && message.test(e.message), name);
  }
  assert.throws(() => report("sheet", SHEET), /ZN-E499: report id "sheet" is not <module>:<name>/);
  assert.equal(report("crm:sheet", { ...SHEET, filename: "x".repeat(MAX_FILENAME_BYTES) }).json.filename?.length, MAX_FILENAME_BYTES);
  assert.equal(report("crm:sheet", { ...SHEET, reads: Array.from({ length: MAX_REPORT_READS }, (_, i) => `f${i}`), data: "sheetData" }).json.reads?.length, MAX_REPORT_READS);
});

// ── The folders ──

test("the reports folder holds one snake_case folder per report with its files and optional images", async () => {
  await withScratch(async (dir) => {
    const two = (name: string): Record<string, string> => ({ [`reports/${name}/${name}.ts`]: "", [`reports/${name}/${name}.html`]: "" });
    assert.deepEqual(reportFolders(writeModule(join(dir, "none"), { "module.ts": "" })), []);
    const ok = writeModule(join(dir, "ok"), { ...two("sheet"), ...two("card"), "tests/reports/card/card.test.ts": "", "reports/card/assets/logo.png": "", "reports/card/assets/seal-2.svg": "" });
    assert.deepEqual(reportFolders(ok), ["card", "sheet"]);
    const many = Object.fromEntries(Array.from({ length: MAX_REPORT_ASSETS + 1 }, (_, i) => [`reports/sheet/assets/a${i}.png`, ""]));
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["file", { "reports/sheet.ts": "" }, /reports\/sheet\.ts is a file/],
      ["name", { ...two("Sheet") }, /reports\/Sheet is not a snake_case folder name/],
      ["no layout", { "reports/sheet/sheet.ts": "" }, /reports\/sheet has no sheet\.html/],
      ["extra", { ...two("sheet"), "reports/sheet/sheet.css": "" }, /reports\/sheet holds sheet\.css, which a report folder does not have/],
      ["a test", { ...two("sheet"), "reports/sheet/sheet.test.ts": "" }, /reports\/sheet holds sheet\.test\.ts/],
      ["asset name", { ...two("sheet"), "reports/sheet/assets/Logo.PNG": "" }, /reports\/sheet\/assets\/Logo\.PNG is not an image file name/],
      ["asset kind", { ...two("sheet"), "reports/sheet/assets/font.ttf": "" }, /assets\/font\.ttf is not an image file name/],
      ["asset folder", { ...two("sheet"), "reports/sheet/assets/more/a.png": "" }, /assets\/more is not an image file name/],
      ["too many assets", { ...two("sheet"), ...many }, /assets holds 65 files, more than 64/],
    ];
    for (const [name, files, message] of cases) {
      assert.throws(() => reportFolders(writeModule(join(dir, name.replaceAll(" ", "_")), files)), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-E499: ") && message.test(e.message), name);
    }
    writeModule(join(dir, "assets_file"), two("sheet"));
    writeFileSync(join(dir, "assets_file/reports/sheet/assets"), "");
    assert.throws(() => reportFolders(join(dir, "assets_file")), /ZN-E499: reports\/sheet\/assets is not a folder/);
  });
});

test("partials and patches are <name>.html files and nothing else", async () => {
  await withScratch(async (dir) => {
    assert.deepEqual(templateFolder(writeModule(join(dir, "none"), { "module.ts": "" }), "partials"), []);
    const ok = writeModule(join(dir, "ok"), { "partials/card.html": "", "partials/address_block.html": "", "patches/terms.html": "" });
    assert.deepEqual(templateFolder(ok, "partials"), ["address_block", "card"]);
    assert.deepEqual(templateFolder(ok, "patches"), ["terms"]);
    for (const [folder, code] of [["partials", "ZN-E497"], ["patches", "ZN-E498"]] as const) {
      for (const [name, file, message] of [
        ["name", "Card.html", /Card\.html is not a <name>\.html file with a snake_case name/],
        ["kind", "card.txt", /card\.txt is not a <name>\.html file/],
        ["folder", "card.html/a.html", /card\.html is not a file/],
      ] as const) {
        const root = writeModule(join(dir, `${folder}_${name}`), { [`${folder}/${file}`]: "" });
        assert.throws(() => templateFolder(root, folder), (e: unknown) => e instanceof Error && e.message.startsWith(`${code}: ${folder}/`) && message.test(e.message), `${folder} ${name}`);
      }
      // At most MAX_TEMPLATE_FILES files in each folder.
      const files = (n: number): Record<string, string> => Object.fromEntries(Array.from({ length: n }, (_, i) => [`${folder}/f${i}.html`, ""]));
      assert.equal(templateFolder(writeModule(join(dir, `${folder}_fits`), files(MAX_TEMPLATE_FILES)), folder).length, MAX_TEMPLATE_FILES);
      const over = writeModule(join(dir, `${folder}_over`), files(MAX_TEMPLATE_FILES + 1));
      assert.throws(() => templateFolder(over, folder), (e: unknown) => e instanceof Error && e.message.startsWith(`${code}: ${folder}/ holds 129 files, more than 128`), `${folder} over`);
    }
  });
});

// ── A build with templates ──

const ROLES = `import { defineRoles } from "@znova/sdk";\nexport default defineRoles({\n  user: { label: "User", help: "Works leads" },\n  manager: { label: "Manager", help: "Manages leads", implies: ["user"] },\n});\n`;

const COMPANY = `import { f, model } from "@znova/sdk";
export const Company = model("crm:company", {
  label: "Company",
  help: "Who sells",
  display: "name",
  fields: {
    name: f.string("Name").help("Registered name").pii(false),
    logo: f.file("Logo").help("Printed on documents").pii(false),
    color: f.string("Colour").help("Main colour").pii(false).max(7),
    accent: f.string("Accent").help("Second colour").pii(false).max(7),
  },
  capabilities: { brand: { logo: "logo", color: "color", accent: "accent" } },
  access: { can: { user: ["read"], manager: "all" } },
});
`;

const LEAD = `import { f, model } from "@znova/sdk";
export const Lead = model("crm:lead", {
  label: "Lead",
  help: "Someone who may buy",
  display: "name",
  fields: {
    name: f.string("Name").help("Who they are").pii(false),
    email: f.email("Email").help("Where to write").pii(),
  },
  access: { can: { user: ["read", "create", "update"], manager: "all" } },
});
`;

const SHEET_TS = (extra = ""): string => `import { report } from "@znova/sdk";
export const Sheet = report("crm:sheet", {
  label: "Lead sheet",
  help: "One lead on a page",
  model: "crm:lead",
  roles: ["user"],
  records: "one",
  filename: "Lead {name}",
  ai: "never",${extra}
});
`;

const WELCOME = `import { mail } from "@znova/sdk";
export const Welcome = mail("crm:welcome", {
  label: "Welcome",
  help: "Greets a new lead",
  model: "crm:lead",
  records: "one",
  stream: "transactional",
  to: "email",
  roles: ["user"],
  subject: "Welcome {name}",
  ai: "confirm",
});
`;

function crm(change: Readonly<Record<string, string>> = {}): Record<string, string> {
  return {
    "module.ts": MODULE_TS("crm"),
    "roles.ts": ROLES,
    "models/company.ts": COMPANY,
    "models/lead.ts": LEAD,
    "logic/sheet.ts": "export function sheetData(): unknown {\n  return {};\n}\n",
    "reports/sheet/sheet.ts": SHEET_TS(),
    "reports/sheet/sheet.html": '<z-page><z-block name="head"><p class="title"><z-field path="name"/></p></z-block><z-image asset="logo.png" alt="Logo"/></z-page>\n',
    "reports/sheet/assets/logo.png": "",
    "reports/sheet/assets/a_seal.svg": "",
    "mail/welcome/welcome.ts": WELCOME,
    "mail/welcome/welcome.html": '<z-block name="greeting"><p>Welcome, <z-field path="name"/>.</p></z-block>\n',
    "mail/welcome/welcome.css": "p {\n  color: var(--z-brand-accent);\n}\n",
    "mail/welcome/welcome.txt": 'Welcome, <z-field path="name"/>.\n',
    "partials/card.html": '<z-partial of="crm:lead" public="true"><p><z-field path="name"/></p></z-partial>\n',
    "patches/greeting.html": '<z-patch template="crm:welcome"><z-swap block="greeting"><p>Hello</p></z-swap></z-patch>\n',
    ...change,
  };
}

test("a build reads every template file into the manifest, in the engine's key order", async () => {
  await withScratch(async (dir) => {
    const files = crm();
    const ok = await build({ dir: writeModule(join(dir, "ok"), files) });
    const m = ok.manifest;
    assert.deepEqual(new SchemaSet(SPEC).validate("manifest.schema.json", m), []);
    assert.deepEqual(Object.keys(m).slice(-5), ["mails", "reports", "partials", "patches", "logic"], "after mails and mailboxes, before logic, as the engine writes them");
    assert.deepEqual(m.mails?.map((x) => [x.html, x.css, x.text]), [[files["mail/welcome/welcome.html"], files["mail/welcome/welcome.css"], files["mail/welcome/welcome.txt"]]]);
    assert.deepEqual(Object.keys(m.mails?.[0] ?? {}).slice(-4), ["ai", "html", "css", "text"]);
    assert.deepEqual(m.reports, [
      {
        id: "crm:sheet",
        label: "Lead sheet",
        help: "One lead on a page",
        model: "crm:lead",
        roles: ["crm:user"],
        records: "one",
        filename: "Lead {name}",
        ai: "never",
        layout: files["reports/sheet/sheet.html"],
        assets: ["a_seal.svg", "logo.png"],
      },
    ]);
    assert.deepEqual(m.partials, [{ id: "crm:card", source: files["partials/card.html"] }]);
    assert.deepEqual(m.patches, [{ id: "crm:greeting", source: files["patches/greeting.html"] }]);
    const company = m.models?.find((x) => x.id === "crm:company");
    assert.deepEqual(company?.capabilities?.brand, { logo: "logo", color: "color", accent: "accent" });
    // Without the optional files, their keys are left out.
    const bare = writeModule(join(dir, "bare"), crm());
    for (const path of ["mail/welcome/welcome.txt", "reports/sheet/assets", "partials", "patches"]) rmSync(join(bare, path), { recursive: true, force: true });
    const plain = (await build({ dir: bare })).manifest;
    assert.equal(plain.mails?.[0]?.text, undefined);
    assert.equal(plain.reports?.[0]?.assets, undefined);
    assert.deepEqual([plain.partials, plain.patches], [undefined, undefined]);
  });
});

test("a build refuses a template file over its limit, not UTF-8 or with a byte order mark", async () => {
  await withScratch(async (dir) => {
    const atLimit = (n: number): string => `<p>${"x".repeat(n - "<p></p>".length)}</p>`;
    const fits = await build({ dir: writeModule(join(dir, "fits"), crm({ "partials/card.html": atLimit(MAX_TEMPLATE_BYTES), "mail/welcome/welcome.css": "/*".padEnd(MAX_CSS_BYTES - 2, " ") + "*/" })) });
    assert.equal(fits.manifest.partials?.[0]?.source.length, MAX_TEMPLATE_BYTES, "a file of exactly the limit is read");
    const cases: readonly [string, Record<string, string | Uint8Array>, RegExp][] = [
      ["big partial", { "partials/card.html": atLimit(MAX_TEMPLATE_BYTES + 1) }, /ZN-E495: partials\/card\.html is 262145 bytes, more than 262144/],
      ["big stylesheet", { "mail/welcome/welcome.css": " ".repeat(MAX_CSS_BYTES + 1) }, /ZN-E495: mail\/welcome\/welcome\.css is 65537 bytes, more than 65536/],
      ["big layout", { "reports/sheet/sheet.html": atLimit(MAX_TEMPLATE_BYTES + 1) }, /ZN-E495: reports\/sheet\/sheet\.html is 262145 bytes/],
      ["big text part", { "mail/welcome/welcome.txt": "x".repeat(MAX_TEMPLATE_BYTES + 1) }, /ZN-E495: mail\/welcome\/welcome\.txt is 262145 bytes/],
      ["not utf-8", { "patches/greeting.html": Uint8Array.from([0x3c, 0x70, 0x3e, 0xff, 0x3c]) }, /ZN-E495: patches\/greeting\.html is not UTF-8/],
      ["byte order mark", { "mail/welcome/welcome.html": Uint8Array.from([0xef, 0xbb, 0xbf, 0x3c, 0x70, 0x3e]) }, /ZN-E495: mail\/welcome\/welcome\.html starts with a byte order mark/],
    ];
    for (const [name, change, message] of cases) {
      const root = writeModule(join(dir, name.replaceAll(" ", "_")), crm());
      for (const [path, content] of Object.entries(change)) {
        if (typeof content === "string") writeFileSync(join(root, path), content);
        else writeFileSync(join(root, path), content);
      }
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("a template file is judged on the open file: no link followed, nothing but a regular file", async () => {
  await withScratch(async (dir) => {
    writeFileSync(join(dir, "real.html"), "<p>x</p>");
    assert.equal(templateText(dir, "real.html", MAX_TEMPLATE_BYTES), "<p>x</p>");
    symlinkSync(join(dir, "real.html"), join(dir, "link.html"));
    assert.throws(() => templateText(dir, "link.html", MAX_TEMPLATE_BYTES), /ZN-E495: link\.html could not be opened without following a link/);
    mkdirSync(join(dir, "folder.html"), { recursive: true });
    assert.throws(() => templateText(dir, "folder.html", MAX_TEMPLATE_BYTES), /ZN-E495: folder\.html is not a regular file/);
    assert.throws(() => templateText(dir, "real.html", 7), /ZN-E495: real\.html is 8 bytes, more than 7/);
    assert.equal(templateText(dir, "real.html", 8), "<p>x</p>", "a file of exactly the limit is read whole");
    // A file whose size reads 0 when judged (a kernel file) is still read no further than the limit.
    assert.throws(() => templateText("/proc/self", "status", 7), /ZN-E495: status holds more than 7 bytes/);
  });
});

test("a build refuses a report that does not fit, naming the file", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["wrong id", { "reports/sheet/sheet.ts": SHEET_TS().replace("crm:sheet", "crm:page") }, /ZN-E499: reports\/sheet\/sheet\.ts defines crm:page/],
      ["two reports", { "reports/sheet/sheet.ts": SHEET_TS() + SHEET_TS().replace("Sheet =", "Other =").replace('import { report } from "@znova/sdk";\n', "") }, /ZN-E499: reports\/sheet\/sheet\.ts exports 2 report definitions/],
      ["no report", { "reports/sheet/sheet.ts": "export const x = 1;\n" }, /ZN-E499: reports\/sheet\/sheet\.ts exports 0 report definitions/],
      ["data not exported", { "reports/sheet/sheet.ts": SHEET_TS('\n  data: "pageData",') }, /ZN-M039: the logic of crm does not export pageData \(data of report crm:sheet\)/],
      ["foreign role", { "reports/sheet/sheet.ts": SHEET_TS().replace('roles: ["user"]', 'roles: ["sales:user"]') }, /role of crm:sheet sales:user belongs to module sales, which crm does not depend on/],
      ["foreign customize role", { "reports/sheet/sheet.ts": SHEET_TS('\n  customize: ["sales:manager"],') }, /role of crm:sheet sales:manager belongs to module sales/],
      ["brand option", { "models/company.ts": COMPANY.replace('accent: "accent" }', 'accent: "accent", font: "name" }') }, /ZN-M047: brand of crm:company has the options accent, color, font, logo/],
      ["brand field", { "models/company.ts": COMPANY.replace('logo: "logo"', 'logo: "picture"') }, /ZN-M047: brand\.logo of crm:company is "picture", no field of the model/],
    ];
    for (const [name, change, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name.replaceAll(" ", "_")), crm(change)) }), message, name);
    }
    // The data function is exported: the report keeps it.
    const withData = await build({ dir: writeModule(join(dir, "data"), crm({ "reports/sheet/sheet.ts": SHEET_TS('\n  data: "sheetData",\n  reads: ["email"],') })) });
    assert.deepEqual([withData.manifest.reports?.[0]?.data, withData.manifest.reports?.[0]?.reads], ["sheetData", ["email"]]);
  });
});

test("the SDK's template limits equal zn-template's", () => {
  const text = readFileSync(join(REPO, "crates/zn-template/src/limits.rs"), "utf8");
  const rust = (name: string): number => {
    const match = new RegExp(`pub const ${name}: \\w+ = ([0-9_]+(?: \\* [0-9_]+)?);`).exec(text);
    assert.ok(match?.[1] !== undefined, `${name} in limits.rs`);
    return match[1].split(" * ").reduce((n, part) => n * Number(part.replaceAll("_", "")), 1);
  };
  assert.equal(MAX_TEMPLATE_BYTES, rust("MAX_TEMPLATE_BYTES"));
  assert.equal(MAX_CSS_BYTES, rust("MAX_CSS_BYTES"));
  assert.equal(MAX_SUBJECT_CHARS, rust("MAX_SUBJECT_CHARS"));
  assert.equal(MAX_FILENAME_BYTES, rust("MAX_FILENAME_BYTES"));
  assert.equal(MAX_TEMPLATE_FILES, rust("MAX_TEMPLATE_FILES"));
  assert.equal(MAX_REPORT_ASSETS, rust("MAX_REPORT_ASSETS"));
  assert.equal(MAX_REPORT_READS, 64, "one read loads at most 64 paths (zn-engine MAX_LOGIC_PATHS)");
});

// ── The shared vectors (spec/vectors/template.json), which zn-template's tests read too ──

interface Vectors {
  readonly slots: readonly { readonly text: string; readonly slots: readonly string[] | null }[];
  readonly assets: readonly { readonly name: string; readonly ok: boolean }[];
}

const VECTORS = readJson(join(SPEC, "vectors", "template.json")) as Vectors;

test("subject and file name slots follow the shared vectors", () => {
  assert.ok(VECTORS.slots.length >= 20);
  for (const { text, slots } of VECTORS.slots) {
    if (slots === null) assert.throws(() => subjectSlots(text), /subject/, text);
    else assert.deepEqual(subjectSlots(text), slots, text);
  }
});

test("asset names follow the shared vectors", async () => {
  await withScratch(async (dir) => {
    for (const [i, { name, ok }] of VECTORS.assets.entries()) {
      const root = writeModule(join(dir, `m${i}`), { [`reports/sheet/assets/${name}`]: "" });
      if (ok) assert.deepEqual(reportAssets(root, "sheet"), [name], name);
      else assert.throws(() => reportAssets(root, "sheet"), /ZN-E499: .* is not an image file name/, name);
    }
  });
});

