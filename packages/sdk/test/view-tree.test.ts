// A view's template tree in the manifest (decisions 4.4 parts 1 and 2): elements, text and interpolations as
// Vue's compile sees them, directives with the parts Vue's parser decided, the same-name shorthand's expression,
// keys in the manifest's order, a file's tree equal to its template compiled alone, the node count with the root
// as `zn check` counts it, and each per-file bound at its edge.

import assert from "node:assert/strict";
import { test } from "node:test";

import { viewCaps, viewOf } from "../src/view-files.ts";
import type { ViewNodeJson } from "../src/manifest.ts";
import { MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS, MAX_VIEW_DEPTH, MAX_VIEW_NODES } from "../src/view-limits.ts";
import { type ViewElement, parseView } from "../src/view-parse.ts";
import { POLICY } from "../src/view-policy.ts";
import { grammar, treeOf } from "../src/view-tree.ts";
import { withScratch, writeModule } from "./helpers.ts";

/** A view file of `crm:lead` whose root holds `body` (from line 3). */
const FILE = (body: string): string => `<template>\n  <form-view model="crm:lead">\n    ${body}\n  </form-view>\n</template>\n`;

/** The template `views/lead_form.vue` holding `text` writes. */
async function template(text: string): Promise<readonly ViewNodeJson[] | undefined> {
  return withScratch(async (dir) => {
    writeModule(dir, { "views/lead_form.vue": text });
    return viewOf(dir, "crm", "lead_form").template;
  });
}

/** The error message `views/lead_form.vue` holding `text` raises. */
async function refusal(text: string): Promise<string> {
  return withScratch(async (dir) => {
    writeModule(dir, { "views/lead_form.vue": text });
    try {
      viewOf(dir, "crm", "lead_form");
      return "accepted";
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  });
}

const TRACED = `<template>
  <form-view model="crm:lead">
    <group id="main" class="a  b">
      <field name="customer" :label="title" @click.stop="open(record)" v-if="record.state != 'draft'" />
      <field v-else :data-url />
      <span>Total:   {{ record.total }} &amp; more</span>
      <pre>
  kept   as is</pre>
      <b>x</b> <i>y</i>
    </group>
  </form-view>
</template>
`;

test("a template holds elements, text and interpolations as Vue's compile sees them, in the manifest's key order", async () => {
  const tree = await template(TRACED);
  assert.deepEqual(tree, [
    {
      tag: "group",
      line: 3,
      attributes: { class: "a b", id: "main" },
      children: [
        {
          tag: "field",
          line: 4,
          attributes: { name: "customer" },
          directives: [
            { name: "bind", argument: "label", expression: "title", line: 4 },
            { name: "on", argument: "click", modifiers: ["stop"], expression: "open(record)", line: 4 },
            { name: "if", expression: "record.state != 'draft'", line: 4 },
          ],
        },
        // The same-name shorthand is written with the expression Vue compiles for it, the camelized argument.
        {
          tag: "field",
          line: 5,
          directives: [
            { name: "else", line: 5 },
            { name: "bind", argument: "data-url", expression: "dataUrl", line: 5 },
          ],
        },
        // White space condensed and entities decoded; the interpolation's expression trimmed.
        {
          tag: "span",
          line: 6,
          children: [
            { text: "Total: ", line: 6 },
            { interpolation: "record.total", line: 6 },
            { text: " & more", line: 6 },
          ],
        },
        // Inside <pre> white space is kept, and the line break right after the tag is dropped, as the compiler does.
        { tag: "pre", line: 7, children: [{ text: "  kept   as is", line: 7 }] },
        // A space between two elements on one line is kept by Vue, so it is written; a blank line break is not.
        { tag: "b", line: 9, children: [{ text: "x", line: 9 }] },
        { text: " ", line: 9 },
        { tag: "i", line: 9, children: [{ text: "y", line: 9 }] },
      ],
    },
  ]);
  const [group] = tree ?? [];
  assert.deepEqual(Object.keys(group ?? {}), ["tag", "line", "attributes", "children"]);
  const field = (group as { children: readonly Record<string, unknown>[] }).children[0] ?? {};
  assert.deepEqual(Object.keys(field), ["tag", "line", "attributes", "directives"]);
  const on = (field["directives"] as readonly Record<string, unknown>[])[1] ?? {};
  assert.deepEqual(Object.keys(on), ["name", "argument", "modifiers", "expression", "line"]);
});

test("a view's tree equals its template compiled alone", async () => {
  const content = TRACED.slice("<template>".length, TRACED.lastIndexOf("</template>"));
  const caps = viewCaps();
  const bounds = { nodes: MAX_VIEW_NODES, depth: MAX_VIEW_DEPTH };
  const alone = parseView(content, bounds, caps, "template").filter((n) => !(n.kind === "text" && n.blank));
  assert.equal(alone.length, 1);
  const root = alone[0] as ViewElement;
  assert.equal(root.tag, "form-view");
  const scope = { file: "views/lead_form.vue", bounds: "ZN-E519" as const, ids: new Map<string, number>() };
  assert.deepEqual(treeOf(scope, root.children, "component"), await template(TRACED));
});

test("a root with no children writes no template, nor one holding only blank text Vue drops", async () => {
  assert.equal(await template('<template>\n  <form-view model="crm:lead" />\n</template>\n'), undefined);
  assert.equal(await template('<template>\n  <form-view model="crm:lead">\n\n  </form-view>\n</template>\n'), undefined);
  assert.deepEqual(await template('<template><form-view model="crm:lead">Leads</form-view></template>'), [{ text: "Leads", line: 1 }]);
});

test("empty collections are left out, and an empty expression is written as it is", async () => {
  assert.deepEqual(await template(FILE('<field @click="" />')), [{ tag: "field", line: 3, directives: [{ name: "on", argument: "click", expression: "", line: 3 }] }]);
  assert.deepEqual(await template(FILE("<b></b>")), [{ tag: "b", line: 3 }], "no attributes, directives or children keys");
});

test("the same-name shorthand, alone or long, gives the same tree as the explicit binding", async () => {
  const explicit = await template(FILE('<a :href="href">x</a><field :data-url="dataUrl" />'));
  for (const short of ['<a :href>x</a><field :data-url />', '<a v-bind:href>x</a><field v-bind:data-url />']) {
    assert.deepEqual(await template(FILE(short)), explicit, short);
  }
});

test("the node count with the root is the parse's: a template of MAX_VIEW_NODES nodes passes and one more is refused", async () => {
  // `n` nodes with the root: pairs of an element and its text, and one bare element when the rest is odd.
  const wide = (n: number): string => `<template><form-view model="crm:lead">${"<b>x</b>".repeat(Math.floor((n - 1) / 2))}${(n - 1) % 2 === 1 ? "<i />" : ""}</form-view></template>`;
  const tree = await template(wide(MAX_VIEW_NODES));
  const count = (nodes: readonly ViewNodeJson[]): number => nodes.reduce((sum, n) => sum + 1 + ("children" in n && n.children !== undefined ? count(n.children) : 0), 0);
  assert.equal(count(tree ?? []) + 1, MAX_VIEW_NODES, "text nodes count, and the root makes one more");
  assert.match(await refusal(wide(MAX_VIEW_NODES + 1)), /^ZN-E519: views\/lead_form\.vue:1: the template holds more than 10000 nodes/);
});

test("an element of MAX_VIEW_ATTRS attributes and directives passes and one more is refused (ZN-E519)", async () => {
  assert.equal(MAX_VIEW_ATTRS, 64);
  const keys = (n: number): string => Array.from({ length: n }, (_, i) => (i % 2 === 0 ? `data-a${i}="1"` : `:data-a${i}="x"`)).join(" ");
  assert.ok(await template(FILE(`<b ${keys(MAX_VIEW_ATTRS)} />`)));
  assert.match(await refusal(FILE(`<b ${keys(MAX_VIEW_ATTRS + 1)} />`)), /^ZN-E519: views\/lead_form\.vue:3: <b> holds 65 attributes and directives, more than 64/);
});

test("a value, an expression and an interpolation of MAX_VIEW_ATTR_BYTES bytes pass and one byte more is refused (ZN-E519)", async () => {
  assert.equal(MAX_VIEW_ATTR_BYTES, 4096);
  // Bytes, not characters: "é" is two bytes in UTF-8.
  const forms: readonly [(text: string) => string, RegExp][] = [
    [(v) => `<b title="${v}" />`, /the attribute title's value is 4097 bytes, more than 4096/],
    [(v) => `<b :title="'${v.slice(1)}'" />`, /the expression of :title is 4097 bytes, more than 4096/],
    [(v) => `<b>{{ '${v.slice(1)}' }}</b>`, /the interpolation's expression is 4097 bytes, more than 4096/],
  ];
  for (const [form, why] of forms) {
    assert.ok(await template(FILE(form("é".repeat(MAX_VIEW_ATTR_BYTES / 2)))), why.source);
    const message = await refusal(FILE(form(`${"é".repeat(MAX_VIEW_ATTR_BYTES / 2)}a`)));
    assert.ok(message.startsWith("ZN-E519: views/lead_form.vue:3:"), message);
    assert.match(message, why);
  }
});

test("a name grammar refuses a name over MAX_VIEW_ATTR_BYTES before its pattern runs, as zn check's matcher does", () => {
  const tag = grammar(POLICY.grammars.tag);
  assert.equal(tag.test("a".repeat(MAX_VIEW_ATTR_BYTES)), true);
  assert.equal(tag.test("a".repeat(MAX_VIEW_ATTR_BYTES + 1)), false);
  assert.equal(grammar(POLICY.grammars.id).test(`a${"b".repeat(MAX_VIEW_ATTR_BYTES)}`), false);
});
