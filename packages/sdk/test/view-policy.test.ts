// The element policy of a view's markup (decisions 4.4 part 5): each refused element, attribute, directive,
// argument, modifier and URL form is refused with ZN-E530 and its line, beside the accepted forms, and one form
// per key holds. The policy is read from one file, so these cases are what `zn check` refuses too.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { viewFileOf, viewOf } from "../src/view-files.ts";
import { appUrl, grammar } from "../src/view-tree.ts";
import { POLICY } from "../src/view-policy.ts";
import { SPEC, withScratch, writeModule } from "./helpers.ts";

/** A view file whose root holds `child` on line 3. */
const AT = (child: string): string => `<template>\n  <form-view model="crm:lead">\n    ${child}\n  </form-view>\n</template>\n`;

/** Reads `text` as `views/lead_form.vue`: the entry, or the error's message. */
async function read(text: string): Promise<string> {
  return withScratch(async (dir) => {
    writeModule(dir, { "views/lead_form.vue": text });
    try {
      viewOf(dir, "crm", "lead_form");
      return "ok";
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  });
}

/** Asserts each child is accepted. */
async function accepted(children: readonly string[]): Promise<void> {
  for (const child of children) assert.equal(await read(AT(child)), "ok", child);
}

/** Asserts each child is refused with `code` on line 3, its message matching the paired pattern. */
async function refusedAll(cases: readonly (readonly [string, RegExp])[], code = "ZN-E530"): Promise<void> {
  for (const [child, why] of cases) {
    const message = await read(AT(child));
    assert.ok(message.startsWith(`${code}: views/lead_form.vue:3:`), `${child}: ${message}`);
    assert.match(message, why, child);
  }
}

test("the HTML allowlist, components and fragment templates are accepted", async () => {
  const html = Object.keys(POLICY.html).filter((t) => !["br", "hr", "img"].includes(t));
  assert.equal(html.length + 3, 51, "the allowlist of decisions 4.4 part 5");
  await accepted(html.map((t) => `<${t}>x</${t}>`));
  await accepted(["<br />", "<hr />", '<img src="logo.png" alt="Logo" />']);
  await accepted(['<field name="customer" />', "<action-button />", "<group><tab /></group>", '<template v-if="a"><b /></template>', '<template v-for="x in xs" :key="x.id">{{ x.name }}</template>']);
});

test("every element outside the allowlist is refused by name, and a tag in capitals", async () => {
  const named = ["iframe", "frame", "frameset", "object", "embed", "applet", "base", "meta", "link", "script", "style", "form", "input", "textarea", "select", "button", "svg", "math", "noscript", "fencedframe", "portal"];
  const vue = ["component", "slot", "teleport", "keep-alive", "suspense", "transition", "transition-group"];
  for (const tag of [...named, ...vue]) {
    const message = await read(AT(`<${tag}></${tag}>`));
    assert.match(message, new RegExp(`^ZN-E530: views/lead_form\\.vue:3: the element <${tag}>, which views do not take`), tag);
  }
  // Native tags of Vue's lists that are not in the allowlist (an SVG `g`, `video`, `dialog`) are refused too.
  await refusedAll([
    // A Vue built-in outside the named list is refused as Vue reads it.
    ["<base-transition />", /the element <base-transition>/],
    ["<g />", /the element <g>/],
    ["<video />", /the element <video>/],
    ["<dialog />", /the element <dialog>/],
    ["<Field />", /the tag <Field> is not a lowercase kebab-case name/],
    ["<ActionButton />", /the tag <ActionButton>/],
    ["<my_field />", /the tag <my_field>/],
    ["<template><b /></template>", /a <template> without v-if, v-else-if, v-else, v-for or v-slot/],
  ]);
});

test("attributes: the global set, the element's own, aria-* and data-*; anything else is refused", async () => {
  await accepted([
    '<div class="a b" title="t" lang="en" dir="ltr" role="note" id="box" key="k" aria-label="x" data-row-id="3" />',
    '<a href="/orders" target="_blank" rel="noopener">x</a>',
    '<td colspan="2" rowspan="1">x</td>',
    '<time datetime="2026-01-01">x</time>',
    '<field name="customer" widget="date" read-only data-x="1" />',
  ]);
  await refusedAll([
    ['<div href="/x" />', /<div> does not take the attribute href/],
    ['<div data="x" />', /<div> does not take the attribute data/],
    ['<div data-="x" />', /does not take the attribute data-/],
    ['<div data-X="x" />', /does not take the attribute data-X/],
    ['<div aria-Label="x" />', /does not take the attribute aria-Label/],
    ['<div tabindex="1" />', /does not take the attribute tabindex/],
    ['<b is="vue:field" />', /the attribute is, which views do not take/],
    ['<field is="x" />', /the attribute is/],
    ['<div srcdoc="x" />', /the attribute srcdoc/],
    ['<img srcset="a.png 1x" />', /the attribute srcset/],
    ['<a ping="/track">x</a>', /the attribute ping/],
    ['<field Name="x" />', /<field> does not take the attribute Name/],
    ['<template v-if="a" class="x"><b /></template>', /<template> does not take the attribute class/],
  ]);
});

test("static URLs are relative or https, http, mailto, tel; every other form is refused", async () => {
  for (const ok of ["/orders/1", "orders?x=1#top", "https://example.com/x", "HTTP://example.com", "mailto:info", "tel:+15550100", "  https://x.example  ", "x/y:z", "#part"]) {
    assert.equal(appUrl(ok), undefined, ok);
  }
  const refused: readonly [string, RegExp][] = [
    ["javascript:alert(1)", /scheme "javascript"/],
    ["JaVaScRiPt:alert(1)", /scheme "javascript"/],
    ["java\tscript:alert(1)", /scheme "javascript"/],
    ["java\nscript:alert(1)", /scheme "javascript"/],
    ["\u0001javascript:alert(1)", /scheme "javascript"/],
    [" \u0000 javascript:x", /scheme "javascript"/],
    ["data:text/html,x", /scheme "data"/],
    ["vbscript:x", /scheme "vbscript"/],
    ["cid:logo", /scheme "cid"/],
    ["//host/x", /protocol-relative/],
    ["\\\\host/x", /backslash/],
    ["/\\host", /backslash/],
    ["https:\\\\host", /backslash/],
    ["", /empty/],
    ["\u0001 ", /empty/],
    ["https:", /nothing after/],
    ["https://a\u007fb", /control/],
    ["/a\u0085b", /control/],
  ];
  for (const [bad, why] of refused) assert.match(appUrl(bad) ?? "accepted", why, JSON.stringify(bad));
  // In a view, on every URL attribute, with the line; a bare URL attribute is an empty address.
  await refusedAll([
    ['<a href="javascript:go()">x</a>', /href "javascript:go\(\)": the scheme "javascript"/],
    ['<a href="java&#9;script:go()">x</a>', /the scheme "javascript"/],
    ['<img src="data:image/png;base64,AAAA" />', /src .*the scheme "data"/],
    ['<blockquote cite="//elsewhere/x">x</blockquote>', /cite .*protocol-relative/],
    ['<field href="vbscript:x" />', /the scheme "vbscript"/],
    ["<a href>x</a>", /href "": the address is empty/],
  ]);
  // A bound URL is kept: the client wraps it at run time.
  await accepted(['<a :href="record.link">x</a>', "<a :href>x</a>"]);
});

test("directives: the allowed ones with their arguments, modifiers and expressions", async () => {
  await accepted([
    '<b v-if="a" /><b v-else-if="b" /><b v-else />',
    '<b v-for="x in xs" :key="x" />',
    '<b v-show="a" v-text="t" v-once v-memo="[a]" />',
    '<field :label="l" @click.stop.prevent="go" @update:model-value="set" v-model="v" v-model:title.trim="t" />',
    '<field @update:modelValue="set" />',
    '<field @row:selected="pick" />',
    '<field @click />',
    '<b :textContent="t" :innerText="t" />',
    '<field><template #header="{ row }">{{ row }}</template><template v-slot>x</template></field>',
    '<field v-slot="{ x }">{{ x }}</field>',
    "<field :data-url />",
  ]);
  await refusedAll([
    ['<b v-focus="x" />', /the directive v-focus, which views do not take/],
    ['<b v-cloak />', /the directive v-cloak/],
    ['<b @[name]="v" />', /@\[name\], a dynamic argument/],
    ['<field #[name]="v" />', /#\[name\], a dynamic argument/],
    ['<b v-on="listeners" />', /v-on with no argument, an object of listeners/],
    ['<b v-if:x="a" />', /v-if:x takes no argument/],
    ['<b v-if="" />', /v-if has no expression/],
    ['<b v-if />', /v-if has no expression/],
    ['<b :title="  " />', /:title has no expression/],
    ['<b v-if="a" /><b v-else="b" />', /v-else takes no value/],
    ['<b v-once="x" />', /v-once takes no value/],
    ['<b :title.camel="t" />', /the modifier \.camel, which v-bind does not take/],
    ['<b :title.prop="t" />', /the modifier \.prop/],
    ['<b :title.attr="t" />', /the modifier \.attr/],
    ['<b .title="t" />', /\.title, the \. shorthand/],
    ['<b @click.native="go" />', /the modifier \.native, which v-on does not take/],
    ['<field v-model.sync="v" />', /the modifier \.sync, which v-model does not take/],
    ['<b v-show.x="a" />', /the modifier \.x, which v-show does not take/],
    ['<field #item.x="s" />', /the argument "item\.x" is not a name/],
    ['<field :Label="l" />', /the argument "Label" is not a name/],
    ['<field @update:a:b="x" />', /the argument "update:a:b" is not a name/],
    ['<field @foo:Bar="x" />', /the argument "foo:Bar" is not a name/],
    ['<b v-model="v" />', /v-model on <b>, which takes no input/],
    ['<b v-slot="x" />', /v-slot on <b>/],
    ['<div><template #x>y</template></div>', /a <template #x> that is not directly inside a component/],
    ['<b v-else />', /v-else does not follow an element with v-if or v-else-if/],
    ['<b v-if="a" />x<b v-else />', /v-else does not follow/],
    ['<b v-if="a" /><b /><b v-else-if="c" />', /v-else-if does not follow/],
    ['<b :style="s" />', /:style, a binding of style/],
    ['<b v-bind:is="c" />', /a binding of is/],
    ['<b :srcdoc="s" />', /a binding of srcdoc/],
    ['<b :href="h" />', /<b> does not take the binding :href/],
    ['<template v-if="a" :title="t"><b /></template>', /a <template> takes no binding but :key/],
  ]);
  // A blank text between a v-if and its v-else is skipped as Vue's compile skips it, a no-break space included.
  await accepted(['<b v-if="a" /> <b v-else />', '<b v-if="a" />&nbsp;<b v-else />']);
});

test("one form per key: a static attribute beside its binding, two spellings of one prop; class may be both", async () => {
  await accepted(['<field class="a" :class="b" />']);
  await refusedAll([
    ['<field title="a" :title="b" />', /:title and title name one key, title/],
    ['<field model-value="a" modelValue="b" />', /modelValue and model-value name one key, model-value/],
    ['<field :model-value="a" v-model="b" />', /v-model and :model-value name one key, model-value/],
    ['<field :class="a" v-bind:class="b" />', /v-bind:class and :class name one key, class/],
    ['<field @click="a" v-on:click="b" />', /v-on:click and @click name one key, @click/],
    ['<field :textContent="a" :text-content="b" />', /:text-content and :textContent name one key, text-content/],
  ]);
});

test("ids are static names of at most 63 bytes, once per file (ZN-E533)", async () => {
  await accepted(['<group id="main"><field id="who" name="customer" /></group>', `<b id="${"a".repeat(63)}" />`]);
  await refusedAll(
    [
      [`<b id="${"a".repeat(64)}" />`, /the id "a{64}" is not a name of at most 63 bytes/],
      ['<b id="Main" />', /the id "Main"/],
      ['<b id="a-b" />', /the id "a-b"/],
      ['<b id="a@1" />', /the id "a@1"/],
      ["<b id />", /the id ""/],
      ['<b :id="x" />', /:id, a bound id/],
      ['<b id="x" /><i id="x" />', /the id "x" is written twice, first on line 3/],
    ],
    "ZN-E533",
  );
});

/** One shared case of the views pipeline (spec/vectors/views.json, decisions 4.4 part 3). */
interface ViewCase {
  readonly name: string;
  /** Who runs it: `both` the SDK and zn check, `build` the SDK only, `check` zn check only. */
  readonly side: "both" | "build" | "check";
  readonly modules: readonly { readonly module: string; readonly files: readonly ViewCaseFile[] }[];
  readonly expect: "ok" | { readonly code: string; readonly module: string; readonly line: number; readonly pointer: string; readonly severity?: "warning" };
}

/** One file of a case; `fill`, when present, is expanded by {@link expanded} before the case runs. */
interface ViewCaseFile {
  readonly file: string;
  readonly source: string;
  readonly entry: unknown;
  readonly fill?: { readonly times: number; readonly source: string; readonly node: unknown };
}

/** What the SDK makes of one case: "ok" with every entry, or the first refusal as module, code, file and line. */
async function caseOutcome(item: ViewCase): Promise<{ readonly entries: Record<string, string> } | { readonly refused: string }> {
  return withScratch(async (root) => {
    const entries: Record<string, string> = {};
    for (const { module, files } of item.modules) {
      const dir = join(root, module);
      writeModule(dir, Object.fromEntries(files.map((f) => [f.file, f.source])));
      for (const { file } of files) {
        const name = /^views\/([a-z][a-z0-9_]*)\.vue$/.exec(file)?.[1];
        assert.ok(name !== undefined, `${item.name}: ${file} is not a view file name`);
        try {
          // The entry as the manifest writes it, key order included (a view's template is its last key).
          entries[`${module}/${file}`] = JSON.stringify(viewFileOf(dir, module, name));
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          const at = /^(ZN-[A-Z]\d+): (views\/[^:]+):(\d+):/.exec(message);
          return { refused: at === null ? `${module} ${message}` : `${module} ${at[1] ?? ""} ${at[2] ?? ""}:${at[3] ?? ""}` };
        }
      }
    }
    return { entries };
  });
}

test("the shared view cases: every case the build runs gives its entries, or its code at its line (views.json)", async () => {
  const { cases } = JSON.parse(readFileSync(join(SPEC, "vectors/views.json"), "utf8")) as { readonly cases: readonly ViewCase[] };
  const ours = cases.filter((c) => c.side !== "check").map((c) => ({ ...c, modules: c.modules.map((m) => ({ ...m, files: m.files.map(expanded) })) }));
  assert.ok(ours.length > 0 && ours.length < cases.length, "the file holds cases for each side");
  // Every case is run and every mismatch listed at once.
  const wrong: string[] = [];
  for (const item of ours) {
    const outcome = await caseOutcome(item);
    if (item.expect === "ok") {
      if ("refused" in outcome) wrong.push(`${item.name}: refused, ${outcome.refused}`);
      else for (const { module, files } of item.modules) for (const f of files) if (outcome.entries[`${module}/${f.file}`] !== JSON.stringify(f.entry)) wrong.push(`${item.name}: ${module}/${f.file} gives ${outcome.entries[`${module}/${f.file}`] ?? "nothing"}`);
      continue;
    }
    // The build names the module, file and line; the pointer is zn check's, and a build refusal is always an error.
    const { code, module, line, severity } = item.expect;
    if (severity !== undefined) wrong.push(`${item.name}: a warning on the build's side`);
    const want = item.modules.find((m) => m.module === module)?.files.map((f) => `${module} ${code} ${f.file}:${String(line)}`) ?? [];
    const got = "refused" in outcome ? outcome.refused : "accepted";
    if (!want.includes(got)) wrong.push(`${item.name}: ${got}, not ${code} in ${module} at line ${String(line)}`);
  }
  assert.deepEqual(wrong, []);
});

test("the shared URL cases: a view's static link is accepted exactly when its app mode says ok (url.json)", () => {
  const { cases } = JSON.parse(readFileSync(join(SPEC, "vectors/url.json"), "utf8")) as { readonly cases: readonly { readonly value: string; readonly app: "ok" | "refused"; readonly why: string }[] };
  assert.ok(cases.some((c) => c.app === "ok") && cases.some((c) => c.app === "refused"), "the file holds both outcomes");
  const wrong = cases.filter((c) => (appUrl(c.value) === undefined) !== (c.app === "ok")).map((c) => `${c.why}: ${JSON.stringify(c.value)} should be ${c.app}`);
  assert.deepEqual(wrong, []);
});

test("the shared grammar cases: each name grammar of the policy accepts and refuses whole names as zn-engine's matcher does (grammars.json)", () => {
  const { grammars } = JSON.parse(readFileSync(join(SPEC, "vectors/grammars.json"), "utf8")) as { readonly grammars: Readonly<Record<string, { readonly accept: readonly string[]; readonly refuse: readonly string[] }>> };
  const ours: Readonly<Record<string, string>> = POLICY.grammars;
  assert.deepEqual(Object.keys(grammars).sort(), Object.keys(ours).sort(), "a case set for every grammar of the policy");
  const wrong: string[] = [];
  for (const [name, { accept, refuse }] of Object.entries(grammars)) {
    const pattern = ours[name];
    assert.ok(pattern !== undefined && accept.length > 0 && refuse.length > 0, name);
    const whole = grammar(pattern);
    for (const value of accept) if (!whole.test(value)) wrong.push(`${name} refuses ${JSON.stringify(value)}`);
    for (const value of refuse) if (whole.test(value)) wrong.push(`${name} accepts ${JSON.stringify(value)}`);
  }
  assert.deepEqual(wrong, []);
});

/** A case file with its `fill` expanded by {@link expandFill}; a malformed fill fails the run, naming the file. */
function expanded(file: ViewCaseFile): ViewCaseFile {
  try {
    return { file: file.file, ...expandFill(file.source, file.entry, file.fill) };
  } catch (error) {
    throw new Error(`${file.file}: ${error instanceof Error ? error.message : String(error)}`, { cause: error });
  }
}

/**
 * The views vectors' compact fill form, expanded as zn-engine's runner expands it (`expand_fill` in its tests' common
 * module; views.json's description): the source's one {@link FILL_MARK} becomes `fill.source` repeated `fill.times`
 * times, taken literally (no replacement patterns), and the entry's one `{"fill": true}` node, which stands only in a
 * list of nodes (the value of a `template`, `children` or `content` key), becomes `fill.times` copies of `fill.node` in
 * place, not walked again. A file without `fill` holds neither mark. Any other count of marks, a mark outside a node
 * list, or a `times` that is not a whole number throws, with the engine runner's own message.
 */
function expandFill(source: string, entry: unknown, fill: unknown): { readonly source: string; readonly entry: unknown } {
  const sourceMarks = source.split(FILL_MARK).length - 1;
  const entryMarks = fillMarks(entry);
  if (fill === undefined) {
    if (sourceMarks !== 0 || entryMarks !== 0) throw new Error("a fill mark in a file without fill");
    return { source, entry };
  }
  const form = (fill ?? {}) as { readonly times?: unknown; readonly source?: unknown; readonly node?: unknown };
  const { times, node } = form;
  if (typeof times !== "number" || !Number.isSafeInteger(times) || times < 0) throw new Error("fill times is not a whole number from 0");
  if (typeof form.source !== "string") throw new Error("fill source is not text");
  if (node === null || typeof node !== "object" || Array.isArray(node)) throw new Error("fill node is not an object");
  if (sourceMarks !== 1) throw new Error(`${String(sourceMarks)} source marks, not one`);
  if (entryMarks !== 1) throw new Error(`${String(entryMarks)} entry marks, not one`);
  let spliced = 0;
  const walk = (value: unknown, key: string | undefined): unknown => {
    if (Array.isArray(value)) {
      const inList = key !== undefined && NODE_LISTS.has(key);
      return value.flatMap((item: unknown) => {
        if (!inList || !isFillMark(item)) return [walk(item, undefined)];
        spliced += 1;
        return Array.from({ length: times }, () => node);
      });
    }
    if (value !== null && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, walk(v, k)]));
    return value;
  };
  const out = walk(entry, undefined);
  if (spliced !== 1) throw new Error("the entry mark is not in a list of nodes");
  return { source: source.split(FILL_MARK).join(form.source.repeat(times)), entry: out };
}

/** Every `{"fill": true}` in `value`, at any depth and in any place. */
function fillMarks(value: unknown): number {
  if (isFillMark(value)) return 1;
  if (Array.isArray(value)) return value.reduce((sum: number, item: unknown) => sum + fillMarks(item), 0);
  if (value !== null && typeof value === "object") return Object.values(value).reduce((sum: number, item: unknown) => sum + fillMarks(item), 0);
  return 0;
}

/** The text a case file's source holds where its `fill` goes. */
const FILL_MARK = "@@fill@@";

/** The keys of an entry whose value is a list of nodes: the only places a `{"fill": true}` node stands. */
const NODE_LISTS: ReadonlySet<string> = new Set(["template", "children", "content"]);

/** Whether `item` is the entry's place of a `fill`: an object of the one key `fill`, true. */
function isFillMark(item: unknown): boolean {
  return item !== null && typeof item === "object" && !Array.isArray(item) && Object.keys(item).length === 1 && (item as { readonly fill?: unknown }).fill === true;
}

test("the fill form expands the source and the entry in place, as zn-engine's runner does", () => {
  const node = { tag: "b", line: 3 };
  const entry = { template: [{ tag: "div", children: [{ tag: "i" }, { fill: true }, { tag: "u" }] }] };
  const done = expandFill("<template>\n<div><i/>@@fill@@<u/></div>\n</template>\n", entry, { times: 3, source: "<b/>$&$$", node });
  // Taken literally: no replacement pattern is read.
  assert.equal(done.source, "<template>\n<div><i/><b/>$&$$<b/>$&$$<b/>$&$$<u/></div>\n</template>\n");
  assert.deepEqual(done.entry, { template: [{ tag: "div", children: [{ tag: "i" }, node, node, node, { tag: "u" }] }] });
  // Zero copies leave the list without the mark; `content` and `template` are node lists too.
  for (const key of ["template", "content"]) assert.deepEqual(expandFill("@@fill@@", { [key]: [{ fill: true }] }, { times: 0, source: "<b/>", node: { tag: "b" } }), { source: "", entry: { [key]: [] } }, key);
  // The copies are not walked again, so a node holding a mark is copied as it is.
  const marked = { tag: "b", children: [{ fill: true }] };
  assert.deepEqual(expandFill("@@fill@@", { template: [{ fill: true }] }, { times: 2, source: "x", node: marked }).entry, { template: [marked, marked] });
  // A file without fill and without marks is left as it is.
  assert.deepEqual(expandFill("<template>\n<b/>\n</template>\n", { template: [] }, undefined), { source: "<template>\n<b/>\n</template>\n", entry: { template: [] } });
});

test("each malformed fill fails the case with the engine runner's message", () => {
  const good = { times: 2, source: "<b/>", node: { tag: "b" } };
  const one = { template: [{ fill: true }] };
  const cases: readonly (readonly [string, unknown, unknown, string])[] = [
    ["@@fill@@", one, undefined, "a fill mark in a file without fill"],
    ["x", one, undefined, "a fill mark in a file without fill"],
    ["@@fill@@", { template: [] }, undefined, "a fill mark in a file without fill"],
    ["@@fill@@", one, { times: -1, source: "", node: {} }, "fill times is not a whole number from 0"],
    ["@@fill@@", one, { times: 1.5, source: "", node: {} }, "fill times is not a whole number from 0"],
    ["@@fill@@", one, { times: 1, source: 3, node: {} }, "fill source is not text"],
    ["@@fill@@", one, { times: 1, source: "", node: "b" }, "fill node is not an object"],
    ["x", one, good, "0 source marks, not one"],
    ["@@fill@@@@fill@@", one, good, "2 source marks, not one"],
    ["@@fill@@", { template: [] }, good, "0 entry marks, not one"],
    ["@@fill@@", { template: [{ fill: true }], content: [{ fill: true }] }, good, "2 entry marks, not one"],
    // Outside a node list: an attribute value, a list under another key, a list in a list.
    ["@@fill@@", { attributes: { title: { fill: true } } }, good, "the entry mark is not in a list of nodes"],
    ["@@fill@@", { ops: [{ fill: true }] }, good, "the entry mark is not in a list of nodes"],
    ["@@fill@@", { template: [[{ fill: true }]] }, good, "the entry mark is not in a list of nodes"],
  ];
  for (const [source, entry, fill, why] of cases) assert.throws(() => expandFill(source, entry, fill), (error: unknown) => error instanceof Error && error.message === why, `${source} ${JSON.stringify(entry)}`);
});
