// The AI contract's `untrusted` field flag (decisions 7.19 part 6): `.untrusted()` and the options form's
// `untrusted: true` record it on a kind that holds text, and refuse at build what `zn check` would: a kind
// without text (ZN-E251) first, else a value from module code or the framework (ZN-E450), as ZN-M047.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { emitTemplate } from "../src/emit.ts";
import { TEXT_KINDS } from "../src/fields.ts";
import { SchemaSet } from "../src/json-schema.ts";
import { defineModel, defineModule, f, model } from "../src/index.ts";
import { readJson, SPEC } from "./helpers.ts";

const HEAD = { label: "Ticket", help: "A request from outside" } as const;
const SUBJECT = f.string("Subject").help("The subject as the sender wrote it").pii(true);

test("the chain and the options form record untrusted on every kind that holds text", () => {
  const m = model("t:ticket", {
    ...HEAD,
    fields: {
      subject: SUBJECT.untrusted(),
      body: f.text("Body").help("The message as the sender wrote it").pii().untrusted(),
      page: f.richText("Page").help("The page as received").pii(false).untrusted(),
      sender: f.email("Sender").help("Who wrote").pii({ ai: true }).untrusted(),
      phone: f.phone("Phone").help("Their phone").pii({ sensitive: true }).untrusted(),
      site: f.url("Site").help("Their site").pii(false).untrusted().readonly().required(),
      raw: f.json("Raw").help("The headers as received").pii(false).untrusted(),
      attachment: f.file("Attachment").help("What came with it").pii(true).untrusted(),
      note: f.string("Note").help("Our own note").pii(false).default("none"),
    },
  });
  for (const name of ["subject", "body", "page", "sender", "phone", "site", "raw", "attachment"]) {
    assert.equal(m.fields[name]?.untrusted, true, name);
  }
  assert.equal(m.fields["note"]?.untrusted, undefined, "left out when not declared");
  const legacy = defineModel("t:mail", {
    label: "Mail",
    help: "A message",
    fields: {
      body: f.text({ help: "The body", pii: true, untrusted: true }),
      raw: f.json({ help: "Headers", pii: false, untrusted: true }),
      attachment: f.file({ help: "An attachment", pii: true, untrusted: true }),
      plain: f.string({ help: "Ours", pii: false, untrusted: false }),
    },
  });
  assert.deepEqual(
    [legacy.fields.body.untrusted, legacy.fields.raw.untrusted, legacy.fields.attachment.untrusted, legacy.fields.plain.untrusted],
    [true, true, true, undefined],
  );
});

test("the manifest writes untrusted beside ai, only when set, and the schema accepts it", () => {
  const m = model("t:ticket", { ...HEAD, fields: { body: f.text("Body").help("The message").pii({ ai: true }).untrusted(), note: f.text("Note").help("Ours").pii(false) } });
  const module = defineModule({ name: "t", version: "0.1.0", framework: "^0.1", label: "T", summary: "Test module", depends: [] });
  const template = emitTemplate({ module, models: [m], extensions: [], security: undefined, schedules: [] });
  const [body, note] = template.models?.[0]?.fields ?? [];
  assert.deepEqual(Object.keys(body ?? {}), ["name", "stable_id", "label", "help", "type", "pii", "ai", "untrusted"]);
  assert.equal(body?.untrusted, true);
  assert.equal(note !== undefined && "untrusted" in note, false);

  const schemas = new SchemaSet(SPEC);
  const manifest = readJson(join(SPEC, "examples", "contacts", "dist/manifest.json")) as { models: { fields: Record<string, unknown>[] }[] };
  const flagged = JSON.parse(JSON.stringify(manifest)) as typeof manifest;
  const notes = flagged.models[0]?.fields[5];
  assert.equal(notes?.["name"], "notes");
  if (notes !== undefined) notes["untrusted"] = true;
  assert.deepEqual(schemas.validate("manifest.schema.json", flagged), []);
  if (notes !== undefined) notes["untrusted"] = "yes";
  assert.notEqual(schemas.validate("manifest.schema.json", flagged).length, 0);
});

test("untrusted is refused where zn check would refuse it, the kind first", () => {
  const field = (chain: unknown): unknown => model("t:ticket", { ...HEAD, fields: { subject: SUBJECT, other: chain as never } });
  const asUntrusted = (chain: unknown): unknown => (chain as { untrusted(): unknown }).untrusted();
  const kinds: [string, unknown][] = [
    ["bool", f.bool("Done").help("Whether done")],
    ["int", f.int("Count").help("How many")],
    ["decimal", f.decimal("Rate", 9, 2).help("A rate")],
    ["money", f.money("Amount").help("How much")],
    ["date", f.date("Day").help("A day").pii(false)],
    ["datetime", f.datetime("At").help("When").pii(false)],
    ["enum", f.enum("State", { open: "Open" }).help("Where it is")],
    ["ref", f.ref("t:ticket", "Parent").help("Another ticket")],
    ["ref_many", f.refMany("t:ticket", "Related").help("Other tickets")],
    ["children", f.children("t:ticket", "Replies").help("Replies").inverse("parent")],
  ];
  for (const [kind, chain] of kinds) {
    assert.equal(TEXT_KINDS.has(kind), false, kind);
    assert.throws(() => field(asUntrusted(chain)), new RegExp(`ZN-M047: a ${kind} field holds no text, so it cannot be untrusted \\(zn check ZN-E251\\)`), kind);
  }
  // @ts-expect-error a number holds no text, so the chain has no .untrusted()
  assert.throws(() => f.int("N").help("A number").untrusted(), /ZN-E251/);
  const options = (def: unknown): unknown => defineModel("t:mail", { label: "Mail", help: "A message", fields: { other: def as never } });
  assert.throws(() => options(f.int({ help: "How many", untrusted: true } as never)), /ZN-M047: a int field holds no text[^]*ZN-E251/);

  const source: [() => unknown, RegExp][] = [
    [() => field(f.string("Key").help("A key").pii(false).secret().untrusted()), /ZN-M047: a secret field never reaches an AI path, so it cannot be untrusted \(zn check ZN-E450\)/],
    [() => options(f.text({ help: "Computed", pii: false, untrusted: true, compute: { function: "computeIt", depends: ["x"] } })), /a computed field's value comes from module code[^]*ZN-E450/],
    [() => options(f.text({ help: "Defaulted", pii: false, untrusted: true, defaultFunction: "fillIt" })), /a field with a function default[^]*ZN-E450/],
    [() => field(f.string("Number").help("Given by the framework").pii(false).readonly().max(32).sequence({ format: "T-{n:5}" }).untrusted()), /a numbered field's value comes from the framework[^]*ZN-E450/],
    // A computed json field holds text, so the source decides: ZN-E450.
    [() => options(f.json({ help: "Data", pii: false, untrusted: true, compute: { function: "computeIt", depends: ["x"] } })), /a computed field's value[^]*ZN-E450/],
  ];
  for (const [define, message] of source) assert.throws(define, message);
});

test("a computed chain is refused through the model's computes", () => {
  assert.throws(
    () =>
      model("t:ticket", {
        ...HEAD,
        fields: { subject: SUBJECT, summary: f.text("Summary").help("A summary").pii(false).computed().untrusted() },
        computes: { summary: { uses: (o: { subject: string }) => [o.subject], get: (o: { subject: string }) => o.subject } },
      } as never),
    /a computed field's value comes from module code[^]*ZN-E450/,
  );
});
