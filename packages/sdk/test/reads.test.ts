// What an action reads back of what it wrote, and what a run refuses instead of reading as `undefined`
// (#980; decisions 4 "Module authoring"): file fields, rows and records of this run, written references,
// records given as values, `set()` of a `ref_many`, and what a compute may return.

import assert from "node:assert/strict";
import { test } from "node:test";

import { glue, visibleFields } from "../src/glue.ts";
import { f, model } from "../src/index.ts";
import type { Batch, Nested, Params } from "../src/logic-types.ts";
import type { ManifestJson } from "../src/manifest.ts";
import * as records from "../src/records.ts";

const FIELDS = {
  state: { k: "enum", w: true },
  payload: { k: "json", w: true },
  scan: { k: "file" },
  customer: { k: "ref", t: "t:contact", w: true },
  invoice: { k: "ref", t: "t:invoice", w: true },
  tags: { k: "ref_many", t: "t:tag", w: true },
  marks: { k: "ref_many", t: "t:tag", w: true },
  lines: { k: "children", t: "t:line", inv: "order", w: true },
} as unknown as records.Shape;
const LINE = { labels: { k: "ref_many", s: { name: { k: "string" } } }, qty: { k: "decimal" }, total: { k: "decimal" }, item: { k: "ref", a: ["name"] }, data: { k: "json" }, order: { k: "ref", s: { state: { k: "enum" } } } };
const READS = {
  state: { k: "enum" },
  customer: { k: "ref", s: { name: { k: "string" } }, a: ["phone"] },
  tags: { k: "ref_many", s: { name: { k: "string" } }, a: ["color"] },
  lines: { k: "children", s: LINE, a: ["note"] },
} as unknown as records.Shape;
const PARAMS = { now: 0, today: 0, tz: "UTC", user: "7", company: "3", companies: ["3"], args: {} } as unknown as Params;

type Any = Record<string, unknown>;
type Rel = Any & { readonly id: bigint };
type List = readonly Rel[] & { add(v: unknown): unknown; remove(v: unknown): void; set(v: unknown): void };
interface Order {
  readonly id: bigint;
  state: unknown;
  payload: unknown;
  scan: unknown;
  customer: Rel | bigint | string | null;
  invoice: Rel | bigint | null;
  readonly tags: List;
  readonly marks: List;
  readonly lines: List;
  set(values: unknown): void;
}
interface Ctx {
  create(model: string, values: unknown): Rel;
  delete(first: unknown, second?: unknown): void;
}
interface Op {
  readonly op: string;
  readonly model: string;
  readonly values?: Readonly<Any>;
}

function nested(offsets: readonly number[], ids: readonly bigint[], cols: object = {}): Nested {
  return { length: ids.length, offsets: Uint32Array.from(offsets), cols: { id: BigInt64Array.from(ids), ...cols }, valid: {} } as unknown as Nested;
}

/** Orders 1 and 2 of contacts 5 (A) and 6 (B); tag 70 and line 7 on the first. */
function batch(): Batch {
  return {
    length: 2,
    cols: {
      id: BigInt64Array.from([1n, 2n]),
      state: ["draft", "draft"],
      customer: nested([0, 1, 2], [5n, 6n], { name: ["A", "B"] }),
      tags: nested([0, 1, 1], [70n], { name: ["red"] }),
      lines: nested([0, 1, 1], [7n], { qty: ["2"], total: ["4.00"], labels: nested([0, 0], [], { name: [] }), item: BigInt64Array.from([30n]), data: ["{}"], order: nested([0, 1], [1n], { state: ["draft"] }) }),
    },
    valid: {},
  } as unknown as Batch;
}

function run(body: (orders: readonly [Order, Order], ctx: Ctx) => void): readonly Op[] {
  const set = records.action((rows, ctx) => void body(rows as [Order, Order], ctx as Ctx), true, "t:order", READS, FIELDS, batch(), PARAMS);
  return set.ops as unknown as readonly Op[];
}

// ── Files ──

test("a file field of a draft is refused, read or set, never undefined", () => {
  run(([a]) => {
    assert.throws(() => a.scan, /ZN-M052: scan is a file, which logic never receives/);
    assert.throws(() => void (a.scan = 5n), /ZN-M055: scan is a file, which logic never receives/);
    assert.throws(() => a.set({ scan: 5n }), /ZN-M055: scan is a file/);
  });
});

test("the glue names the file fields of an action's model, and only as files", () => {
  const field = (name: string, kind: string): object => ({ name, label: name, help: "h", type: { kind } });
  const manifest = { module: { name: "t" }, models: [{ id: "t:order", label: "O", help: "h", fields: [field("note", "text"), field("scan", "file")] }] } as unknown as ManifestJson;
  const text = glue(manifest, { entries: [{ kind: "action", model: "t:order", name: "go", uses: [], batch: false }] }, visibleFields(manifest, []));
  const data = JSON.parse(JSON.parse(/__znRecords\.frozenJson\((".*")\);/.exec(text)?.[1] ?? '""') as string) as unknown[];
  assert.deepEqual(data[1], { note: { k: "text", w: true }, scan: { k: "file" } });
});

// ── Rows and records of this run ──

test("a row just added reads what it was given; what only the save decides throws", () => {
  run(([a, b]) => {
    const made = a.lines.add({ qty: "9", item: b.customer, data: { n: 1 }, note: "x" });
    const row = a.lines[1] as Rel;
    assert.equal(row["qty"], "9");
    assert.equal((row["item"] as Rel).id, 6n);
    assert.deepEqual(row["data"], { n: 1 });
    assert.equal((row["order"] as Rel).id, 1n);
    assert.equal((row["order"] as Rel)["state"], "draft");
    const unknown = (name: string): RegExp => new RegExp(`ZN-M052: ${name} of a record this run creates is not known before it is saved`);
    assert.throws(() => row.id, unknown("id"));
    assert.throws(() => row["total"], unknown("total"));
    assert.throws(() => row["created_at"], unknown("created_at"));
    // As on a loaded row of the list: only what `uses` declares.
    assert.throws(() => row["note"], /ZN-M052: note is read but not declared in uses/);
    a.lines.remove(row);
    assert.throws(() => a.lines.remove(b.lines.add({})), /ZN-M055/);
    void made;
  });
});

test("a value given to a new row reads as its field does: an id as a record, json as a copy", () => {
  run(([a], ctx) => {
    const data = { n: 1 };
    a.lines.add({ item: 31n, data });
    a.lines.add({ item: ctx.create("t:item", { name: "New" }) });
    a.lines.add({ item: null });
    data.n = 2;
    const [, byId, created, none] = a.lines as unknown as readonly [Rel, Rel, Rel, Rel];
    assert.equal((byId["item"] as Rel).id, 31n);
    assert.throws(() => (byId["item"] as Rel)["name"], /ZN-M052: name is read of a record this run linked by its id/);
    assert.deepEqual(byId["data"], { n: 1 });
    assert.throws(() => (created["item"] as Rel).id, /ZN-M052: id of a record this run creates/);
    assert.equal(none["item"], null);
  });
});

test("a system column uses declares through a relation is refused on a new or linked record as any other value", () => {
  const stamped = { created_at: { k: "datetime" } };
  const reads = { customer: { k: "ref", s: stamped }, lines: { k: "children", s: stamped } } as unknown as records.Shape;
  const rows = { length: 1, cols: { id: BigInt64Array.from([1n]), customer: nested([0, 0], [], { created_at: Float64Array.from([]) }), lines: nested([0, 0], [], { created_at: Float64Array.from([]) }) }, valid: {} } as unknown as Batch;
  let ran = false;
  records.action((o) => {
    const a = o as Order;
    a.lines.add({});
    a.customer = 9n;
    assert.throws(() => a.lines[0]?.["created_at"], /ZN-M052: created_at of a record this run creates/);
    assert.throws(() => (a.customer as Rel)["created_at"], /ZN-M052: created_at is read of a record this run linked/);
    ran = true;
  }, false, "t:order", reads, FIELDS, rows, PARAMS);
  assert.ok(ran);
});

test("a value .add() cannot take is refused by its field's name before anything is written", () => {
  const cases: readonly (readonly [object, RegExp])[] = [
    [{ item: "base.eur" }, /^Error: ZN-M055: item was given a text that is not an id/],
    [{ item: true }, /^Error: ZN-M055: item was given a boolean that is not an id/],
    [{ item: { id: 5n } }, /^Error: ZN-M055: item was given an object/],
    [{ labels: ["base.red"] }, /^Error: ZN-M055: labels was given a text that is not an id/],
    [{ labels: 70n }, /^Error: ZN-M055: labels is a list of records/],
  ];
  for (const [values, why] of cases) {
    const ops = run(([a]) => {
      assert.throws(() => a.lines.add(values), why);
      assert.equal(a.lines.length, 1);
    });
    assert.deepEqual(ops, [], "a caught refusal leaves no op");
  }
});

test("a ref_many given to a new row reads back as records", () => {
  const ops = run(([a], ctx) => {
    a.lines.add({ labels: [70n, a.tags[0], ctx.create("t:tag", {})] });
    const labels = a.lines[1]?.["labels"] as readonly Rel[];
    assert.deepEqual(labels.slice(0, 2).map((t) => t.id), [70n, 70n]);
    assert.equal(labels[1]?.["name"], "red");
    assert.throws(() => labels[0]?.["name"], /ZN-M052: name is read of a record this run linked by its id/);
    assert.throws(() => labels[2]?.id, /ZN-M052: id of a record this run creates/);
  });
  assert.deepEqual(ops[1]?.values, { labels: [70, 70, { tmp: "new1" }], order: 1 });
});

// ── Records the run deleted ──

test("a record the run deleted leaves its lists at once, and remove() of it sends no second delete", () => {
  const ops = run(([a], ctx) => {
    const line = a.lines[0];
    const made = a.lines.add({ qty: "1" });
    ctx.delete(made);
    assert.deepEqual(a.lines.map((l) => l.id), [7n]);
    a.lines.remove(made);
    ctx.delete("t:line", line);
    assert.equal(a.lines.length, 0);
    a.lines.remove(line);
    ctx.delete("t:tag", 70n);
    assert.equal(a.tags.length, 0);
    a.tags.add(71n);
    assert.deepEqual(a.tags.map((t) => t.id), [71n]);
  });
  assert.deepEqual(ops.filter((op) => op.op === "delete").map((op) => op.model), ["t:line", "t:line", "t:tag"]);
  assert.deepEqual(ops.at(-1)?.values, { tags: [71] }, "a list written later does not name the deleted record");
});

test("a list read between deletes loses each row once, also one whose id is past the safe integers", () => {
  const big = 9007199254740993n;
  const rows = { length: 1, cols: { id: BigInt64Array.from([1n]), lines: nested([0, 4], [7n, big, big - 1n, 9n], { qty: ["1", "2", "3", "4"] }) }, valid: {} } as unknown as Batch;
  const reads = { lines: { k: "children", s: { qty: { k: "decimal" } } } } as unknown as records.Shape;
  const set = records.action((o, c) => {
    const a = o as Order;
    const ids = () => a.lines.map((l) => l.id);
    const [first, large] = a.lines;
    a.lines.remove(large);
    assert.deepEqual(ids(), [7n, big - 1n, 9n]);
    assert.deepEqual(ids(), [7n, big - 1n, 9n]);
    const made = a.lines.add({ qty: "5" });
    (c as Ctx).delete("t:line", 9n);
    assert.deepEqual(a.lines.map((l) => l["qty"]), ["1", "3", "5"]);
    a.lines.remove(made);
    a.lines.remove(first);
    a.lines.remove(first);
    assert.deepEqual(ids(), [big - 1n]);
  }, false, "t:order", reads, FIELDS, rows, PARAMS);
  const deletes = (set.ops as unknown as readonly { op: string; id: unknown }[]).filter((op) => op.op === "delete").map((op) => op.id);
  assert.deepEqual(deletes, ["9007199254740993", "9", { tmp: "new1" }, "7"]);
});

test("a delete under another model with the same id takes no row out of a list", () => {
  run(([a], ctx) => {
    ctx.delete("t:contact", 7n);
    ctx.delete("t:contact", 70n);
    assert.deepEqual([a.lines.length, a.tags.length], [1, 1]);
  });
});

// ── Written references ──

test("a relation to a model the module does not see refuses every field but the id, loaded or written", () => {
  const fields = { region: { k: "ref", t: "x:region", w: true }, areas: { k: "ref_many", t: "x:region", w: true } } as unknown as records.Shape;
  const reads = { region: { k: "ref" }, areas: { k: "ref_many" } } as unknown as records.Shape;
  const rows = { length: 1, cols: { id: BigInt64Array.from([1n]), region: BigInt64Array.from([4n]), areas: nested([0, 1], [6n]) }, valid: {} } as unknown as Batch;
  let ran = false;
  records.action((o, c) => {
    const a = o as { region: Rel | bigint; readonly areas: List };
    assert.equal(a.areas[0]?.id, 6n);
    assert.throws(() => a.areas[0]?.["name"], /ZN-M052: name is read but not declared in uses \(only the id of this record is\)/);
    const read = (name: string) => () => (a.region as Rel)[name];
    assert.equal(read("id")(), 4n);
    for (const name of ["name", "version"]) assert.throws(read(name), new RegExp(`ZN-M052: ${name} is read but not declared in uses \\(only the id of this record is\\)`));
    a.region = 5n;
    assert.equal(read("id")(), 5n);
    assert.throws(read("name"), /ZN-M052: name is read of a record this run linked by its id/);
    a.region = (c as Ctx).create("x:region", { name: "N" });
    assert.throws(read("name"), /ZN-M052: name of a record this run creates is not read through a reference/);
    ran = true;
  }, false, "t:order", reads, fields, rows, PARAMS);
  assert.ok(ran);
});

test("a path ending in a system column refuses the other names too, also when the module does not see the model", () => {
  // `uses: (o) => [o.region.id, o.areas.version]`: the glue gives shapes without a field, and no absent names.
  const fields = { region: { k: "ref", t: "x:region", w: true }, areas: { k: "ref_many", t: "x:region", w: true } } as unknown as records.Shape;
  const reads = { region: { k: "ref", s: {} }, areas: { k: "ref_many", s: { version: { k: "int" } } } } as unknown as records.Shape;
  const rows = { length: 1, cols: { id: BigInt64Array.from([1n]), region: nested([0, 1], [4n]), areas: nested([0, 1], [6n], { version: BigInt64Array.from([2n]) }) }, valid: {} } as unknown as Batch;
  let ran = false;
  records.action((o) => {
    const a = o as { region: Rel; readonly areas: List };
    assert.equal(a.region.id, 4n);
    assert.throws(() => a.region["name"], /ZN-M052: name is read but not declared in uses \(only the id of this record is\)/);
    assert.throws(() => a.region["version"], /ZN-M052: version is read but not declared in uses/);
    assert.deepEqual([a.areas[0]?.id, a.areas[0]?.["version"]], [6n, 2n]);
    assert.throws(() => a.areas[0]?.["name"], /ZN-M052: name is read but not declared in uses$/);
    ran = true;
  }, false, "t:order", reads, fields, rows, PARAMS);
  assert.ok(ran);
});

test("a written ref reads as a record: the loaded one of that id, the one given, or one known by its id only", () => {
  const ops = run(([a, b], ctx) => {
    const loaded = a.customer as Rel;
    a.customer = b.customer;
    assert.equal((a.customer as Rel)["name"], "B", "a record given reads what it holds");
    a.customer = 5n;
    assert.equal(a.customer, loaded, "the id it was loaded with is the loaded record");
    a.set({ customer: "9" });
    assert.equal((a.customer as Rel).id, 9n);
    assert.equal(a.customer, a.customer, "one object per write");
    for (const name of ["name", "phone", "version"]) assert.throws(() => (a.customer as Rel)[name], new RegExp(`ZN-M052: ${name} is read of a record this run linked by its id`));
    a.customer = ctx.create("t:contact", { name: "C" });
    for (const name of ["id", "name", "version"]) assert.throws(() => (a.customer as Rel)[name], new RegExp(`ZN-M052: ${name} of a record this run creates is not read through a reference: use the value the action gave it`));
    b.customer = a.customer;
    a.customer = null;
    assert.equal(a.customer, null);
  });
  assert.deepEqual(ops.slice(-2).map((op) => op.values), [{ customer: { tmp: "new1" } }, { customer: null }]);
});

test("a relation uses does not declare reads after it is written, its fields refused by name", () => {
  const ops = run(([a, b], ctx) => {
    assert.throws(() => a.invoice, /ZN-M052: invoice is read but not declared in uses/);
    a.invoice = 40n;
    const linked = a.invoice as unknown as Rel;
    assert.equal(linked.id, 40n);
    assert.throws(() => linked["number"], /ZN-M052: number is read of a record this run linked by its id/);
    assert.equal(typeof String(Object.keys(linked)), "string");
    b.invoice = linked;
    a.invoice = ctx.create("t:invoice", {});
    assert.throws(() => (a.invoice as unknown as Rel)["number"], /ZN-M052: number of a record this run creates is not read through a reference/);
    a.marks.set([80n]);
    assert.throws(() => a.marks[0]?.["name"], /ZN-M052: name is read of a record this run linked by its id/);
  });
  assert.deepEqual(ops.find((op) => op.op === "update" && op.values?.["invoice"] === 40)?.values, { invoice: 40 });
});

test("a created record in a ref_many reads as a record of this run, and is still the one it stands for", () => {
  const ops = run(([a], ctx) => {
    const made = ctx.create("t:tag", { name: "New" });
    a.tags.add(made);
    const read = a.tags[1] as Rel;
    assert.throws(() => read.id, /ZN-M052: id of a record this run creates/);
    assert.throws(() => read["name"], /ZN-M052: name of a record this run creates/);
    a.tags.add(read);
    assert.equal(a.tags.length, 2);
    a.tags.remove(read);
    assert.deepEqual(a.tags.map((t) => t.id), [70n]);
    ctx.delete(read);
  });
  assert.deepEqual(ops.map((op) => [op.op, op.model]), [["create", "t:tag"], ["update", "t:order"], ["delete", "t:tag"]]);
});

// ── Text for a reference ──

test("a text given to a reference is an id in decimal digits; a shipped key is refused, not sent", () => {
  const refused = /ZN-M055: customer was given a text that is not an id: give a record or an id \(a shipped key is no id\)/;
  assert.throws(() => run(([a]) => void (a.customer = "base.eur")), refused);
  assert.throws(() => run(([a]) => a.set({ customer: "" })), refused);
  assert.throws(() => run(([a]) => a.tags.set(["base.red"])), /ZN-M055: tags was given a text that is not an id/);
  assert.throws(() => run(([a]) => a.tags.add("base.red")), /ZN-M055: tags was given a text that is not an id/);
  // `ctx.user` and `ctx.company` are ids as text.
  assert.deepEqual(run(([a]) => void (a.customer = "7"))[0]?.values, { customer: "7" });
});

// ── Records given as values ──

test("a record given as values is refused: it holds none of its own to copy", () => {
  const refused = (what: string): RegExp => new RegExp(`ZN-M055: ${what} was given a record, not field values: name each field to copy`);
  assert.throws(() => run(([a]) => a.lines.add(a.lines[0])), refused("lines\\.add\\(\\)"));
  assert.throws(() => run(([a], ctx) => ctx.create("t:line", a.lines[0])), refused("ctx\\.create\\(t:line\\)"));
  assert.throws(() => run(([a, b]) => a.set(b)), refused("set\\(\\)"));
  assert.throws(() => run(([a], ctx) => ctx.create("t:line", (a.lines[0] as Rel)["item"])), refused("ctx\\.create\\(t:line\\)"));
  assert.throws(() => run((_, ctx) => ctx.create("t:line", ctx.create("t:line", {}))), refused("ctx\\.create\\(t:line\\)"));
});

// ── set() ──

test("set() gives a ref_many its whole list, as its own set() does", () => {
  const ops = run(([a, b]) => {
    a.set({ state: "done", tags: [70n, b.customer], marks: [] });
    assert.deepEqual(a.tags.map((t) => t.id), [70n, 6n]);
    assert.equal(a.marks.length, 0);
    assert.throws(() => a.set({ tags: 70n }), /ZN-M055: tags is a list of records/);
    assert.throws(() => a.set({ lines: [] }), /ZN-M055: lines is a children field: change it with \.add\(\) and \.remove\(\)/);
  });
  assert.deepEqual(ops.map((op) => op.values), [{ state: "done", tags: [70, 6], marks: [] }]);
});

// ── What a compute returns ──

test("a compute out of its column's range is refused, never wrapped", () => {
  const one = { length: 1, cols: { id: BigInt64Array.from([1n]) }, valid: {} } as unknown as Batch;
  const of = (k: string, value: unknown): unknown => records.compute(() => value, "n", { k } as records.Col, {}, one).cols["n"];
  const top = 2n ** 63n;
  assert.deepEqual(of("int", top - 1n), BigInt64Array.from([top - 1n]));
  assert.deepEqual(of("int", -top), BigInt64Array.from([-top]));
  for (const value of [top, -top - 1n, String(top)]) assert.throws(() => of("int", value), /^TypeError: n: the value is outside the 64-bit whole numbers an int holds$/);
  assert.deepEqual(of("date", 2 ** 31 - 1), Int32Array.from([2 ** 31 - 1]));
  assert.throws(() => of("date", "secret text"), /^TypeError: n: expected days since 1970-01-01, a whole number$/);
  for (const value of [2 ** 31, -(2 ** 31) - 1]) assert.throws(() => of("date", value), /^TypeError: n: the value is outside the days a date holds$/);
});

test("a compute returns a value, never a promise: refused at definition, and as json at run time", () => {
  const one = { length: 1, cols: { id: BigInt64Array.from([1n]) }, valid: {} } as unknown as Batch;
  const json = (value: unknown): unknown => records.compute(() => value, "data", { k: "json" }, {}, one).cols["data"];
  assert.deepEqual(json({ a: [1, null] }), ['{"a":[1,null]}']);
  assert.deepEqual(json(null), [null]);
  for (const value of [Promise.resolve(1), new Map(), { at: 5n }]) assert.throws(() => json(value), /data(\.at)? is /);
  const define = (sections: object): unknown =>
    model("t:order", {
      label: "Order",
      help: "An order",
      fields: { note: f.string("Note").help("A note").pii(false), size: f.int("Size").help("Its size").computed(), kept: f.int("Kept").help("A number") },
      computes: { size: { uses: (o: { note: unknown }) => [o.note], get: () => 1n } } as never,
      ...sections,
    } as never);
  const uses = (o: { note: unknown }): unknown[] => [o.note];
  define({});
  assert.throws(() => define({ computes: { size: { uses, get: async () => 1n } } }), /ZN-M047: computes\.size of t:order: get is an async or a generator function/);
  assert.throws(() => define({ defaults: { kept: { get: async () => 1n } } }), /ZN-M047: defaults\.kept of t:order: get is an async or a generator function/);
  assert.throws(() => define({ checks: { fine: { uses, async test() { return true; }, message: "m" } } }), /ZN-M047: check fine of t:order: test is an async or a generator function/);
});
