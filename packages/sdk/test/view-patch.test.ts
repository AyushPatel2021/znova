// View patches (decisions 4.4 part 6): a `views/<name>.vue` whose root is `<patch view="...">` is written into
// `view_patches` with each op in file order and the manifest's key order; every refusal of the file, the ops,
// their attributes, the targets, the places, the set keys and the wrap is ZN-E535 with its line; the content is
// checked as a view's; the patch counts are apart from the views', and one module patches a view once.

import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import type { ManifestJson } from "../src/manifest.ts";
import { viewFileOf, withViews } from "../src/view-files.ts";
import { MAX_PATCH_OPS, MAX_TARGET_STEPS, MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS, MAX_VIEW_DEPTH, MAX_VIEW_NODES, MAX_VIEW_PATCHES } from "../src/view-limits.ts";
import { withScratch, writeModule } from "./helpers.ts";

/** A patch file of `sales:order_form` holding `ops` from line 3. */
const PATCH = (ops: string, view = "sales:order_form"): string => `<template>\n  <patch view="${view}">\n    ${ops}\n  </patch>\n</template>\n`;

/** What `views/order_form_delivery.vue` of module `delivery` holding `text` reads as: the entry, or the error's message. */
async function read(text: string, beside: Readonly<Record<string, string>> = {}): Promise<unknown> {
  return withScratch(async (dir) => {
    writeModule(dir, { "views/order_form_delivery.vue": text, ...beside });
    try {
      return viewFileOf(dir, "delivery", "order_form_delivery");
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  });
}

/** Asserts each text is refused with `code` on `line` (default 3), the message matching its pattern. */
async function refusedAll(cases: readonly (readonly [string, RegExp])[], code = "ZN-E535", line = 3): Promise<void> {
  for (const [text, why] of cases) {
    const message = await read(text);
    assert.equal(typeof message, "string", `${text} was accepted`);
    assert.ok((message as string).startsWith(`${code}: views/order_form_delivery.vue:${line}:`), `${text}: ${String(message)}`);
    assert.match(message as string, why, text);
  }
}

const HEAD: ManifestJson = {
  format: 1,
  module: { name: "delivery", version: "0.1.0", framework: "^0.1", label: "Delivery", summary: "Delivery" },
  logic: { file: "dist/logic.js", sha256: "0".repeat(64), exports: [], files: [] },
};

test("a patch file writes its ops in file order, in the manifest's key order", async () => {
  const text = `<template>
  <patch view="sales:order_form">
    <add target="main > customer" place="below"><field name="delivery_address" /></add>
    <set target="quoted_on" readonly widget="date_short" :label="l" @click="go" v-if="a" unset="help, @focus" />
    <add target="main" place="index" index="1">Note: {{ x }}</add>
    <swap target="tab:details"><field id="lines_again" name="lines" /></swap>
    <remove target="tabs@1" />
    <move target="customer" to="details" place="start" />
    <wrap target="lines"><group id="who" /></wrap>
  </patch>
</template>
`;
  const entry = await read(text);
  assert.deepEqual(entry, {
    id: "delivery:order_form_delivery",
    view: "sales:order_form",
    line: 2,
    ops: [
      { op: "add", target: "main > customer", place: "below", content: [{ tag: "field", line: 3, attributes: { name: "delivery_address" } }], line: 3 },
      {
        op: "set",
        target: "quoted_on",
        attributes: { readonly: "", widget: "date_short" },
        directives: [
          { name: "bind", argument: "label", expression: "l", line: 4 },
          { name: "on", argument: "click", expression: "go", line: 4 },
          { name: "if", expression: "a", line: 4 },
        ],
        unset: ["help", "@focus"],
        line: 4,
      },
      {
        op: "add",
        target: "main",
        place: "index",
        index: 1,
        content: [
          { text: "Note: ", line: 5 },
          { interpolation: "x", line: 5 },
        ],
        line: 5,
      },
      { op: "swap", target: "tab:details", content: [{ tag: "field", line: 6, attributes: { id: "lines_again", name: "lines" } }], line: 6 },
      { op: "remove", target: "tabs@1", line: 7 },
      { op: "move", target: "customer", to: "details", place: "start", line: 8 },
      { op: "wrap", target: "lines", with: { tag: "group", line: 9, attributes: { id: "who" } }, line: 9 },
    ],
  });
  const ops = (entry as { ops: readonly Record<string, unknown>[] }).ops;
  assert.deepEqual(Object.keys(entry as object), ["id", "view", "line", "ops"]);
  assert.deepEqual(Object.keys(ops[1] ?? {}), ["op", "target", "attributes", "directives", "unset", "line"]);
  assert.deepEqual(Object.keys(ops[2] ?? {}), ["op", "target", "place", "index", "content", "line"]);
  assert.deepEqual(Object.keys(ops[5] ?? {}), ["op", "target", "to", "place", "line"]);
  // A patch of its own module's view, and each place.
  for (const place of ["above", "below", "start", "end"]) assert.equal(typeof (await read(PATCH(`<add target="main" place="${place}"><b /></add>`, "delivery:note_form"))), "object", place);
});

test("the file: one <template> holding <patch view>, no script or style in it or beside it", async () => {
  await refusedAll(
    [
      [`${PATCH('<remove target="x" />')}<script setup lang="ts">\nconst a = 1;\n</script>\n`, /a <script> in a view patch/],
      [`${PATCH('<remove target="x" />')}<style scoped>\n.a {}\n</style>\n`, /a <style> in a view patch/],
    ],
    "ZN-E535",
    6,
  );
  for (const beside of ["ts", "css"]) {
    const message = await read(PATCH('<remove target="x" />'), { [`views/order_form_delivery.${beside}`]: "" });
    assert.equal(message, `ZN-E535: views/order_form_delivery.${beside} is beside a view patch\n  fix: a patch brings no script or style: remove the file`);
  }
  await refusedAll(
    [
      ['<template>\n  <patch view="sales:order_form" v-if="a"><remove target="x" /></patch>\n</template>\n', /v-if on <patch>, which takes view="\.\.\." only/],
      ['<template>\n  <patch view="sales:order_form" label="x"><remove target="x" /></patch>\n</template>\n', /<patch> holds the attribute label/],
      ['<template>\n  <patch><remove target="x" /></patch>\n</template>\n', /<patch> names no view/],
      ['<template>\n  <patch view="order_form"><remove target="x" /></patch>\n</template>\n', /view "order_form" is not a view id/],
      ['<template>\n  <patch view="sales:Order"><remove target="x" /></patch>\n</template>\n', /view "sales:Order" is not a view id/],
      ['<template>\n  <patch view="a:b:c"><remove target="x" /></patch>\n</template>\n', /view "a:b:c" is not a view id/],
      ['<template>\n  <patch view="sales:order_form"></patch>\n</template>\n', /the patch holds no op/],
    ],
    "ZN-E535",
    2,
  );
  // A text node starts where its white space does, right after <patch>.
  await refusedAll([[PATCH("Some text"), /text in <patch>, outside an op/]], "ZN-E535", 2);
  await refusedAll([
    [PATCH("{{ x }}"), /text in <patch>, outside an op/],
    [PATCH('<field name="x" />'), /<field> in <patch>, which is not an op/],
    [PATCH('<replace target="x" />'), /<replace> in <patch>, which is not an op/],
  ]);
});

test("a patch of MAX_PATCH_OPS ops passes and one more is refused", async () => {
  assert.equal(MAX_PATCH_OPS, 256);
  const ops = (n: number): string => Array.from({ length: n }, (_, i) => `<remove target="f${i}" />`).join("");
  assert.equal(((await read(PATCH(ops(MAX_PATCH_OPS)))) as { ops: unknown[] }).ops.length, MAX_PATCH_OPS);
  await refusedAll([[PATCH(ops(MAX_PATCH_OPS + 1)), /the patch holds more than 256 ops/]]);
});

test("a patch file's tree is bounded as a view's, with the patch's code: <patch> is node 1, its ops at depth 2", async () => {
  const wide = (n: number): string => `<template><patch view="sales:order_form"><add target="main" place="end">${"<b />".repeat(n - 2)}</add></patch></template>`;
  assert.equal(typeof (await read(wide(MAX_VIEW_NODES))), "object");
  await refusedAll([[wide(MAX_VIEW_NODES + 1), /the template holds more than 10000 nodes/]], "ZN-E535", 1);
  const deep = (depth: number): string => `<template><patch view="sales:order_form"><add target="main" place="end">${"<group>".repeat(depth - 2)}${"</group>".repeat(depth - 2)}</add></patch></template>`;
  assert.equal(typeof (await read(deep(MAX_VIEW_DEPTH))), "object");
  await refusedAll([[deep(MAX_VIEW_DEPTH + 1), /the template nests deeper than 32 levels/]], "ZN-E535", 1);
});

test("each op takes its own attributes, and only a set takes directives", async () => {
  await refusedAll([
    [PATCH('<remove target="x" place="end" />'), /<remove> holds the attribute place/],
    [PATCH('<add target="x" place="end" to="y"><b /></add>'), /<add> holds the attribute to/],
    [PATCH('<swap target="x" unset="a"><b /></swap>'), /<swap> holds the attribute unset/],
    [PATCH('<wrap target="x" place="end"><group id="g" /></wrap>'), /<wrap> holds the attribute place/],
    [PATCH('<move target="x" to="y" place="end" v-if="a" />'), /v-if on <move>, which takes static attributes only/],
    [PATCH('<remove />'), /the op has no target/],
    [PATCH('<move target="x" place="end" />'), /the op has no to/],
  ]);
});

test("a target is an id or tag:id steps joined by \" > \", at most MAX_TARGET_STEPS", async () => {
  assert.equal(MAX_TARGET_STEPS, 8);
  for (const target of ["customer", "customer@2", "group@1", "action-button@3", "tab:details", "main > tab:details > lines", Array.from({ length: 8 }, (_, i) => `s${i}`).join(" > ")]) {
    assert.equal(typeof (await read(PATCH(`<remove target="${target}" />`))), "object", target);
  }
  await refusedAll([
    [PATCH(`<remove target="${Array.from({ length: 9 }, (_, i) => `s${i}`).join(" > ")}" />`), /has 9 steps, more than 8/],
    [PATCH('<remove target="main >customer" />'), /target "main >customer" is not a target/],
    [PATCH('<remove target="main>customer" />'), /is not a target/],
    [PATCH('<remove target="" />'), /target "" is not a target/],
    [PATCH('<remove target="Main" />'), /is not a target/],
    [PATCH('<remove target="a:b:c" />'), /is not a target/],
    [PATCH('<remove target="x@0" />'), /is not a target/],
    [PATCH('<remove target="x@01" />'), /is not a target/],
    [PATCH('<remove target="Tab:details" />'), /is not a target/],
    [PATCH('<move target="x" to="a > " place="end" />'), /to "a > " is not a target/],
  ]);
});

test("place is one of five; index comes exactly with place=\"index\" and is a whole number", async () => {
  assert.equal(((await read(PATCH('<move target="x" to="y" place="index" index="0" />'))) as { ops: { index: number }[] }).ops[0]?.index, 0);
  assert.equal(((await read(PATCH('<move target="x" to="y" place="index" index="999999999" />'))) as { ops: { index: number }[] }).ops[0]?.index, 999_999_999);
  await refusedAll([
    [PATCH('<add target="x"><b /></add>'), /place "" is not above, below, start, end or index/],
    [PATCH('<add target="x" place="after"><b /></add>'), /place "after" is not/],
    [PATCH('<add target="x" place="end" index="1"><b /></add>'), /index beside place="end"/],
    [PATCH('<add target="x" place="index"><b /></add>'), /index "" is not a whole number from 0/],
    [PATCH('<add target="x" place="index" index="01"><b /></add>'), /index "01"/],
    [PATCH('<add target="x" place="index" index="-1"><b /></add>'), /index "-1"/],
    [PATCH('<add target="x" place="index" index="1000000000"><b /></add>'), /index "1000000000"/],
  ]);
});

test("content: add and swap need it, remove, set and move take none, a wrap holds one bare element with an id", async () => {
  await refusedAll([
    [PATCH('<add target="x" place="end"></add>'), /<add> holds no content/],
    [PATCH('<swap target="x">\n    </swap>'), /<swap> holds no content/],
    [PATCH('<remove target="x"><b /></remove>'), /<remove> holds content/],
    [PATCH('<move target="x" to="y" place="end">z</move>'), /<move> holds content/],
    [PATCH('<set target="x" readonly><b /></set>'), /<set> holds content/],
    [PATCH('<wrap target="x"><group id="a" /><group id="b" /></wrap>'), /<wrap> does not hold exactly one element/],
    [PATCH('<wrap target="x"></wrap>'), /<wrap> does not hold exactly one element/],
    [PATCH('<wrap target="x">text</wrap>'), /<wrap> does not hold exactly one element/],
    [PATCH('<wrap target="x"><group /></wrap>'), /the wrapping <group> has no id/],
    [PATCH('<wrap target="x"><group id="a"><b /></group></wrap>'), /the wrapping <group> holds content/],
  ]);
});

test("a set writes static attributes, bindings, events, v-if and v-show in their normal form, and unsets keys", async () => {
  await refusedAll([
    [PATCH('<set target="x" />'), /the set writes nothing/],
    [PATCH('<set target="x" id="y" />'), /a set writes id/],
    [PATCH('<set target="x" :id="y" />'), /a set writes :id/],
    [PATCH('<set target="x" v-for="a in b" />'), /a set writes v-for/],
    [PATCH('<set target="x" v-model="v" />'), /a set writes v-model/],
    [PATCH('<set target="x" v-else />'), /a set writes v-else/],
    [PATCH('<set target="x" v-else-if="a" />'), /a set writes v-else-if/],
    [PATCH('<set target="x" #item="s" />'), /a set writes #item/],
    [PATCH('<set target="x" v-text="t" />'), /a set writes v-text/],
    [PATCH('<set target="x" v-once />'), /a set writes v-once/],
    [PATCH('<set target="x" readOnly />'), /the set key readOnly is not in its normal form\n {2}fix: write it as read-only/],
    [PATCH('<set target="x" :readOnly="a" />'), /the set key :readOnly is not in its normal form/],
    [PATCH('<set target="x" @update:modelValue="a" />'), /the set key @update:modelValue is not in its normal form/],
    [PATCH('<set target="x" unset="" />'), /unset is empty/],
    [PATCH('<set target="x" unset="a,,b" />'), /unset holds "", which is not a key/],
    [PATCH('<set target="x" unset="readOnly" />'), /unset holds "readOnly", which is not a key in its normal form/],
    [PATCH('<set target="x" unset=":label" />'), /unset holds ":label"/],
    [PATCH('<set target="x" unset="id" />'), /unset holds id/],
    [PATCH('<set target="x" unset="a, a" />'), /unset holds a twice/],
    [PATCH('<set target="x" widget="d" unset="widget" />'), /the set writes widget and unsets it/],
    [PATCH('<set target="x" @click="go" unset="@click" />'), /the set writes @click and unsets it/],
  ]);
  // A set key passes the element policy: a refused attribute or form is ZN-E530.
  await refusedAll(
    [
      [PATCH('<set target="x" :style="s" />'), /:style, a binding of style/],
      [PATCH('<set target="x" href="javascript:go()" />'), /the scheme "javascript"/],
      [PATCH('<set target="x" :title.prop="t" />'), /the modifier \.prop/],
      [PATCH('<set target="x" title="a" :title="b" />'), /name one key, title/],
    ],
    "ZN-E530",
  );
  assert.deepEqual(((await read(PATCH('<set target="x" unset="@update:model-value, if, show" />'))) as { ops: { unset: string[] }[] }).ops[0]?.unset, ["@update:model-value", "if", "show"]);
});

test("an op's content is checked as a view's: the policy, and explicit ids once across the patch file", async () => {
  await refusedAll([[PATCH('<add target="x" place="end"><iframe /></add>'), /the element <iframe>, which views do not take/]], "ZN-E530");
  await refusedAll([[PATCH('<add target="x" place="end"><b id="a" /></add>\n    <swap target="y"><b id="a" /></swap>'), /the id "a" is written twice, first on line 3/]], "ZN-E533", 4);
  // A v-else at the top of an op's content follows the target's sibling: zn check judges it on the merged tree.
  assert.equal(typeof (await read(PATCH('<add target="x" place="below"><b v-else /></add>'))), "object");
});

test("withViews writes the patches sorted by id after the views, one patch per view, at most MAX_VIEW_PATCHES", async () => {
  assert.equal(MAX_VIEW_PATCHES, 512);
  await withScratch(async (dir) => {
    mkdirSync(join(dir, "views"));
    writeModule(dir, {
      "views/z_form.vue": '<template>\n  <form-view model="delivery:z"><field name="a" /></form-view>\n</template>\n',
      "views/order_form_delivery.vue": PATCH('<remove target="x" />'),
      "views/a_patch.vue": PATCH('<remove target="x" />', "delivery:z_form"),
    });
    const out = withViews(dir, HEAD);
    assert.deepEqual(Object.keys(out), ["format", "module", "views", "view_patches", "logic"]);
    assert.deepEqual(
      out.view_patches?.map((p) => p.id),
      ["delivery:a_patch", "delivery:order_form_delivery"],
    );
    assert.deepEqual(
      out.views?.map((v) => v.id),
      ["delivery:z_form"],
    );
    const off = withViews(dir, { ...HEAD, module: { ...HEAD.module, disabled: ["views/a_patch.vue"] } });
    assert.deepEqual(
      off.view_patches?.map((p) => p.id),
      ["delivery:order_form_delivery"],
      "a disabled patch is neither parsed nor written",
    );
    writeModule(dir, { "views/second.vue": PATCH('<remove target="y" />') });
    assert.throws(() => withViews(dir, HEAD), /ZN-E535: views\/second\.vue:2: a second patch of sales:order_form, beside views\/order_form_delivery\.vue/);
  });
  await withScratch(async (dir) => {
    const files: Record<string, string> = {};
    for (let i = 0; i < MAX_VIEW_PATCHES; i += 1) files[`views/p${String(i).padStart(3, "0")}.vue`] = PATCH('<remove target="x" />', `sales:v${i}`);
    writeModule(dir, files);
    assert.equal((withViews(dir, HEAD)).view_patches?.length, MAX_VIEW_PATCHES);
    writeModule(dir, { "views/p512.vue": PATCH('<remove target="x" />', "sales:v512") });
    assert.throws(() => withViews(dir, HEAD), /ZN-E535: views\/ holds 513 view patches, more than 512/);
    // The refusal comes at the 513th patch: a malformed file after it is never parsed.
    writeModule(dir, { "views/p999.vue": "<template><patch" });
    assert.throws(() => withViews(dir, HEAD), /ZN-E535: views\/ holds 513 view patches, more than 512/);
  });
});

test("an op's own values are bounded at MAX_VIEW_ATTR_BYTES before any grammar reads them, at the op's line", async () => {
  assert.equal(MAX_VIEW_ATTR_BYTES, 4096);
  const at = MAX_VIEW_ATTR_BYTES;
  const over = MAX_VIEW_ATTR_BYTES + 1;
  // At the bound the value reaches its grammar: a 4,096-byte unset key is a key, a 4,096-byte target a target.
  assert.deepEqual(((await read(PATCH(`<set target="x" unset="${"a".repeat(at)}" />`))) as { ops: { unset: string[] }[] }).ops[0]?.unset, ["a".repeat(at)]);
  assert.equal(((await read(PATCH(`<remove target="${"a".repeat(at)}" />`))) as { ops: { target: string }[] }).ops[0]?.target, "a".repeat(at));
  await refusedAll([
    [PATCH(`<remove target="${"a".repeat(over)}" />`), /<remove>'s target is 4097 bytes, more than 4096/],
    [PATCH(`<set target="x" unset="${"a".repeat(over)}" />`), /<set>'s unset is 4097 bytes, more than 4096/],
    [PATCH(`<move target="x" to="${"a".repeat(over)}" place="end" />`), /<move>'s to is 4097 bytes, more than 4096/],
    [PATCH(`<move target="x" to="y" place="index" index="${"1".repeat(over)}" />`), /<move>'s index is 4097 bytes/],
    [PATCH(`<add target="x" place="${"a".repeat(over)}"><b /></add>`), /<add>'s place is 4097 bytes/],
    // A value on a later line than its element is blamed at the element's line, the one the manifest keeps.
    [PATCH(`<remove\n      target="${"a".repeat(over)}" />`), /<remove>'s target is 4097 bytes/],
  ]);
  await refusedAll([[PATCH('<remove target="x" />', "a".repeat(over)), /<patch>'s view is 4097 bytes, more than 4096/]], "ZN-E535", 2);
});

test("a set and an op's content hold at most MAX_VIEW_ATTRS keys and values of MAX_VIEW_ATTR_BYTES, under the patch's code", async () => {
  assert.equal(MAX_VIEW_ATTRS, 64);
  const keys = (n: number): string => Array.from({ length: n }, (_, i) => `data-k${i}="v"`).join(" ");
  // A set counts its keys as the manifest holds them, `zn check`'s count: attributes, directives and unset keys, the
  // target apart.
  assert.equal(typeof (await read(PATCH(`<set target="x" ${keys(MAX_VIEW_ATTRS)} />`))), "object");
  assert.equal(typeof (await read(PATCH(`<set target="x" ${keys(MAX_VIEW_ATTRS - 3)} :title="t" @click="go" unset="widget" />`))), "object");
  assert.equal(typeof (await read(PATCH(`<set target="x" title="${"a".repeat(MAX_VIEW_ATTR_BYTES)}" />`))), "object");
  assert.equal(typeof (await read(PATCH(`<set target="x" v-if="${"a".repeat(MAX_VIEW_ATTR_BYTES)}" />`))), "object");
  assert.equal(typeof (await read(PATCH(`<add target="x" place="end"><b ${keys(MAX_VIEW_ATTRS)} /></add>`))), "object");
  assert.equal(typeof (await read(PATCH(`<add target="x" place="end"><b title="${"a".repeat(MAX_VIEW_ATTR_BYTES)}" /></add>`))), "object");
  await refusedAll([
    [PATCH(`<set target="x" ${keys(MAX_VIEW_ATTRS + 1)} />`), /the set writes 65 keys, more than 64/],
    [PATCH(`<set target="x" ${keys(MAX_VIEW_ATTRS - 2)} :title="t" @click="go" unset="widget" />`), /the set writes 65 keys, more than 64/],
    [PATCH(`<set target="x" unset="${Array.from({ length: MAX_VIEW_ATTRS + 1 }, (_, i) => `u${i}`).join(", ")}" />`), /the set writes 65 keys, more than 64/],
    [PATCH(`<set target="x" title="${"a".repeat(MAX_VIEW_ATTR_BYTES + 1)}" />`), /the attribute title's value is 4097 bytes, more than 4096/],
    [PATCH(`<set target="x" v-if="${"a".repeat(MAX_VIEW_ATTR_BYTES + 1)}" />`), /the expression of v-if is 4097 bytes, more than 4096/],
    [PATCH(`<add target="x" place="end"><b ${keys(MAX_VIEW_ATTRS + 1)} /></add>`), /<b> holds 65 attributes and directives, more than 64/],
    [PATCH(`<add target="x" place="end"><b title="${"a".repeat(MAX_VIEW_ATTR_BYTES + 1)}" /></add>`), /the attribute title's value is 4097 bytes/],
  ]);
});

test("an attribute's refusal names its element's line, also when the attribute stands on a later line", async () => {
  await refusedAll([
    [PATCH('<set target="x"\n      id="y" />'), /a set writes id/],
    [PATCH('<set target="x"\n      readOnly />'), /the set key readOnly is not in its normal form/],
    [PATCH('<remove target="x"\n      place="end" />'), /<remove> holds the attribute place/],
    [PATCH('<set target="x"\n      unset="a, a" />'), /unset holds a twice/],
  ]);
  await refusedAll([[PATCH('<add target="x" place="end"><b\n      href="/a" /></add>'), /<b> does not take the attribute href/]], "ZN-E530");
  await refusedAll([[PATCH('<add target="x" place="end"><b id="a" /></add>\n    <swap target="y"><b\n      id="a" /></swap>'), /the id "a" is written twice, first on line 3/]], "ZN-E533", 4);
});
