// Views (decisions 4.2 part 11): zn-build reads `views/<name>.vue` from the real module folder with Vue's
// template parser and writes each root declaration into the manifest. Each refusal has its code and line,
// each bound passes at its edge and is refused one past it, the default grouping's grammar takes exactly its
// forms, rule 3's forms are refused, a disabled view is left out, the entries are sorted and a module
// without views writes the same bytes, and the tool hash moves with every package of the parser's closure.

import assert from "node:assert/strict";
import { chmodSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import type { ManifestJson, ViewJson, ViewNodeJson } from "../src/manifest.ts";
import { toolsHash, viewParserClosure } from "../src/stamp.ts";
import { VIEW_HEAP_MB, VIEW_MS } from "../src/settings.ts";
import { groupBy, viewCaps, viewFolder, viewOf, withViews } from "../src/view-files.ts";
import { closeViewParser, VIEW_START_MS, ViewParseError, viewParsersEnding } from "../src/view-parse.ts";
import { MAX_GROUP_DEFAULT_TERMS, MAX_VIEW_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES, MAX_VIEW_PAGE, MAX_VIEW_PATCHES, MAX_VIEWS } from "../src/view-limits.ts";
import { build, MODULE_TS, readJson, SPEC, withScratch, writeModule } from "./helpers.ts";

/** A view file whose template holds `root` (one line unless it has line breaks). */
const VIEW = (root: string): string => `<template>\n  ${root}\n</template>\n`;

/** The entry `views/<name>.vue` holding `text` declares, in module `crm`. */
async function entry(text: string, name = "lead_list"): Promise<ViewJson> {
  return withScratch(async (dir) => {
    writeModule(dir, { [`views/${name}.vue`]: text });
    return viewOf(dir, "crm", name);
  });
}

/** Asserts `text` as `views/lead_list.vue` is refused with `code`, on `line` when given, and a message matching `why`. */
async function refused(text: string, code: string, why: RegExp, line?: number): Promise<void> {
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": text });
    assert.throws(
      () => viewOf(dir, "crm", "lead_list"),
      (e: unknown) => {
        assert.ok(e instanceof Error);
        assert.ok(e.message.startsWith(`${code}: views/lead_list.vue${line === undefined ? "" : `:${line}:`}`), `${e.message} (want ${code} at line ${String(line)})`);
        assert.match(e.message, why);
        return true;
      },
    );
  });
}

// ── The root and the manifest entry ──

test("a root declares the kind from its tag and its keys in the manifest's order", async () => {
  assert.deepEqual(await entry(VIEW('<list-view model="crm:lead"><field name="name" /></list-view>')), { id: "crm:lead_list", kind: "list", model: "crm:lead", template: [{ tag: "field", line: 2, attributes: { name: "name" } }] });
  const board = await entry(VIEW('<board-view lanes="5" page="10" group-by="state, owner" label="Pipeline" model="crm:lead" columns="3" lane-page="7" name="lead_board" />'), "lead_board");
  assert.deepEqual(board, { id: "crm:lead_board", kind: "board", model: "crm:lead", label: "Pipeline", group_by: ["state", "owner"], page: 10, columns: 3, lanes: 5, lane_page: 7 });
  assert.deepEqual(Object.keys(board), ["id", "kind", "model", "label", "group_by", "page", "columns", "lanes", "lane_page"], "the manifest's key order, whatever the attributes' order");
  assert.deepEqual(await entry(VIEW('<timeline-view model="crm:lead" end="closed_on" rows="4" start="opened_on" />')), { id: "crm:lead_list", kind: "timeline", model: "crm:lead", rows: 4, start: "opened_on", end: "closed_on" });
  // A module's kind: the first `-` splits the module from the name, which may hold `_`.
  assert.equal((await entry(VIEW('<mail-timeline-view model="crm:lead" />'))).kind, "mail:timeline");
  assert.equal((await entry(VIEW('<my_mod-big_board-view model="crm:lead" />'))).kind, "my_mod:big_board");
  // The build holds no list of kinds: an unknown one is written, and zn check answers ZN-E517.
  assert.equal((await entry(VIEW('<bord-view model="crm:lead" />'))).kind, "bord");
  // A label is decoded as Vue decodes it.
  assert.equal((await entry(VIEW('<list-view model="crm:lead" label="Leads &amp; deals" />'))).label, "Leads & deals");
});

test("a root that is not a view is refused", async () => {
  await refused(VIEW('<Board-View model="crm:lead" />'), "ZN-E519", /the root <Board-View> is not a view/, 2);
  await refused(VIEW('<board model="crm:lead" />'), "ZN-E519", /the root <board> is not a view/, 2);
  await refused(VIEW('<my_mod-view model="crm:lead" />'), "ZN-E519", /not a view/, 2);
  await refused(VIEW('<a-b-c-view model="crm:lead" />'), "ZN-E519", /not a view/, 2);
  await refused(VIEW('<div model="crm:lead" />'), "ZN-E519", /not a view/, 2);
});

test("the root takes static attributes only, each known and written once", async () => {
  await refused(VIEW('<list-view model="crm:lead" :label="x" />'), "ZN-E519", /:label on the root, which takes static attributes only/, 2);
  await refused(VIEW('<list-view model="crm:lead" @click="go" />'), "ZN-E519", /@click on the root/, 2);
  await refused(VIEW('<list-view model="crm:lead" v-if="ok" />'), "ZN-E519", /v-if on the root/, 2);
  await refused(VIEW('<list-view model="crm:lead"\n    color="red" />'), "ZN-E519", /the root holds the attribute color/, 3);
  await refused(VIEW('<list-view model="crm:lead" label="A"\n    label="B" />'), "ZN-E519", /Duplicate attribute/, 3);
  await refused(VIEW("<list-view />"), "ZN-E519", /the root has no model/, 2);
  await refused(VIEW('<list-view model="lead" />'), "ZN-E519", /model "lead" is not a model id/, 2);
  await refused(VIEW("<list-view model />"), "ZN-E519", /model "" is not a model id/, 2);
  await refused(VIEW('<list-view model="crm:lead" name="leads" />'), "ZN-E519", /name "leads" is not the file's name, lead_list/, 2);
  await refused(VIEW('<list-view model="crm:lead" label=" " />'), "ZN-E119", /label is blank/, 2);
  await refused(VIEW('<list-view model="crm:lead" label />'), "ZN-E119", /label is blank/, 2);
  // Blank is Unicode White_Space, as zn check's Rust trim reads it: U+0085 is blank, U+FEFF is not.
  await refused(VIEW('<list-view model="crm:lead" label="\u0085" />'), "ZN-E119", /label is blank/, 2);
  await refused(VIEW('<list-view model="crm:lead" label=" \u0085\u2028\u3000 " />'), "ZN-E119", /label is blank/, 2);
  assert.equal((await entry(VIEW('<list-view model="crm:lead" label="\uFEFF" />'))).label, "\uFEFF");
  assert.equal((await entry(VIEW('<list-view model="crm:lead" label="\u200B" />'))).label, "\u200B", "not White_Space either side");
});

test("a size is a plain decimal from 1 to MAX_VIEW_PAGE, start and end are field names (ZN-E517)", async () => {
  assert.equal(MAX_VIEW_PAGE, 10_000);
  for (const [value, want] of [["1", 1], ["10000", 10_000], ["20", 20]] as const) {
    assert.equal((await entry(VIEW(`<board-view model="crm:lead" page="${value}" />`))).page, want);
  }
  for (const value of ["0", "10001", "+5", "05", "-1", "1.5", "1e3", " 5", "", "100000000000000000000"]) {
    await refused(VIEW(`<board-view model="crm:lead" page="${value}" />`), "ZN-E517", /page .* is not a size from 1 to 10000/, 2);
  }
  for (const key of ["columns", "lanes", "lane-page", "rows"]) {
    await refused(VIEW(`<board-view model="crm:lead"\n    ${key}="0" />`), "ZN-E517", new RegExp(`${key} "0" is not a size`), 3);
  }
  await refused(VIEW('<board-view model="crm:lead" page />'), "ZN-E517", /page "" is not a size/, 2);
  await refused(VIEW('<calendar-view model="crm:lead" start="opened.on" />'), "ZN-E517", /start "opened\.on" is not a field name/, 2);
  await refused(VIEW('<calendar-view model="crm:lead" start="opened_on" end="Closed" />'), "ZN-E517", /end "Closed" is not a field name/, 2);
  await refused(VIEW('<calendar-view model="crm:lead" start="opened__on" />'), "ZN-E517", /start "opened__on" is not a field name/, 2);
});

// ── The default grouping ──

test("group-by takes terms separated by commas, with spaces only around the separators and at the ends", () => {
  assert.deepEqual(groupBy("state", "v"), ["state"]);
  assert.deepEqual(groupBy("  state ,owner  ,  team_2 ", "v"), ["state", "owner", "team_2"]);
  assert.deepEqual(groupBy(Array.from({ length: MAX_GROUP_DEFAULT_TERMS }, (_, i) => `f${i}`).join(","), "v").length, 8);
  // A field with two buckets is two terms, and the same field in two axes is one term twice: the counting
  // and the repeats are judged before the not-yet refusals.
  const bad: readonly [string, RegExp][] = [
    ["", /group-by is empty/],
    ["   ", /group-by is empty/],
    ["state,,owner", /has an empty term/],
    ["state,", /has an empty term/],
    [",state", /has an empty term/],
    ["start : month", /term "start : month" is not a field name/],
    ["state owner", /term "state owner" is not a field name/],
    ["customer.country", /term "customer\.country" is a path/],
    ["State", /term "State" is not a field name/],
    ["quoted_on:hour", /term "quoted_on:hour" is not a field name/],
    ["state_", /term "state_" is not a field name/],
    ["sales__person", /term "sales__person" is not a field name/],
    ["a | b | c", /holds more than one \|/],
    ["state |", /has no term after "\|"/],
    ["|", /has no term after "\|"/],
    [Array.from({ length: MAX_GROUP_DEFAULT_TERMS + 1 }, (_, i) => `f${i}`).join(","), /holds 9 terms, more than 8/],
    ["state, owner, state", /holds "state" twice/],
    ["state | state", /holds "state" twice/],
    ["opened_on:month, opened_on:month", /holds "opened_on:month" twice/],
  ];
  for (const [value, why] of bad) {
    assert.throws(() => groupBy(value, "views/v.vue:3"), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-E518: views/v.vue:3: group-by") && why.test(e.message), value);
  }
});

test("a bucket and a | are refused as not yet, naming the issue that lifts each (ZN-E518)", () => {
  assert.throws(() => groupBy("quoted_on:month", "v"), /ZN-E518: v: group-by term "quoted_on:month" has a bucket, which the group route does not take yet: lifted by VK2 \(#601\)/);
  assert.throws(() => groupBy("opened_on:day, opened_on:week", "v"), /lifted by VK2 \(#601\)/, "a field with two buckets is two terms, not a repeat");
  assert.throws(() => groupBy("state | region", "v"), /splits rows from columns with "\|", which the group route does not take yet: lifted by VK6 \(#605\)/);
  assert.throws(() => groupBy(" | region , team ", "v"), /lifted by VK6 \(#605\)/, "the rows' terms may be none");
});

test("group-by's line is the attribute's, and its terms reach the manifest", async () => {
  await refused(VIEW('<board-view model="crm:lead"\n    group-by="lines.product" />'), "ZN-E518", /is a path/, 3);
  assert.deepEqual((await entry(VIEW('<board-view model="crm:lead" group-by=" state , owner " />'))).group_by, ["state", "owner"]);
  await refused(VIEW('<board-view model="crm:lead" group-by />'), "ZN-E518", /group-by is empty/, 2);
});

// ── The blocks ──

test("a file holds one <template> with no attribute, at most one <script setup lang=\"ts\"> and one <style scoped>", async () => {
  const root = '<list-view model="crm:lead" />';
  const full = `<script setup lang="ts">\nconst a = 1 < 2;\n</script>\n\n<template>\n  ${root}\n</template>\n\n<style scoped>\n.a { color: var(--zn-text); }\n</style>\n`;
  assert.equal((await entry(full)).kind, "list");
  assert.equal((await entry(`<template>${root}</template>`)).kind, "list", "white space is not needed");
  await refused(`<template lang="pug">\n  ${root}\n</template>\n`, "ZN-E519", /the <template> holds an attribute/, 1);
  await refused(`<template src="./x.html"></template>\n`, "ZN-E519", /the <template> holds an attribute/, 1);
  await refused(`${VIEW(root)}<template>\n  ${root}\n</template>\n`, "ZN-E519", /a second <template>/, 4);
  await refused(`<script>\nexport default {};\n</script>\n${VIEW(root)}`, "ZN-E519", /the <script> is not <script setup lang="ts">/, 1);
  await refused(`<script setup>\n</script>\n${VIEW(root)}`, "ZN-E519", /<script setup lang="ts">/, 1);
  await refused(`<script setup lang="js">\n</script>\n${VIEW(root)}`, "ZN-E519", /<script setup lang="ts">/, 1);
  await refused(`<script setup lang="ts" src="x.ts">\n</script>\n${VIEW(root)}`, "ZN-E519", /<script setup lang="ts">/, 1);
  await refused(`<script setup lang="ts"></script>\n<script setup lang="ts"></script>\n${VIEW(root)}`, "ZN-E519", /a second <script>/, 2);
  await refused(`${VIEW(root)}<style>\n.a {}\n</style>\n`, "ZN-E519", /the <style> is not <style scoped>/, 4);
  await refused(`${VIEW(root)}<style scoped lang="scss">\n</style>\n`, "ZN-E519", /<style scoped>/, 4);
  await refused(`${VIEW(root)}<style scoped></style>\n<style scoped></style>\n`, "ZN-E519", /a second <style>/, 5);
  await refused(`${VIEW(root)}<docs>\nabout\n</docs>\n`, "ZN-E519", /a <docs> block/, 4);
  await refused(`hello\n${VIEW(root)}`, "ZN-E519", /text outside a block/, 1);
  await refused(`<script setup lang="ts"></script>\n`, "ZN-E519", /no <template>/);
  await refused("<template>\n</template>\n", "ZN-E519", /the <template> holds nothing/, 1);
  await refused(`<template>\n  ${root}\n  ${root}\n</template>\n`, "ZN-E519", /more than the root element/, 1);
  await refused("<template>\n  just text\n</template>\n", "ZN-E519", /more than the root element/, 1);
  await refused("<template>{{ x }}</template>\n", "ZN-E519", /more than the root element/, 1);
  // Blank beside the root is Vue's ASCII white space: U+00A0 (what &nbsp; decodes to) and U+FEFF are text Vue keeps,
  // so a second root, written raw or as an entity, on either side of the root.
  for (const odd of ["\u00a0", "&nbsp;", "\uFEFF", "&#xFEFF;"]) {
    await refused(`<template>\n  ${odd}\n  ${root}\n</template>\n`, "ZN-E519", /more than the root element/, 1);
    await refused(`<template>\n  ${root} ${odd}\n</template>\n`, "ZN-E519", /more than the root element/, 1);
  }
  // Each of Vue's own five is blank, around the root and as the whole text outside the blocks.
  assert.equal((await entry(`\f\r\n<template>\t\f\r\n ${root}\r\n\t\f </template>\n`)).kind, "list");
  await refused(`<template>\n  <list-view model="crm:lead">\n</template>\n`, "ZN-E519", /Element is missing end tag/);
});

// ── Rule 3 ──

test("the template refuses what the guard refuses, and bindings that could set an on key, innerHTML or outerHTML", async () => {
  const at = (child: string): string => VIEW(`<list-view model="crm:lead">\n    ${child}\n  </list-view>`);
  // Accepted: Vue events and named bindings (the policy's refusals are view-policy.test.ts's).
  const fine = '<field name="name" @click="open" v-on:keydown="go" :label="title" v-bind:help="text" />';
  assert.equal((await entry(at(fine))).kind, "list");
  const forms: readonly [string, RegExp][] = [
    ['<p v-html="x" />', /v-html, which rule 3 refuses/],
    ['<p style="color: red" />', /a style attribute/],
    ['<p STYLE="color: red" />', /a style attribute/],
    ['<b onclick="go()" />', /an onclick attribute/],
    ['<b onClick="go()" />', /an onClick attribute/],
    ['<b :innerHTML="x" />', /an innerHTML or outerHTML binding/],
    ['<b v-bind:inner-html="x" />', /an innerHTML or outerHTML binding/],
    ['<b .innerHTML="x" />', /an innerHTML or outerHTML binding/],
    ['<b :innerhtml.camel="x" />', /an innerHTML or outerHTML binding/],
    ['<b :outerHTML="x" />', /:outerHTML, an innerHTML or outerHTML binding/],
    ['<b .outer-html="x" />', /an innerHTML or outerHTML binding/],
    // The hardening of the refused attribute forms: a plain attribute of the same names, any case, any '-'.
    ['<b innerHTML="x" />', /the plain attribute innerHTML, an innerHTML or outerHTML attribute/],
    ['<b outerHTML="x" />', /the plain attribute outerHTML, an innerHTML or outerHTML attribute/],
    ['<b inner-html="x" />', /the plain attribute inner-html, an innerHTML or outerHTML attribute/],
    ['<b INNERHTML="x" />', /the plain attribute INNERHTML/],
    ['<b OUTER-HTML="x" />', /the plain attribute OUTER-HTML/],
    ['<b i-nner-h-t-m-l />', /the plain attribute i-nner-h-t-m-l/],
    ['<b :onclick="h" />', /:onclick, a binding of an on key/],
    ['<b v-bind:onClick="h" />', /v-bind:onClick, a binding of an on key/],
    ['<b .onclick="h" />', /\.onclick, a binding of an on key/],
    // `on` and any letter, as the guard reads it: a prop named like `one` is refused too.
    ['<b :one="h" />', /:one, a binding of an on key/],
    ['<b v-bind="obj" />', /v-bind with no argument/],
    ['<b v-bind.prop="obj" />', /with no argument/],
    ['<b :[name]="v" />', /:\[name\], a binding with a dynamic argument/],
    ['<b v-bind:[name]="v" />', /a binding with a dynamic argument/],
    // A plain attribute named with a binding's prefix: written so, or read as text under v-pre.
    ['<b ^onclick="go()" />', /the plain attribute \^onclick, named with a binding's prefix/],
    ['<b ^style="color: red" />', /the plain attribute \^style/],
    ['<b v-pre .innerHTML="x" />', /the plain attribute \.innerHTML/],
    ['<b v-pre :onclick="h" />', /the plain attribute :onclick/],
    ['<b v-pre @click="h" />', /the plain attribute @click/],
    ['<b v-pre #item />', /the plain attribute #item/],
    ['<b v-pre v-html="x" />', /the plain attribute v-html/],
    ['<b v-pre V-HTML="x" />', /the plain attribute V-HTML/],
  ];
  for (const [child, why] of forms) await refused(at(child), "ZN-E519", why, 3);
  // v-pre, which Vue's parser drops from the element once it reads the element raw, is refused as the guard
  // refuses it in module views: alone, with plain attributes, with a value, a modifier or an argument.
  for (const child of ['<p v-pre class="raw" data-x="1">{{ raw }}</p>', "<p v-pre />", '<p class="a" v-pre>x</p>', '<p v-pre="x" />', "<p v-pre.x />", "<p v-pre:y></p>", '<p\n  class="a" v-pre/>']) {
    await refused(at(child), "ZN-E519", /v-pre(\S*), which rule 3 refuses/, child.includes("\n") ? 4 : 3);
  }
  // On the root, on the line it is written, and on the template block itself.
  await refused(VIEW('<list-view model="crm:lead"\n    v-pre />'), "ZN-E519", /:3: v-pre, which rule 3 refuses/, 3);
  await refused("<template v-pre>\n  <list-view model=\"crm:lead\" />\n</template>\n", "ZN-E519", /the <template> holds an attribute/, 1);
  // Anything else in a start tag's gaps, where Vue placed nothing, is refused as syntax with its line.
  await refused(at('<b class="a"</b>'), "ZN-E519", /:3: the start tag <b> holds "<", which the view reader cannot place/, 3);
  // A `>` or v-pre inside an attribute's value is the value's: not refused.
  assert.equal((await entry(at('<p title="a > v-pre" data-v-pre="1" />'))).kind, "list");
  // Deep in the tree, and on the root itself.
  await refused(VIEW('<list-view model="crm:lead"><group><group>\n<b v-html="x" /></group></group></list-view>'), "ZN-E519", /v-html/, 3);
  await refused(VIEW('<list-view model="crm:lead" style="x" />'), "ZN-E519", /a style attribute/, 2);
});

// ── Bounds ──

test("a view file of MAX_VIEW_BYTES passes and one byte more is refused", async () => {
  assert.equal(MAX_VIEW_BYTES, 256 * 1024);
  const head = '<template><list-view model="crm:lead" /></template>\n<style scoped>\n';
  const tail = "</style>\n";
  const file = (bytes: number): string => `${head}${"a".repeat(bytes - head.length - tail.length)}${tail}`;
  assert.equal((await entry(file(MAX_VIEW_BYTES))).kind, "list");
  await refused(file(MAX_VIEW_BYTES + 1), "ZN-E519", /is 262145 bytes, more than 262144/);
  await refused(`\u{feff}${VIEW('<list-view model="crm:lead" />')}`, "ZN-E519", /byte order mark/);
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": "" });
    writeFileSync(join(dir, "views/lead_list.vue"), new Uint8Array([0x3c, 0xff, 0x3e]));
    assert.throws(() => viewOf(dir, "crm", "lead_list"), /ZN-E519: views\/lead_list\.vue is not UTF-8/);
  });
});

test("a template of MAX_VIEW_NODES nodes and MAX_VIEW_DEPTH levels passes, one more of either is refused", async () => {
  assert.equal(MAX_VIEW_NODES, 10_000);
  assert.equal(MAX_VIEW_DEPTH, 32);
  // The root and its children: n nodes in all.
  const wide = (n: number): string => `<template><list-view model="crm:lead">${"<b/>".repeat(n - 1)}</list-view></template>`;
  assert.equal((await entry(wide(MAX_VIEW_NODES))).kind, "list");
  await refused(wide(MAX_VIEW_NODES + 1), "ZN-E519", /the template holds more than 10000 nodes/, 1);
  // The root at depth 1, then elements nested inside it.
  const deep = (depth: number): string => `<template><list-view model="crm:lead">${"<group>".repeat(depth - 1)}${"</group>".repeat(depth - 1)}</list-view></template>`;
  assert.equal((await entry(deep(MAX_VIEW_DEPTH))).kind, "list");
  await refused(deep(MAX_VIEW_DEPTH + 1), "ZN-E519", /the template nests deeper than 32 levels/, 1);
  // A file far past both bounds stops at the bound, never walks it all.
  await refused(`<template><list-view model="crm:lead">${"<tab>".repeat(20_000)}${"</tab>".repeat(20_000)}</list-view></template>`, "ZN-E519", /deeper than 32/);
});

test("a views/ folder of MAX_VIEWS views and MAX_VIEW_PATCHES patches passes and one more file is refused before any is read", async () => {
  assert.equal(MAX_VIEWS, 512);
  assert.equal(MAX_VIEW_PATCHES, 512);
  await withScratch(async (dir) => {
    const files: Record<string, string> = {};
    for (let i = 0; i < MAX_VIEWS + MAX_VIEW_PATCHES; i += 1) files[`views/v${String(i).padStart(4, "0")}.vue`] = "";
    writeModule(dir, files);
    assert.equal(viewFolder(dir).length, MAX_VIEWS + MAX_VIEW_PATCHES);
    writeFileSync(join(dir, "views/v1024.vue"), "");
    assert.throws(() => viewFolder(dir), /ZN-E519: views\/ holds 1025 \.vue files, more than 1024 \(512 views and 512 patches\)/);
  });
});

test("a module of MAX_VIEWS views passes and one more view is refused, whatever its patches", async () => {
  await withScratch(async (dir) => {
    const files: Record<string, string> = {};
    for (let i = 0; i < MAX_VIEWS; i += 1) files[`views/v${String(i).padStart(3, "0")}.vue`] = VIEW('<list-view model="crm:lead" />');
    files["views/p_one.vue"] = VIEW('<patch view="crm:v000"><remove target="name" /></patch>');
    writeModule(dir, files);
    const out = withViews(dir, HEAD);
    assert.equal(out.views?.length, MAX_VIEWS);
    assert.equal(out.view_patches?.length, 1, "a patch is not counted as a view");
    writeFileSync(join(dir, "views/v512.vue"), VIEW('<list-view model="crm:lead" />'));
    assert.throws(() => withViews(dir, HEAD), /ZN-E519: views\/ holds 513 views, more than 512/);
    // The refusal comes at the 513th view: a malformed file after it is never parsed.
    writeFileSync(join(dir, "views/v999.vue"), "<template><div");
    assert.throws(() => withViews(dir, HEAD), /ZN-E519: views\/ holds 513 views, more than 512/);
  });
});

// ── The folder ──

test("views/ holds only <name>.vue files and the .ts and .css beside one, checked on the real folder", async () => {
  await withScratch(async (dir) => {
    assert.deepEqual(viewFolder(dir), [], "no views/ is no views");
    writeModule(dir, { "views/lead_list.vue": "", "views/lead_list.ts": "", "views/lead_list.css": "", "views/a_form.vue": "" });
    assert.deepEqual(viewFolder(dir), ["a_form", "lead_list"], "sorted, the siblings left out");
    const long = `${"a".repeat(63)}_search`;
    writeFileSync(join(dir, `views/${long}.vue`), "");
    assert.deepEqual(viewFolder(dir), ["a_form", `${"a".repeat(63)}_search`, "lead_list"], "a generated view's name may run to 70 bytes");
  });
  const bad: readonly [Record<string, string>, RegExp][] = [
    [{ "views/sub/x.vue": "" }, /views\/sub is not a regular file/],
    [{ "views/notes.md": "" }, /views\/notes\.md is not a <name>\.vue, <name>\.ts or <name>\.css file/],
    [{ "views/lead_list.vue": "", "views/lead_list.test.ts": "" }, /views\/lead_list\.test\.ts is not a <name>\.vue/],
    [{ "views/Lead.vue": "" }, /views\/Lead\.vue is not a/],
    [{ "views/lead__list.vue": "" }, /views\/lead__list\.vue is not a/],
    [{ [`views/${"a".repeat(64)}.vue`]: "" }, /at most 63 bytes/],
    [{ [`views/${"a".repeat(64)}_search.vue`]: "" }, /at most 63 bytes/],
    [{ "views/.hidden": "" }, /views\/\.hidden is not a/],
    [{ "views/lead.ts": "" }, /views\/lead\.ts has no views\/lead\.vue beside it/],
    [{ "views/lead.css": "" }, /views\/lead\.css has no views\/lead\.vue beside it/],
  ];
  for (const [files, why] of bad) {
    await withScratch(async (dir) => {
      writeModule(dir, files);
      assert.throws(() => viewFolder(dir), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-E519: ") && why.test(e.message), JSON.stringify(files));
    });
  }
  await withScratch(async (dir) => {
    writeModule(dir, { "elsewhere/lead_list.vue": VIEW('<list-view model="crm:lead" />'), "views/a_list.vue": "" });
    symlinkSync(join(dir, "elsewhere/lead_list.vue"), join(dir, "views/lead_list.vue"));
    assert.throws(() => viewFolder(dir), /ZN-E519: views\/lead_list\.vue is not a regular file/, "a link to a file");
  });
  await withScratch(async (dir) => {
    writeModule(dir, { "elsewhere/lead_list.vue": "" });
    symlinkSync(join(dir, "elsewhere"), join(dir, "views"));
    assert.throws(() => viewFolder(dir), /ZN-E519: views is not a folder/, "a link to a folder");
  });
  await withScratch(async (dir) => {
    writeModule(dir, { views: "" });
    assert.throws(() => viewFolder(dir), /ZN-E519: views is not a folder/);
  });
});

test("a views folder whose module path is a file is refused (ZN-E519), only a missing one is no views (#828)", async () => {
  await withScratch(async (dir) => {
    // A module path that is a file: lstat of its views fails with ENOTDIR, not ENOENT.
    writeFileSync(join(dir, "module"), "");
    assert.throws(() => viewFolder(join(dir, "module")), /ZN-E519: views cannot be read \(ENOTDIR\)/);
    // A missing module folder is still no views.
    assert.deepEqual(viewFolder(join(dir, "gone")), []);
  });
});

// Root reads a folder without read permission, so the case cannot be made there: the run reports it skipped.
test("a views folder without read permission is refused (ZN-E519), never read as empty (#828)", { skip: process.getuid?.() === 0 }, async () => {
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": "" });
    chmodSync(join(dir, "views"), 0o000);
    try {
      assert.throws(() => viewFolder(dir), /ZN-E519: views cannot be read \(EACCES\)/);
    } finally {
      chmodSync(join(dir, "views"), 0o755);
    }
  });
});

// A folder that can be listed but not searched: readdir lists the names, the lstat of each is refused.
test("a views folder that can be listed but not searched is refused per file (ZN-E519) (#828)", { skip: process.getuid?.() === 0 }, async () => {
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": "" });
    chmodSync(join(dir, "views"), 0o444);
    try {
      assert.throws(() => viewFolder(dir), /ZN-E519: views\/lead_list\.vue cannot be read \(EACCES\)/);
    } finally {
      chmodSync(join(dir, "views"), 0o755);
    }
  });
});

// ── The manifest ──

const HEAD: ManifestJson = {
  format: 1,
  module: { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads" },
  patches: [{ id: "crm:p", source: "<z-patch/>" }],
  logic: { file: "dist/logic.js", sha256: "0".repeat(64), exports: [], files: [] },
};

test("withViews writes the views sorted by id between patches and logic, and nothing without views", async () => {
  await withScratch(async (dir) => {
    assert.equal(JSON.stringify(withViews(dir, HEAD)), JSON.stringify(HEAD), "a module without views writes the same bytes");
    mkdirSync(join(dir, "views"));
    assert.equal(JSON.stringify(withViews(dir, HEAD)), JSON.stringify(HEAD), "an empty views/ too");
    writeModule(dir, {
      "views/lead_list.vue": VIEW('<list-view model="crm:lead" />'),
      "views/lead_board.vue": VIEW('<board-view model="crm:lead" group-by="state" />'),
      "views/a_form.vue": VIEW('<form-view model="crm:a" />'),
    });
    const sandboxSaid = { ...HEAD, views: [{ id: "crm:fake", kind: "list", model: "crm:lead" }] } as ManifestJson;
    const out = withViews(dir, sandboxSaid);
    assert.deepEqual(Object.keys(out), ["format", "module", "patches", "views", "logic"]);
    assert.deepEqual(out.views, [
      { id: "crm:a_form", kind: "form", model: "crm:a" },
      { id: "crm:lead_board", kind: "board", model: "crm:lead", group_by: ["state"] },
      { id: "crm:lead_list", kind: "list", model: "crm:lead" },
    ]);
    const { logic: _logic, ...noLogic } = HEAD;
    assert.deepEqual(Object.keys(withViews(dir, noLogic)), ["format", "module", "patches", "views"]);
    const off = withViews(dir, { ...HEAD, module: { ...HEAD.module, disabled: ["views/lead_board.vue"] } });
    assert.deepEqual(
      off.views?.map((v) => v.id),
      ["crm:a_form", "crm:lead_list"],
      "a disabled view is neither parsed nor written",
    );
    writeFileSync(join(dir, "views/lead_board.vue"), "<template>broken");
    assert.equal(withViews(dir, { ...HEAD, module: { ...HEAD.module, disabled: ["views/lead_board.vue"] } }).views?.length, 2, "a disabled view is never parsed");
  });
});

test("a build writes the views, leaves a disabled one out and refuses a disabled view that does not exist", async () => {
  await withScratch(async (dir) => {
    const module = (disabled: readonly string[]): string => MODULE_TS("crm").replace('"depends":[]', `"depends":[],"disabled":${JSON.stringify(disabled)}`);
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": 'import { model, f } from "@znova/sdk";\nexport const Lead = model("crm:lead", { label: "Lead", help: "A lead", fields: { name: f.string("Name").help("Who").pii(false) } });\n',
    });
    const plain = await build({ dir: root });
    assert.equal(plain.manifest.views, undefined);
    writeModule(root, { "views/lead_list.vue": VIEW('<list-view model="crm:lead" />'), "views/lead_board.vue": VIEW('<board-view model="crm:lead" group-by="name" page="10" />') });
    const built = await build({ dir: root });
    assert.deepEqual(built.manifest.views, [
      { id: "crm:lead_board", kind: "board", model: "crm:lead", group_by: ["name"], page: 10 },
      { id: "crm:lead_list", kind: "list", model: "crm:lead" },
    ]);
    assert.deepEqual((readJson(built.manifestPath) as ManifestJson).views, built.manifest.views, "written as returned");
    assert.equal(await closeViewParser(), false, "the build stopped the view parser's worker when it ended");
    writeModule(root, { "module.ts": module(["views/lead_board.vue"]) });
    const off = await build({ dir: root });
    assert.deepEqual(off.manifest.module.disabled, ["views/lead_board.vue"]);
    assert.deepEqual(off.manifest.views?.map((v) => v.id), ["crm:lead_list"]);
    writeModule(root, { "module.ts": module(["views/lead_form.vue"]) });
    await assert.rejects(() => build({ dir: root }), /ZN-M041: disabled of crm names views\/lead_form\.vue, which is not a file of the module\n {2}fix: name one of: views\/lead_board\.vue, views\/lead_list\.vue/);
  });
});

test("the sales example holds the traced views (decisions 4.2 part 11.6, 4.4 part 10) and sales_invoicing its patch", () => {
  const manifest = readJson(join(SPEC, "examples/sales/dist/manifest.json")) as ManifestJson;
  // Each root's declaration, the template aside (below), its last key.
  assert.deepEqual(manifest.views?.map(({ template: _template, ...head }) => head), [
    { id: "sales:order_board", kind: "board", model: "sales:order", label: "Pipeline", group_by: ["state", "salesperson"], page: 10, lanes: 5 },
    { id: "sales:order_calendar", kind: "calendar", model: "sales:order", start: "quoted_on" },
    { id: "sales:order_form", kind: "form", model: "sales:order" },
    { id: "sales:order_list", kind: "list", model: "sales:order" },
  ]);
  for (const view of manifest.views ?? []) assert.equal(Object.keys(view).at(-1), "template", view.id);
  // The base view of the traces: group main holds customer and quoted_on, then tabs, tab details, lines.
  const shape = (nodes: readonly ViewNodeJson[] | undefined): unknown => nodes?.map((n) => ("tag" in n ? [n.tag, n.attributes?.["id"] ?? n.attributes?.["name"] ?? "", shape(n.children) ?? []] : n));
  assert.deepEqual(shape(manifest.views?.find((v) => v.id === "sales:order_form")?.template), [
    ["group", "main", [["field", "customer", []], ["field", "quoted_on", []]]],
    ["tabs", "", [["tab", "details", [["field", "lines", []]]]]],
  ]);
  const keys = Object.keys(manifest);
  assert.equal(keys.indexOf("views"), keys.indexOf("logic") - 1, "views just before logic");
  const bridge = readJson(join(SPEC, "examples/sales_invoicing/dist/manifest.json")) as ManifestJson;
  assert.deepEqual(bridge.view_patches, [
    {
      id: "sales_invoicing:order_form_invoicing",
      view: "sales:order_form",
      line: 2,
      ops: [
        { op: "add", target: "lines", place: "below", content: [{ tag: "field", line: 4, attributes: { name: "invoices" } }], line: 3 },
        { op: "set", target: "quoted_on", attributes: { readonly: "" }, line: 6 },
      ],
    },
  ]);
});

// ── The tool hash ──

test("the tool hash moves with the version of every package of the view parser's closure", async () => {
  await withScratch(async (dir) => {
    // A store laid out as pnpm lays it out: each package beside its dependencies in a node_modules folder.
    const pkg = (store: string, name: string, version: string, dependencies: Record<string, string> = {}): string => {
      const at = join(dir, ".pnpm", store, "node_modules", name);
      writeModule(at, { "package.json": JSON.stringify({ name, version, dependencies }) });
      return at;
    };
    const top = pkg("dom", "@vue/compiler-dom", "1.0.0", { "@vue/compiler-core": "1.0.0" });
    pkg("dom", "@vue/compiler-core", "1.0.0", { entities: "7.0.1", "@babel/parser": "7.0.0" });
    pkg("dom", "entities", "7.0.1");
    pkg("dom", "@babel/parser", "7.0.0", { "@babel/types": "7.0.0" });
    pkg("dom", "@babel/types", "7.0.0");
    const names = viewParserClosure(top).map((e) => e.split(" ")[0]);
    assert.deepEqual(names, ["@babel/parser", "@babel/types", "@vue/compiler-core", "@vue/compiler-dom", "entities"]);
    const limits = { depth: 1, nodes: 1 };
    const before = toolsHash(limits, undefined, SPEC, undefined, top);
    assert.equal(toolsHash(limits, undefined, SPEC, undefined, top), before, "the same packages hash the same");
    for (const [name, file] of [["entities", "entities"], ["@babel/types", "@babel/types"], ["@vue/compiler-dom", "@vue/compiler-dom"]] as const) {
      const path = join(dir, ".pnpm/dom/node_modules", file, "package.json");
      const text = readFileSync(path, "utf8");
      writeFileSync(path, text.replace(/"version":"[^"]*"/, '"version":"9.9.9"'));
      assert.notEqual(toolsHash(limits, undefined, SPEC, undefined, top), before, `a new version of ${name}`);
      writeFileSync(path, text);
    }
    assert.equal(toolsHash(limits, undefined, SPEC, undefined, top), before);
    // The real path names the store entry: the same bytes elsewhere are another package.
    const moved = pkg("other", "@vue/compiler-dom", "1.0.0", { "@vue/compiler-core": "1.0.0" });
    pkg("other", "@vue/compiler-core", "1.0.0", { entities: "7.0.1", "@babel/parser": "7.0.0" });
    pkg("other", "entities", "7.0.1");
    pkg("other", "@babel/parser", "7.0.0", { "@babel/types": "7.0.0" });
    pkg("other", "@babel/types", "7.0.0");
    assert.notEqual(toolsHash(limits, undefined, SPEC, undefined, moved), before);
    // A dependency that resolves nowhere is named, never skipped.
    const lone = pkg("lone", "@vue/compiler-dom", "1.0.0", { "@vue/compiler-core": "1.0.0" });
    assert.ok(viewParserClosure(lone).includes("@vue/compiler-core missing"));
  });
});

test("the installed parser's closure is the ten packages DEPENDENCIES.md lists", () => {
  const closure = viewParserClosure(join(SPEC, "../packages/sdk/node_modules/@vue/compiler-dom"));
  const names = closure.map((e) => e.split(" ")[0] ?? "");
  assert.deepEqual(names, [
    "@babel/helper-string-parser",
    "@babel/helper-validator-identifier",
    "@babel/parser",
    "@babel/types",
    "@vue/compiler-core",
    "@vue/compiler-dom",
    "@vue/shared",
    "entities",
    "estree-walker",
    "source-map-js",
  ]);
  const register = readFileSync(join(SPEC, "../DEPENDENCIES.md"), "utf8");
  for (const name of names) assert.match(register, new RegExp(`^\\| ${name.replaceAll("/", "\\/")} \\| npm `, "m"), `${name} has its register row`);
});

// ── The parse's own caps ──

test("a view whose parse does not finish within ZN_BUILD_VIEW_MS is refused with ZN-E519, and the next view parses", async () => {
  assert.deepEqual([VIEW_MS.fallback, VIEW_MS.min, VIEW_MS.max, VIEW_HEAP_MB.fallback, VIEW_HEAP_MB.min, VIEW_HEAP_MB.max], [10_000, 100, 3_600_000, 256, 64, 4096]);
  const fine = VIEW('<list-view model="crm:lead"><b v-for="item in items" /></list-view>');
  // A v-for value of about 200 KiB: within the file's bytes, far past the time this test gives the parse.
  const slow = VIEW(`<list-view model="crm:lead"><b v-for="${" ".repeat(200 * 1024)}" /></list-view>`);
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": fine, "views/lead_board.vue": slow });
    assert.equal(viewOf(dir, "crm", "lead_list").kind, "list");
    const short = { ms: 200, heapMb: VIEW_HEAP_MB.fallback };
    assert.throws(
      () => viewOf(dir, "crm", "lead_board", short),
      (e: unknown) => {
        assert.ok(e instanceof Error);
        assert.match(e.message, /^ZN-E519: views\/lead_board\.vue:1: the parse did not finish within 200 ms and 256 MiB/);
        assert.match(e.message, /raise ZN_BUILD_VIEW_MS or ZN_BUILD_VIEW_HEAP_MB/);
        return true;
      },
    );
    // The stopped worker's thread is still ending: closeViewParser waits for it, so no thread outlives the build.
    assert.equal(viewParsersEnding(), 1, "the stopped worker is ending");
    assert.equal(await closeViewParser(), false, "no idle worker was left");
    assert.equal(viewParsersEnding(), 0, "closeViewParser waited for the stopped worker's thread");
    // The stopped worker is replaced: the next view parses, under the same caps and under another heap.
    assert.equal(viewOf(dir, "crm", "lead_list").kind, "list");
    assert.equal(viewOf(dir, "crm", "lead_list", { ms: VIEW_MS.fallback, heapMb: 128 }).kind, "list");
    // Stopped for another heap: closeViewParser stops the idle one and waits for both.
    assert.equal(viewParsersEnding(), 1, "the worker of the default heap is ending");
    assert.equal(await closeViewParser(), true);
    assert.equal(viewParsersEnding(), 0);
  });
});

test("the worker's start has its own deadline: a cold start does not count against ZN_BUILD_VIEW_MS, and a slow one is our failure", async () => {
  assert.equal(VIEW_START_MS, 30_000);
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": VIEW('<list-view model="crm:lead" label="Leads"><field name="name" :label="title" /></list-view>') });
    // Cold, with a start that took 20 s on the deadlines' clock: past the default ZN_BUILD_VIEW_MS (10 s), within
    // VIEW_START_MS (30 s). The start is held to VIEW_START_MS alone and the parse still has its whole ms; held to ms,
    // or to the smaller of the two, the start would fail whatever the runner's speed, so this times nothing (#745).
    const skewed = 20_000;
    assert.ok(VIEW_MS.fallback < skewed && skewed < VIEW_START_MS);
    await closeViewParser();
    assert.equal(viewOf(dir, "crm", "lead_list", { ms: VIEW_MS.fallback, heapMb: VIEW_HEAP_MB.fallback, startSkewMs: skewed }).label, "Leads");
    // A start past its own deadline on the same clock fails, as a plain error.
    await closeViewParser();
    assert.throws(
      () => viewOf(dir, "crm", "lead_list", { ms: VIEW_MS.fallback, heapMb: VIEW_HEAP_MB.fallback, startSkewMs: VIEW_START_MS + 1 }),
      (e: unknown) => e instanceof Error && !(e instanceof ViewParseError) && e.message === "the view parser did not start within 30000 ms and 256 MiB",
    );
    assert.equal(await closeViewParser(), false, "the worker past its start window was stopped");
    // A start past its deadline is a plain error of ours, never ZN-E519 on the author's file.
    await closeViewParser();
    assert.throws(
      () => viewOf(dir, "crm", "lead_list", { ms: VIEW_MS.fallback, heapMb: VIEW_HEAP_MB.fallback, startMs: 1 }),
      (e: unknown) => {
        assert.ok(e instanceof Error && !(e instanceof ViewParseError), String(e));
        assert.ok(!/ZN-/.test(e.message), e.message);
        assert.match(e.message, /^the view parser did not start within 1 ms and 256 MiB$/);
        return true;
      },
    );
    assert.equal(await closeViewParser(), false, "the worker that did not start was stopped");
    assert.equal(viewParsersEnding(), 0);
    assert.equal(viewOf(dir, "crm", "lead_list", { ms: VIEW_MS.fallback, heapMb: VIEW_HEAP_MB.fallback }).kind, "list", "the next start serves");
    await closeViewParser();
  });
});

test("the view parse settings come from the environment, and a value out of range is ZN-M122", async () => {
  assert.deepEqual(viewCaps({}), { ms: 10_000, heapMb: 256 });
  assert.deepEqual(viewCaps({ ZN_BUILD_VIEW_MS: "100", ZN_BUILD_VIEW_HEAP_MB: "4096" }), { ms: 100, heapMb: 4096 });
  for (const [name, value] of [["ZN_BUILD_VIEW_MS", "99"], ["ZN_BUILD_VIEW_MS", "3600001"], ["ZN_BUILD_VIEW_HEAP_MB", "63"], ["ZN_BUILD_VIEW_HEAP_MB", "4097"]] as const) {
    assert.throws(() => viewCaps({ [name]: value }), new RegExp(`ZN-M122: ${name} is "${value}"`), `${name}=${value}`);
  }
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm") });
    for (const [name, option] of [["ZN_BUILD_VIEW_MS", { viewMs: 99 }], ["ZN_BUILD_VIEW_HEAP_MB", { viewHeapMb: 63 }]] as const) {
      await assert.rejects(() => build({ dir: root, ...option }), new RegExp(`ZN-M122: ${name} is`), name);
    }
  });
});

test("closeViewParser stops the idle worker and waits for it, and a later view starts a new one", async () => {
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": VIEW('<list-view model="crm:lead" />') });
    assert.equal(viewOf(dir, "crm", "lead_list").kind, "list");
    assert.equal(await closeViewParser(), true, "the worker the view started");
    assert.equal(await closeViewParser(), false, "none is left");
    assert.equal(viewOf(dir, "crm", "lead_list").kind, "list");
    assert.equal(await closeViewParser(), true);
  });
});

test("a worker that cannot load Vue fails at once with a plain error, never a refusal of the view", async () => {
  await withScratch(async (dir) => {
    // A copy of the parser where no node_modules is above it: its worker's load of Vue fails.
    const copy = join(dir, "view-parse.ts");
    writeFileSync(copy, readFileSync(join(import.meta.dirname, "../src/view-parse.ts")));
    writeFileSync(join(dir, "package.json"), '{"type":"module"}\n');
    const isolated = (await import(pathToFileURL(copy).href)) as typeof import("../src/view-parse.ts");
    // A deadline this test never waits out: the failure comes from the worker's message, not the deadline.
    const caps = { ms: 30_000, heapMb: VIEW_HEAP_MB.fallback };
    assert.throws(
      () => isolated.parseView(VIEW('<list-view model="crm:lead" />'), { nodes: MAX_VIEW_NODES, depth: MAX_VIEW_DEPTH }, caps),
      (e: unknown) => {
        assert.ok(e instanceof Error && !(e instanceof isolated.ViewParseError) && !(e instanceof ViewParseError), String(e));
        assert.match(e.message, /^the view parser did not start: .*@vue\/compiler-dom/s);
        return true;
      },
    );
    assert.equal(await isolated.closeViewParser(), false, "the failed worker was stopped");
  });
});

test("a parse past ZN_BUILD_VIEW_HEAP_MB is refused with ZN-E519, and the same file parses under a larger heap", async () => {
  // About 120 thousand attributes in 240 KiB: Vue's tree of them needs more than 48 MiB, its load less than 10.
  const big = VIEW(`<list-view model="crm:lead"><b${" a".repeat(120 * 1024)} /></list-view>`);
  await withScratch(async (dir) => {
    writeModule(dir, { "views/lead_list.vue": big, "views/lead_form.vue": VIEW('<form-view model="crm:lead" />') });
    // Under the default heap the parse finishes and Vue's own refusal (the repeated attribute) is the answer.
    assert.throws(() => viewOf(dir, "crm", "lead_list"), /ZN-E519: views\/lead_list\.vue:2: Duplicate attribute/);
    // Under 20 MiB the worker runs out of heap: the parent gets no answer and refuses the file at its deadline,
    // which times the parse alone (the start has its own).
    assert.throws(() => viewOf(dir, "crm", "lead_list", { ms: 3000, heapMb: 20 }), /ZN-E519: views\/lead_list\.vue:1: the parse did not finish within 3000 ms and 20 MiB/);
    assert.equal(viewOf(dir, "crm", "lead_form").kind, "form", "a new worker serves the next view");
    await closeViewParser();
  });
});
