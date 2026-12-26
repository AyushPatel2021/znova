// Secret fields: the SDK refuses at definition what `zn check` refuses (ZN-E139), so `zn-build` never writes
// the literal default of a secret into `dist/manifest.json`.

import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import type { FieldChain } from "../src/chain.ts";
import { f, model } from "../src/index.ts";
import { build, MODULE_TS, writeModule } from "./helpers.ts";

const HEAD = { label: "Contact", help: "A person" } as const;
const define = (chain: unknown): unknown => model("t:contact", { ...HEAD, fields: { other: chain as never } });

const KIND = /ZN-M047: only string, text and json fields can be secret, not [a-z_]+ \(zn check ZN-E139\)/;
const SHAPE = /ZN-M047: a secret field cannot be indexed or have a default \(zn check ZN-E139\)/;

test("a secret of another kind is refused", () => {
  const chains : FieldChain[] = [
    f.richText("A"),
    f.email("A"),
    f.phone("A"),
    f.url("A"),
    f.bool("A"),
    f.int("A"),
    f.decimal("A", 16, 2),
    f.money("A"),
    f.date("A"),
    f.datetime("A"),
    f.enum("A", { one: "One" }),
    f.ref("t:contact", "A"),
    f.refMany("t:contact", "A"),
    f.children("t:contact", "A").inverse("other"),
    f.file("A"),
  ];
  for (const chain of chains) assert.throws(() => define(chain.help("A field").pii(false).secret()), KIND);
});

test("an indexed or defaulted secret is refused", () => {
  const secret = f.string("Key").help("A key").pii(false).secret();
  assert.throws(() => define(secret.index()), SHAPE);
  assert.throws(() => define(secret.default("sk-live-1")), SHAPE);
  assert.throws(() => define(f.text("Note").help("A note").pii(false).default("x").secret()), SHAPE);
  assert.throws(() => f.string({ help: "A key", pii: false, secret: true, index: true }), SHAPE);
  assert.throws(() => f.string({ help: "A key", pii: false, secret: true, defaultFunction: "makeKey" }), SHAPE);
  assert.throws(() => f.json({ help: "A key", pii: false, secret: true, default: {} } as never), SHAPE);
});

test("string, text and json fields stay secret", () => {
  for (const chain of [f.string("A").max(64), f.text("A"), f.json("A")] as FieldChain[]) {
    define(chain.help("A field").pii(false).secret());
  }
});

test("a refused secret default reaches no dist", async () => {
  const root = mkdtempSync(join(tmpdir(), "zn-secret-"));
  const dir = writeModule(join(root, "t"), {
    "module.ts": MODULE_TS("t"),
    "models/contact.ts":
      'import { f, model } from "@znova/sdk";\n' +
      'export const Contact = model("t:contact", { label: "Contact", help: "A person", fields: { key: f.string("Key").help("A key").pii(false).secret().default("sk-live-1") } });\n',
  });
  try {
    await assert.rejects(() => build({ dir }), SHAPE);
    assert.equal(existsSync(join(dir, "dist")), false);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
