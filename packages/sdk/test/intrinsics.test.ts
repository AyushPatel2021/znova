// Module code shares the logic bundle's realm and runs its top level before any glue call, so it can replace
// a built-in the bundle's libraries would call (decisions 4 "Module code cannot replace what the bundle's
// libraries call"). `fixtures/intrinsics.ts` runs every glue path (actions and their write sets, mail
// options, the screen an action opens, checks, batch checks, computes, formulas, suggestions, the runtime's model registry, decimal
// errors) once, then again under each such patch alone, in a process of its own; every result must be the
// same as without the patch.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const FIXTURE = fileURLToPath(new URL("./fixtures/intrinsics.ts", import.meta.url));

interface Report {
  readonly baseline: string;
  readonly runs: readonly { readonly patch: string; readonly out: string }[];
}

type Result = { readonly ok: unknown } | { readonly error: string };

const report = JSON.parse(execFileSync(process.execPath, [FIXTURE], { encoding: "utf8", timeout: 60_000 })) as Report;
const baseline = JSON.parse(report.baseline) as Readonly<Record<string, Result>>;

function ok(name: string): unknown {
  const result = baseline[name];
  assert.ok(result !== undefined && "ok" in result, `${name}: ${JSON.stringify(result)}`);
  return result.ok;
}

function refused(name: string, code: string): void {
  const result = baseline[name];
  assert.ok(result !== undefined && "error" in result, `${name}: ${JSON.stringify(result)}`);
  assert.ok(result.error.startsWith(`Error: ${code}: `), `${name}: ${result.error}`);
}

test("without a patch, every glue path gives its result: the write set, the refusals, the columns", () => {
  const ws = ok("action: writes, read-your-writes, children, ref_many, create, message, mail") as { ops: { op: string; values?: Record<string, unknown> }[]; messages: string[] };
  assert.deepEqual(ws.ops.map((o) => o.op), ["update", "delete", "create", "update", "create", "send_mail", "send_mail", "update", "delete", "create", "update", "create", "send_mail", "send_mail"]);
  // Writes to one record merge into one update, a field written again after another op into a new one; reads see
  // the writes and the list changes.
  assert.deepEqual(ws.ops[0]?.values, { note: "1.00:2", amount: "1.00" });
  assert.deepEqual(ws.ops[3]?.values, { note: "1.00:2:2:2:5", tags: [11, 99] });
  assert.deepEqual(ws.ops[5], { op: "send_mail", mail: "crm:sent", record: 1, to: ["a@b.example"], cc: ["é@c.example"], bcc: ["z@d.example"], key: "k1", at: 5 });
  assert.deepEqual(ws.messages, ["hi", "hi"]);
  assert.deepEqual((ok("action: a child added, then removed") as { ops: { values?: unknown }[] }).ops[3]?.values, { note: "3" });
  assert.deepEqual((ok("action: ref_many set") as { ops: { values?: unknown }[] }).ops[0]?.values, { tags: [3, 4] });
  assert.deepEqual((ok("action: records told by what they are, deletes, a unique field") as { ops: unknown[] }).ops, [
    { op: "update", model: "crm:item", id: "1", values: { note: "x" } },
    { op: "create", model: "crm:tag", tmp: "new1", values: { item: 1, parent: 5, line: 20, data: { id: 3 }, list: [1, { id: 4 }] } },
    { op: "update", model: "crm:item", id: "1", values: { amount: "7.00", tags: [10, 11, { tmp: "new1" }] } },
    { op: "delete", model: "crm:line", id: "20" },
    { op: "delete", model: "crm:line", id: "21" },
    { op: "delete", model: "crm:item", id: "2" },
  ]);
  const read = (ok("action: what was written reads back, and what the run cannot know is refused") as { ops: { op: string; values?: { note?: string } }[] }).ops.find((o) => o.values?.note !== undefined);
  assert.deepEqual(read?.values?.note?.split(" | ").map((s) => s.slice(0, 60)), [
    "7",
    "ZN-M052: note is read of a record this run linked by its id: only its id is known, since the run loads records before the action starts",
    "ZN-M052: name is read of a record this run linked by its id: only its id is known, since the run loads records before the action starts",
    "new",
    "ZN-M052: id of a record this run creates is not known before it is saved: read only what the action gave it",
    "ZN-M052: scan is a file, which logic never receives",
    "ZN-M055: lines.add() was given a record, not field values: name each field to copy",
    "ZN-M052: note of a record this run creates is not read through a reference: use the value the action gave it",
    "ZN-M055: owner was given a text that is not an id: give a record or an id",
  ].map((s) => s.slice(0, 60)));
  refused("action: a delete of a child row without its model (ZN-M055)", "ZN-M055");
  refused("action: a value returned (ZN-M055)", "ZN-M055");
  assert.deepEqual((ok("action: a batch run") as { ops: { values?: unknown }[] }).ops[1]?.values, { note: "row 1 of 2" });
  refused("action: a field writes leaves out (ZN-M055)", "ZN-M055");
  refused("action: ref_many set takes an array (ZN-M055)", "ZN-M055");
  // No slot on the instance: the draft's `r` is not the recorder, so nothing reaches the write set through it.
  assert.deepEqual(ok("records and drafts own no property"), {
    row: { cols: { label: ["0:true:refused:2", "0:true:refused:1"] } },
    draft: { ops: [{ op: "update", model: "crm:item", id: "1", values: { note: "0:true" } }, { op: "update", model: "crm:item", id: "2", values: { note: "0:true" } }] },
  });
  assert.deepEqual(ok("fields named f and i"), { compute: { cols: { label: ["x:1.50", "y:2"] } }, formula: { cols: { total: ["3.00", "4.00"] } } });
  assert.deepEqual(ok("action fields named r and o"), { ops: [{ op: "update", model: "crm:item", id: "1", values: { o: "x!", r: "x!?" } }] });
  refused("action: a computed field (ZN-M055)", "ZN-M055");
  for (const name of Object.keys(baseline).filter((n) => n.startsWith("mail: "))) refused(name, "ZN-M108");
  assert.deepEqual(ok("check: one row fails"), [{ row: 0, field: "amount", message: "too low" }]);
  assert.deepEqual(ok("check: a batch check names rows by record and index"), [{ row: 1, field: "amount", message: "bad" }, { row: 0, field: "note", message: "m" }]);
  assert.deepEqual(ok("compute"), { cols: { total: ["2.50", "3.00"] } });
  assert.deepEqual(ok("formula"), { cols: { total: ["5.00", "6.00"] } });
  assert.deepEqual(ok("suggest"), ["2.50", "3.00"]);
  assert.deepEqual(ok("runtime: model, definition, twice"), { frozen: true, same: true, twice: true });
  assert.match((baseline["decimal: a bad rounding mode"] as { error: string }).error, /use half_up, half_even, down, up, floor, ceiling$/);
  // ctx.open (#919): the write set's `open`, the filter copied as given.
  assert.deepEqual((ok("open: a record, a view and a declared target") as { open: unknown }).open, { model: "crm:item", id: 1, view: "crm:item_form", target: "pane" });
  assert.deepEqual((ok("open: a created record") as { open: unknown }).open, { model: "crm:tag", id: { tmp: "new1" } });
  assert.deepEqual((ok("open: a related record under its model") as { open: unknown }).open, { model: "crm:item", id: 5 });
  const part = ["note", "=", "x"];
  assert.deepEqual((ok("open: a filter, copied, a part met twice") as { open: unknown }).open, { model: "crm:item", filter: { and: [["amount", ">=", 2], { not: ["note", "in", ["a", null]] }, { or: [part, part] }] } });
  for (const name of Object.keys(baseline).filter((n) => n.startsWith("open: ") && n.endsWith("(ZN-L633)"))) refused(name, "ZN-L633");
});

test("each patch module code could make before a glue call changes no result", () => {
  assert.deepEqual(report.runs.map((r) => r.patch), [
    "Array.prototype.map",
    "Array.prototype.push",
    "Array.prototype.filter",
    "Array.prototype.some",
    "Array.prototype.every",
    "Array.prototype.indexOf",
    "Array.prototype.findIndex",
    "Array.prototype.splice",
    "Array.prototype.join",
    "Array.prototype[Symbol.iterator]",
    "%ArrayIteratorPrototype%.next",
    "Object.keys",
    "Object.entries",
    "Object.freeze",
    "Object.hasOwn",
    "Object.prototype setter of a field name",
    "Object.prototype setter to",
    "Object.prototype setter cc",
    "Object.prototype setter bcc",
    "Object.prototype setter key",
    "Object.prototype setter at",
    "Object.prototype setter id",
    "Object.prototype setter f",
    "Object.prototype setter i",
    "Object.prototype setter r",
    "Object.prototype setter o",
    "Object.prototype accessor f giving a forged frame",
    "Object.prototype value w",
    "Object.prototype value of a draft's list changes",
    "Set.prototype.has",
    "Set.prototype.add",
    "Map.prototype.get",
    "Map.prototype.set",
    "Map.prototype.has",
    "WeakMap.prototype.get",
    "WeakMap.prototype.set",
    "BigInt.prototype.toString",
    "Function.prototype.call",
    "String.prototype.indexOf",
    "String.prototype.slice",
    "String.prototype.includes",
    "String.prototype.startsWith",
    "String.prototype.endsWith",
    "String.prototype.codePointAt",
    "String.prototype[Symbol.iterator]",
    "RegExp.prototype.test",
    "JSON.stringify",
    "Object.getPrototypeOf",
    "Object.getOwnPropertySymbols",
    "Object.setPrototypeOf",
    "Number.isFinite",
    "Set.prototype.delete",
    "Object.prototype value targets",
    "Object.prototype value unique",
    "Object.prototype setter model",
    "Object.prototype setter open",
  ]);
  for (const run of report.runs) {
    const out = JSON.parse(run.out) as Readonly<Record<string, Result>>;
    for (const name of Object.keys(baseline)) assert.deepEqual(out[name], baseline[name], `${run.patch} changed ${name}`);
  }
});
