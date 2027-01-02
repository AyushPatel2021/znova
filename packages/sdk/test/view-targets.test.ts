// The target a view's element picks for its action (decisions 4.5 part 3): each of the action's declared
// targets is taken, any other is ZN-M223 at the element's line, a bound one at the binding's, in a view and in
// what a patch adds. Only this module's actions are judged, on the model the element reads.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { ActionJson, FieldJson, ManifestJson, ViewElementJson } from "../src/manifest.ts";
import { TARGET_NAMES } from "../src/targets.ts";
import { withViews } from "../src/view-files.ts";
import { build, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const action = (name: string, targets?: readonly string[]): ActionJson => ({ name, label: name, help: "Runs", function: name, ai: "never", records: "one", ...(targets === undefined ? {} : { targets }) });
const field = (name: string, type: FieldJson["type"]): FieldJson => ({ name, stable_id: 1, label: name, help: "A field", type, pii: false });

/** Module `crm`: leads with visits, each with actions of its own, and an action added to another module's model. */
const HEAD: ManifestJson = {
  format: 1,
  module: { name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Leads" },
  models: [
    {
      id: "crm:lead",
      stable_id: 1,
      label: "Lead",
      help: "A lead",
      fields: [field("name", { kind: "string" }), field("visits", { kind: "children", target: "crm:visit", inverse: "lead" }), field("people", { kind: "ref_many", target: "contacts:contact" })],
      actions: [action("plan", ["new", "pane"]), action("close")],
    },
    { id: "crm:visit", stable_id: 2, label: "Visit", help: "A visit", fields: [field("note", { kind: "string" })], actions: [action("plan", ["inline"])] },
  ],
  extensions: [{ target: "contacts:contact", fields: [], actions: [action("greet", ["new"])] }],
};

/** `HEAD` with the form `views/lead_form.vue` holding `body` from line 3 on. */
async function form(body: string, model = "crm:lead"): Promise<ManifestJson> {
  return withScratch(async (dir) => {
    writeModule(dir, { "views/lead_form.vue": `<template>\n  <form-view model="${model}">\n${body}\n  </form-view>\n</template>\n` });
    return withViews(dir, HEAD);
  });
}

/** Asserts that the form holding `body` is refused with exactly `message` and `fix`. */
async function refused(body: string, message: string, fix: string, model?: string): Promise<void> {
  await assert.rejects(() => form(body, model), (e: unknown) => {
    assert.ok(e instanceof Error);
    assert.equal(e.message, `ZN-M223: views/lead_form.vue:${message}\n  fix: ${fix}`);
    return true;
  });
}

test("a view picks any target its action declares, and the manifest keeps it as written", async () => {
  for (const target of ["new", "pane"]) {
    const out = await form(`<action-button action="plan" target="${target}" />`);
    const [button] = (out.views?.[0]?.template ?? []) as readonly ViewElementJson[];
    assert.deepEqual(button?.attributes, { action: "plan", target });
  }
  await form('<action-button action="close" target="current" />');
  await form('<action-button action="plan" /><action-button action="close" />');
});

test("a target the action does not declare is refused at the element's line", async () => {
  await refused('\n<action-button action="plan" target="main" />', "4: the action plan does not declare the target main", 'use one the action declares: new, pane; or add "main" to its target list');
  // An action that declares none allows `current` alone, every other target refused.
  for (const target of TARGET_NAMES.filter((t) => t !== "current")) {
    await refused(`<action-button action="close" target="${target}" />`, `3: the action close does not declare the target ${target}`, `use one the action declares: current; or add "${target}" to its target list`);
  }
  // Anything else is no target, a bare attribute and another case included.
  for (const [written, value] of [['target="popup"', "popup"], ['target="New"', "New"], ['target="new pane"', "new pane"], ['target=""', ""], ["target", ""]] as const) {
    await refused(`<action-button action="plan" ${written} />`, `3: ${JSON.stringify(value)} is not a target`, "use one the action declares: new, pane");
  }
});

test("a bound target is refused at the binding's line, whoever declares the action", async () => {
  const fix = 'write target="..." as a static value, one of the action\'s targets';
  for (const binding of [":target", "v-bind:target", "v-model:target"]) {
    for (const name of ["plan", "elsewhere"]) await refused(`<action-button action="${name}"\n ${binding}="where" />`, "4: <action-button> binds its target, which the build cannot see", fix);
  }
  // A link's own target is no action's.
  await form('<a href="/help" :target="where">Help</a><a href="/help" target="_blank">Help</a>');
});

test("an action is looked up on the model the element reads", async () => {
  const visit = (target: string): string => `<field name="visits"><div><action-button action="plan" target="${target}" /></div></field>`;
  await form(visit("inline"));
  await refused(visit("pane"), "3: the action plan does not declare the target pane", 'use one the action declares: inline; or add "pane" to its target list');
  // A plain field keeps the view's model; a ref_many leads to the extended one.
  await refused('<field name="name"><action-button action="plan" target="inline" /></field>', "3: the action plan does not declare the target inline", 'use one the action declares: new, pane; or add "inline" to its target list');
  await refused('<field name="people"><action-button action="greet" target="pane" /></field>', "3: the action greet does not declare the target pane", 'use one the action declares: new; or add "pane" to its target list');
  await refused('<action-button action="greet" target="pane" />', "3: the action greet does not declare the target pane", 'use one the action declares: new; or add "pane" to its target list', "contacts:contact");
});

test("what another module declares is left to zn check", async () => {
  // An action, a relation and a model this module does not declare; an object's inherited names are none of them.
  await form('<action-button action="archive" target="pane" /><action-button action="constructor" target="pane" /><action-button target="pane" />');
  await form('<field name="invoices"><action-button action="plan" target="main" /></field><field><action-button action="plan" target="main" /></field>');
  await form('<action-button action="plan" target="main" />', "sales:order");
});

test("a patch's own elements may not bind a target; the rest of them is zn check's", async () => {
  const patch = (ops: string): Promise<ManifestJson> =>
    withScratch(async (dir) => {
      writeModule(dir, { "views/order_patch.vue": `<template>\n  <patch view="sales:order_form">\n${ops}\n  </patch>\n</template>\n` });
      return withViews(dir, HEAD);
    });
  await patch('<add target="main" place="end"><action-button action="plan" target="main" /></add>');
  const bound = /^ZN-M223: views\/order_patch\.vue:3: <action-button> binds its target/;
  for (const op of [
    '<add target="main" place="end"><div><action-button action="plan" :target="where" /></div></add>',
    '<swap target="main"><action-button action="plan" :target="where" /></swap>',
    '<wrap target="main"><action-button id="go" action="plan" :target="where" /></wrap>',
  ]) {
    await assert.rejects(() => patch(op), (e: unknown) => e instanceof Error && bound.test(e.message), op);
  }
});

test("a build refuses a view's undeclared target and writes a declared one", async () => {
  await withScratch(async (dir) => {
    const view = (target: string): string => `<template>\n  <form-view model="crm:lead"><action-button action="plan" target="${target}" /></form-view>\n</template>\n`;
    const root = writeModule(dir, {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts":
        'import { f, model } from "@znova/sdk";\nexport const Lead = model("crm:lead", { label: "Lead", help: "A lead", fields: { name: f.string("Name").help("Who").pii(false) }, actions: { plan: { label: "Plan", help: "Plans a visit", ai: "never", records: "one", target: ["new", "pane"], run: () => undefined } } });\n',
      "views/lead_form.vue": view("main"),
    });
    await assert.rejects(() => build({ dir: root }), /ZN-M223: views\/lead_form\.vue:2: the action plan does not declare the target main/);
    writeModule(root, { "views/lead_form.vue": view("pane") });
    const { manifest } = await build({ dir: root });
    assert.deepEqual(manifest.views?.[0]?.template, [{ tag: "action-button", line: 2, attributes: { action: "plan", target: "pane" } }]);
  });
});
