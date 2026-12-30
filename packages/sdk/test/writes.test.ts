// What an action writes, and in which order (#977, #980; decisions 4 "Module authoring"): which record a
// delete names, when a later change joins a record's update op, `ref_many` lists with created records, a
// create whose field kinds the glue does not know, what an action may return, and `children` `remove`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { glue, uniqueFields, visibleFields } from "../src/glue.ts";
import { f, model } from "../src/index.ts";
import type { Batch, Nested, Params } from "../src/logic-types.ts";
import type { ManifestJson } from "../src/manifest.ts";
import * as records from "../src/records.ts";

const FIELDS = {
  state: { k: "enum", w: true },
  rank: { k: "int", w: true },
  note: { k: "text", w: true },
  payload: { k: "json", w: true },
  invoice: { k: "ref", t: "t:invoice", w: true },
  customer: { k: "ref", t: "t:contact", w: true },
  tags: { k: "ref_many", t: "t:tag", w: true },
  lines: { k: "children", t: "t:line", inv: "order", w: true },
} as const;
const READS = { state: { k: "enum" }, customer: { k: "ref" }, spare: { k: "ref" }, tags: { k: "ref_many", s: { name: { k: "string" } }, a: ["color"] }, lines: { k: "children" } } as const;
const PARAMS = { now: 0, today: 0, tz: "UTC", user: "7", company: "3", companies: ["3"], args: {} } as unknown as Params;

type List = readonly { readonly id: bigint }[] & { add(v: unknown): unknown; remove(v: unknown): void; set(v: unknown): void };
interface Order {
  readonly id: bigint;
  state: unknown;
  rank: unknown;
  note: unknown;
  payload: unknown;
  invoice: unknown;
  customer: unknown;
  readonly spare: { readonly id: bigint };
  readonly tags: List;
  readonly lines: List;
  set(values: object): void;
}
interface Ctx {
  create(model: string, values: object): unknown;
  delete(first: unknown, second?: unknown): void;
  readonly after: { mail(id: string, record: unknown): void };
}
interface Op {
  readonly op: string;
  readonly model: string;
  readonly id?: unknown;
  readonly tmp?: string;
  readonly values?: Readonly<Record<string, unknown>>;
}

function nested(offsets: readonly number[], ids: readonly bigint[], cols: object = {}): Nested {
  return { length: ids.length, offsets: Uint32Array.from(offsets), cols: { id: BigInt64Array.from(ids), ...cols }, valid: {} } as unknown as Nested;
}

/** Orders 1 and 2 of customers 5 and 6: tags 70 and 71 on the first, lines 7 and 8 on the first and 9 on the second. */
function batch(): Batch {
  return {
    length: 2,
    cols: {
      id: BigInt64Array.from([1n, 2n]),
      state: ["draft", "draft"],
      customer: BigInt64Array.from([5n, 6n]),
      spare: BigInt64Array.from([72n, 73n]),
      tags: nested([0, 2, 2], [70n, 71n], { name: ["a", "b"] }),
      lines: nested([0, 2, 3], [7n, 8n, 9n]),
    },
    valid: {},
  } as unknown as Batch;
}

/** The ops of one batch action over the orders of `batch()`. */
function run(body: (orders: readonly [Order, Order], ctx: Ctx) => void, options: object = {}, reads: records.Shape = READS): readonly Op[] {
  const set = records.action(
    (rows: unknown, ctx: unknown) => {
      body(rows as [Order, Order], ctx as Ctx);
    },
    true,
    "t:order",
    reads,
    FIELDS,
    batch(),
    PARAMS,
    { sends: ["t:sent"], ...options },
  );
  return set.ops as unknown as readonly Op[];
}

const update = (id: string, values: object): Op => ({ op: "update", model: "t:order", id, values }) as Op;
const create = (target: string, tmp: string, values: object): Op => ({ op: "create", model: target, tmp, values }) as Op;

// ── ctx.delete: which record ──

test("ctx.delete takes a record of the batch or a created one alone, and any other only with its model named", () => {
  const LINE = { op: "delete", model: "t:line", id: "7" };
  assert.deepEqual(run(([a], ctx) => ctx.delete(a)), [{ op: "delete", model: "t:order", id: "1" }]);
  assert.deepEqual(run(([a], ctx) => ctx.delete("t:order", a)), [{ op: "delete", model: "t:order", id: "1" }]);
  assert.deepEqual(run((_, ctx) => ctx.delete(ctx.create("t:note", {}))), [create("t:note", "new1", {}), { op: "delete", model: "t:note", id: { tmp: "new1" } }]);
  assert.deepEqual(run((_, ctx) => ctx.delete("t:note", ctx.create("t:note", {}))).at(-1), { op: "delete", model: "t:note", id: { tmp: "new1" } });
  // Line 7 given alone would have deleted order 7.
  const unnamed = /ZN-M055: ctx\.delete: the record is not one of the batch or one this run created, so name its model: ctx\.delete\(model, record\)/;
  assert.throws(() => run(([a], ctx) => ctx.delete(a.lines[0])), unnamed);
  assert.throws(() => run(([a], ctx) => ctx.delete(a.customer)), unnamed);
  assert.throws(() => run((_, ctx) => ctx.delete({ id: 7n })), unnamed);
  assert.throws(() => run((_, ctx) => ctx.delete(7n)), unnamed);
  assert.deepEqual(run(([a], ctx) => ctx.delete("t:line", a.lines[0])), [LINE]);
  assert.deepEqual(run((_, ctx) => ctx.delete("t:line", 7n)), [LINE]);
});

test("ctx.delete refuses a named model that disagrees with the record, and what is no record", () => {
  assert.throws(() => run(([a], ctx) => ctx.delete("t:line", a)), /ZN-M055: ctx\.delete: a record of the batch is a t:order, not a t:line/);
  assert.throws(() => run((_, ctx) => ctx.delete("t:line", ctx.create("t:note", {}))), /ZN-M055: ctx\.delete: the created record new1 is a t:note, not a t:line/);
  for (const wrong of ["7", 7, null, undefined, { id: "7" }, {}]) {
    assert.throws(() => run((_, ctx) => ctx.delete("t:line", wrong)), /ZN-M055: ctx\.delete: the record is a record of the batch, one this run created, or an id \(bigint\)/);
  }
  // A name that is no model id may be a record's text, so it is not repeated.
  assert.throws(() => run(([a], ctx) => ctx.delete("SO-0001", a)), (e) => e instanceof Error && /ZN-M055: ctx\.delete: a record of the batch is a t:order, not of the model named/.test(e.message) && !e.message.includes("SO-0001"));
  assert.throws(() => run((_, ctx) => ctx.delete("SO-0001", ctx.create("t:note", {}))), (e) => e instanceof Error && /the created record new1 is a t:note, not of the model named/.test(e.message) && !e.message.includes("SO-0001"));
  assert.throws(() => run(([a], ctx) => ctx.delete(a, "t:order")), /ZN-M055: ctx\.delete: give a record, or a model id and a record/);
});

test("ctx.after.mail takes a record of the batch, a created one or an id, never another model's record", () => {
  assert.throws(() => run(([a], ctx) => ctx.after.mail("t:sent", a.customer)), /ZN-M108: ctx\.after\.mail: the record is not one of the batch or one this run created, so give its id/);
  assert.deepEqual(run(([a], ctx) => ctx.after.mail("t:sent", a.spare.id)), [{ op: "send_mail", mail: "t:sent", record: 72 }]);
});

// ── The order of updates ──

test("a value holding a record created after the update op starts a new one, for a ref and a ref_many", () => {
  assert.deepEqual(
    run(([a], ctx) => {
      a.state = "done";
      const made = ctx.create("t:invoice", {});
      a.set({ invoice: made });
      a.note = "kept with the last";
    }),
    [update("1", { state: "done" }), create("t:invoice", "new1", {}), update("1", { invoice: { tmp: "new1" }, note: "kept with the last" })],
  );
  assert.deepEqual(
    run(([a], ctx) => {
      a.state = "done";
      a.tags.set([70n, ctx.create("t:tag", {})]);
    }),
    [update("1", { state: "done" }), create("t:tag", "new1", {}), update("1", { tags: [70, { tmp: "new1" }] })],
  );
  // A record created before the update op joins it, and json that only looks like a label is data.
  assert.deepEqual(
    run(([a], ctx) => {
      const made = ctx.create("t:invoice", {});
      a.state = "done";
      a.invoice = made;
    }),
    [create("t:invoice", "new1", {}), update("1", { state: "done", invoice: { tmp: "new1" } })],
  );
  assert.deepEqual(
    run(([a], ctx) => {
      a.state = "done";
      ctx.create("t:invoice", {});
      a.payload = { tmp: "new1" };
    }),
    [update("1", { state: "done", payload: { tmp: "new1" } }), create("t:invoice", "new1", {})],
  );
});

test("writing a field again after another write starts a new update; a mail in between does not", () => {
  assert.deepEqual(
    run(([a, b]) => {
      a.state = "held";
      b.state = "done";
      a.state = "done";
      a.note = "x";
    }),
    [update("1", { state: "held" }), update("2", { state: "done" }), update("1", { state: "done", note: "x" })],
  );
  // Nothing in between: one update, the last value.
  assert.deepEqual(
    run(([a]) => {
      a.state = "held";
      a.state = "done";
    }),
    [update("1", { state: "done" })],
  );
  // A mail is composed after the commit, so it sees the last value either way.
  assert.deepEqual(
    run(([a], ctx) => {
      a.state = "held";
      ctx.after.mail("t:sent", a);
      a.state = "done";
    }),
    [update("1", { state: "done" }), { op: "send_mail", mail: "t:sent", record: 1 }],
  );
});

test("a field of a unique key keeps its place among the other writes; any other joins the record's update", () => {
  const swap = ([a, b]: readonly [Order, Order]): void => {
    a.rank = null;
    b.rank = 1n;
    a.rank = 2n;
  };
  assert.deepEqual(run(swap, { unique: ["rank"] }), [update("1", { rank: null }), update("2", { rank: 1 }), update("1", { rank: 2 })]);
  const later = ([a, b]: readonly [Order, Order]): void => {
    a.note = "x";
    b.rank = null;
    a.rank = 2n;
    a.state = "done";
  };
  assert.deepEqual(run(later, { unique: ["rank"] }), [update("1", { note: "x" }), update("2", { rank: null }), update("1", { rank: 2, state: "done" })]);
  assert.deepEqual(run(later), [update("1", { note: "x", rank: 2, state: "done" }), update("2", { rank: null })]);
});

test("the glue passes an action the fields of its model's unique keys that it may write, and no key without one", () => {
  const field = (name: string): object => ({ name, label: name, help: "h", type: { kind: "string", max: 10 } });
  const order = { id: "t:order", label: "Order", help: "h", fields: ["code", "company", "note"].map(field), constraints: [{ kind: "unique", name: "u", fields: ["company", "code"], message: "m" }] };
  const plain = { id: "t:plain", label: "Plain", help: "h", fields: [field("code")] };
  const manifest = { module: { name: "t" }, models: [order, plain] } as unknown as ManifestJson;
  const options = (target: string, extra: object, own: ManifestJson = manifest, depends: readonly ManifestJson[] = []): unknown => {
    const entry = { kind: "action", model: target, name: "go", uses: [], batch: false, ...extra } as const;
    const text = glue(own, { entries: [entry] }, visibleFields(own, depends), [], uniqueFields([...depends, own]));
    const data = JSON.parse(JSON.parse(/__znRecords\.frozenJson\((".*")\);/.exec(text)?.[1] ?? '""') as string) as unknown[];
    const at = /batch, params, __znS\[(\d+)\]\);/.exec(text)?.[1];
    return at === undefined ? undefined : data[Number(at)];
  };
  assert.deepEqual(options("t:order", {}), { unique: ["code", "company"] });
  assert.deepEqual(options("t:order", { writes: ["code", "note"] }), { writes: ["code", "note"], unique: ["code"] });
  assert.deepEqual(options("t:order", { writes: ["note"] }), { writes: ["note"] });
  assert.equal(options("t:plain", {}), undefined);
  // An action added to another module's model gets that model's keys.
  assert.deepEqual(options("t:order", {}, { module: { name: "x" } } as unknown as ManifestJson, [manifest]), { unique: ["code", "company"] });
});

test("a change made after a delete starts a new update, so a rule the delete is checked by reads what it read in the code", () => {
  const gone = { op: "delete", model: "t:line", id: "7" };
  assert.deepEqual(
    run(([a]) => {
      a.note = "x";
      a.lines.remove(a.lines[0]);
      a.state = "done";
    }),
    [update("1", { note: "x" }), gone, update("1", { state: "done" })],
  );
  assert.deepEqual(
    run(([a, b], ctx) => {
      a.tags.add(b.spare);
      ctx.delete("t:line", 7n);
      a.tags.add(74n);
      ctx.create("t:note", {});
      a.state = "done";
    }),
    [update("1", { tags: [70, 71, 73] }), gone, update("1", { tags: [70, 71, 73, 74], state: "done" }), create("t:note", "new1", {})],
  );
});

test("a write of the value the update op already holds joins it, whatever came since", () => {
  assert.deepEqual(
    run(([a, b]) => {
      a.set({ state: "done", rank: 1n, note: null, customer: 5n });
      b.rank = 2n;
      a.lines.remove(a.lines[0]);
      a.set({ state: "done", rank: 1, note: null, customer: a.customer });
    }, { unique: ["rank"] }),
    [update("1", { state: "done", rank: 1, note: null, customer: 5 }), update("2", { rank: 2 }), { op: "delete", model: "t:line", id: "7" }],
  );
  // The value of the last op, not of an earlier one.
  assert.deepEqual(
    run(([a, b]) => {
      a.state = "held";
      b.state = "done";
      a.state = "done";
      b.state = "draft";
      a.state = "held";
    }).map((op) => [op.id, op.values]),
    [["1", { state: "held" }], ["2", { state: "done" }], ["1", { state: "done" }], ["2", { state: "draft" }], ["1", { state: "held" }]],
  );
});

test("a ref_many changed in a loop over the records stays one update per record", () => {
  assert.deepEqual(
    run(([a, b]) => {
      for (const tag of [80n, 81n]) for (const order of [a, b]) order.tags.add(tag);
    }),
    [update("1", { tags: [70, 71, 80, 81] }), update("2", { tags: [80, 81] })],
  );
  // A record created before the op joins too; one created since does not.
  assert.deepEqual(
    run(([a, b], ctx) => {
      const early = ctx.create("t:tag", {});
      a.tags.set([]);
      b.note = "x";
      a.tags.add(early);
      a.tags.add(ctx.create("t:tag", {}));
    }),
    [create("t:tag", "new1", {}), update("1", { tags: [{ tmp: "new1" }] }), update("2", { note: "x" }), create("t:tag", "new2", {}), update("1", { tags: [{ tmp: "new1" }, { tmp: "new2" }] })],
  );
});

// ── ref_many ──

test("a ref_many takes created records: added once, set, and removed", () => {
  const seen: unknown[] = [];
  const ops = run(([a], ctx) => {
    const made = ctx.create("t:tag", {});
    a.tags.add(made);
    a.tags.add(made);
    a.tags.add(a.tags[2]);
    seen.push(a.tags.length);
    a.tags.remove(70n);
    a.tags.set([made]);
    a.tags.add(71n);
    a.tags.remove(made);
    seen.push(a.tags.map((t) => t.id));
  });
  assert.deepEqual(seen, [3, [71n]]);
  assert.deepEqual(ops, [create("t:tag", "new1", {}), update("1", { tags: [71] })]);
});

test("a ref_many reads back what the run wrote, an id as the record of that id", () => {
  run(([a]) => {
    const before = a.tags;
    const loaded = before[0];
    a.tags.add(a.spare);
    assert.deepEqual(a.tags.map((t) => t.id), [70n, 71n, 72n]);
    a.tags.set([70n, 90]);
    assert.equal(a.tags[0], loaded, "an id of a loaded row reads as that row");
    assert.deepEqual(a.tags.map((t) => t.id), [70n, 90n]);
    assert.throws(() => (a.tags[1] as unknown as { name: unknown }).name, /ZN-M052: name is read/);
    assert.throws(() => (a.tags[1] as unknown as { color: unknown }).color, /ZN-M052: color is read/);
    a.tags.set([]);
    assert.equal(a.tags.length, 0);
    assert.equal(before.length, 2, "a list read before stays as it was read");
  });
});

test("a ref_many its uses does not declare reads after set(), and only then", () => {
  const { tags: _, ...reads } = READS;
  assert.throws(() => run(([a]) => void a.tags.length, {}, reads), /ZN-M052: tags is read but not declared in uses/);
  assert.throws(() => run(([a]) => a.tags.add(3n), {}, reads), /ZN-M052: tags is changed by add\/remove but not declared in uses/);
  const ops = run(([a]) => {
    a.tags.set([3n]);
    assert.equal(a.tags.length, 1);
    a.tags.add(4n);
    assert.deepEqual(a.tags.map((t) => t.id), [3n, 4n]);
  }, {}, reads);
  assert.deepEqual(ops, [update("1", { tags: [3, 4] })]);
});

test("a change the action may not make is not read back, even when the action catches the refusal", () => {
  const ops = run(([a]) => {
    assert.throws(() => void (a.state = "done"), /ZN-M055: state is changed but not declared/);
    assert.throws(() => a.tags.set([]), /ZN-M055: tags is changed but not declared/);
    assert.throws(() => a.tags.add({ id: 5n }), /ZN-M055/);
    assert.equal(a.state, "draft");
    assert.equal(a.tags.length, 2);
  }, { writes: ["note"] });
  assert.deepEqual(ops, []);
});

// ── Creates without a shape ──

test("a create tells a record by what it is, never by an id key: any other object is json, a list goes item by item", () => {
  const values = (input: (orders: readonly [Order, Order], ctx: Ctx) => object): unknown => run((orders, ctx) => void ctx.create("x:log", input(orders, ctx))).at(-1)?.values;
  assert.deepEqual(values(() => ({ payload: { id: 5, name: "A" } })), { payload: { id: 5, name: "A" } });
  assert.deepEqual(values(() => ({ payload: { deep: [{ id: 5 }] }, list: [{ id: 5 }, 1, "a", null] })), { payload: { deep: [{ id: 5 }] }, list: [{ id: 5 }, 1, "a", null] });
  // Each form a record takes: of the batch, by id only, a loaded row, a created handle and the row children.add put in the list.
  assert.deepEqual(values(([a]) => ({ a, b: a.customer, c: a.lines[0], d: 4n })), { a: 1, b: 5, c: 7, d: 4 });
  assert.deepEqual(
    values(([a], ctx) => {
      a.lines.add({ note: "x" });
      return { tags: [a.tags[0], a.spare, 74n, ctx.create("t:tag", {})], line: a.lines[2] };
    }),
    { tags: [70, 72, 74, { tmp: "new2" }], line: { tmp: "new1" } },
  );
  assert.throws(() => values(() => ({ list: [undefined] })), /ZN-M055: list was given undefined/);
});

test("a reference the glue knows takes a record or an id, never an object that only has an id", () => {
  const refused = (name: string): RegExp => new RegExp(`ZN-M055: ${name} was given an object; give a value, a record or an id`);
  assert.throws(() => run(([a]) => void (a.customer = { id: 5n })), refused("customer"));
  assert.throws(() => run(([a]) => a.tags.set([{ id: 5n }])), refused("tags"));
  assert.throws(() => run(([a]) => a.tags.add({ id: 5n })), refused("tags"));
  assert.deepEqual(run(([a, b]) => void (a.customer = b.customer)), [update("1", { customer: 6 })]);
});

// ── Json values ──

test("a json value is copied as plain JSON: a record, a bigint or a class instance inside is refused, in a create and in a change", () => {
  type Make = (orders: readonly [Order, Order], ctx: Ctx) => unknown;
  const refused: readonly (readonly [Make, RegExp])[] = [
    [([a]) => ({ order: a }), /ZN-M055: payload\.order is a record, not JSON data/],
    [([a]) => ({ who: a.customer }), /ZN-M055: payload\.who is a record, not JSON data/],
    [([a]) => ({ rows: [{ row: a.lines[0] }] }), /ZN-M055: payload\.rows\/0\.row is a record, not JSON data/],
    [([a], ctx) => ({ made: ctx.create("t:tag", {}), a }), /ZN-M055: payload\.made is a record, not JSON data/],
    [() => ({ id: 5n }), /ZN-M055: payload\.id is a bigint, which JSON cannot hold/],
    [() => ({ at: new Date(0) }), /ZN-M055: payload\.at is not a plain object/],
    [() => new Map(), /ZN-M055: payload is not a plain object/],
    [() => ({ n: Number.NaN }), /ZN-M055: payload\.n is NaN/],
    [() => ({ gone: undefined }), /ZN-M055: payload\.gone is undefined, not JSON data/],
    [() => ({ go() {} }), /ZN-M055: payload\.go is a function/],
  ];
  for (const [make, why] of refused) {
    assert.throws(() => run((orders, ctx) => void ctx.create("x:log", { payload: make(orders, ctx) })), why);
    assert.throws(() => run((orders, ctx) => void orders[0].lines.add({ payload: make(orders, ctx) })), why);
    assert.throws(() => run((orders, ctx) => void (orders[0].payload = make(orders, ctx))), why);
  }
  // A field known to be json holds no record either; where the kind is not known, a record is a reference.
  assert.throws(() => run(([a, b]) => void (a.payload = b)), /ZN-M055: payload is a record, not JSON data/);
  assert.throws(() => run(([a, b]) => void (a.payload = [b])), /ZN-M055: payload\/0 is a record, not JSON data/);
  assert.throws(() => run(([a], ctx) => void (a.payload = ctx.create("t:tag", {}))), /ZN-M055: payload is a record, not JSON data/);
  assert.throws(() => run(([a]) => void (a.payload = 5n)), /ZN-M055: payload is a bigint/);
  for (const value of [null, true, 1.5, "x", [], {}, [[1, { a: null }]]]) assert.deepEqual(run(([a]) => void (a.payload = value)), [update("1", { payload: value })]);
});

test("a refused json value is named by its path, a key shown only when it is a plain name: any other may be a record's own text", () => {
  const bad = new Date(0);
  const long = "k".repeat(64);
  const cases: readonly (readonly [unknown, string])[] = [
    [{ Line_2: { at: bad } }, "payload.Line_2.at"],
    [{ [long.slice(1)]: bad }, `payload.${long.slice(1)}`],
    [{ [long]: bad }, "payload.*"],
    [{ "ann@example.com": [{ at: bad }] }, "payload.*/0.at"],
    [{ "Ann Example": bad }, "payload.*"],
    [{ "Zo\u00eb": bad }, "payload.*"],
    [{ "a\n": bad }, "payload.*"],
    [{ "": bad }, "payload.*"],
  ];
  const text = (body: () => unknown): string => {
    try {
      body();
    } catch (error) {
      return (error as Error).message;
    }
    return "nothing thrown";
  };
  for (const [value, path] of cases) {
    const why = `ZN-M055: ${path} is not a plain object`;
    assert.equal(text(() => run(([a]) => void (a.payload = value))), why);
    assert.equal(text(() => run((_, ctx) => void ctx.create("x:log", { payload: value }))), why);
  }
});

test("a later change to a json value reaches neither the op nor what the record reads back", () => {
  const ops = run(([a], ctx) => {
    const data = { list: [1], deep: { n: 1 } };
    a.payload = data;
    ctx.create("x:log", { payload: data, list: [data] });
    data.list.push(2);
    data.deep.n = 2;
    const read = a.payload as typeof data;
    assert.deepEqual(read, { list: [1], deep: { n: 1 } });
    read.deep.n = 3;
    assert.deepEqual(a.payload, { list: [1], deep: { n: 1 } });
  });
  const was = { list: [1], deep: { n: 1 } };
  assert.deepEqual(ops, [update("1", { payload: was }), create("x:log", "new1", { payload: was, list: [was] })]);
});

test("a json value nests at most MAX_JSON_DEPTH levels, what the host's write set parse reads, and never holds itself", () => {
  assert.equal(records.MAX_JSON_DEPTH, 123);
  const nested = (levels: number): unknown => {
    let value: unknown = {};
    for (let i = 1; i < levels; i += 1) value = i % 2 === 0 ? { a: value } : [value];
    return value;
  };
  const most = (ops: readonly Op[]): number => {
    let depth = 0;
    let top = 0;
    for (const c of JSON.stringify({ ops })) {
      if (c === "{" || c === "[") top = Math.max(top, (depth += 1));
      else if (c === "}" || c === "]") depth -= 1;
    }
    return top;
  };
  const writers: readonly ((value: unknown) => readonly Op[])[] = [
    (value) => run(([a]) => void (a.payload = value)),
    (value) => run((_, ctx) => void ctx.create("x:log", { payload: value })),
  ];
  const itself: unknown[] = [];
  itself.push({ itself });
  for (const write of writers) {
    assert.equal(most(write(nested(records.MAX_JSON_DEPTH))), 127);
    assert.equal(most(write([nested(records.MAX_JSON_DEPTH - 1)])), 127);
    assert.throws(() => write(nested(records.MAX_JSON_DEPTH + 1)), /ZN-M055: payload\S+ nests a list or an object deeper than 123 levels, past what the host reads/);
    assert.throws(() => write([nested(records.MAX_JSON_DEPTH)]), /ZN-M055: payload\S+ nests a list or an object deeper than 123 levels/);
    assert.throws(() => write(itself), /ZN-M055: payload\/0\.itself holds itself/);
  }
});

// ── What an action returns ──

test("an action returns nothing: any other result is refused at run time", () => {
  const go = (result: unknown, form: boolean): unknown => records.action(() => result, form, "t:order", READS, FIELDS, batch(), PARAMS);
  for (const result of [null, 0, "", false, {}, [], Promise.resolve(), (function* none() {})()]) {
    assert.throws(() => go(result, true), /ZN-M055: batch returned a value: an action returns nothing/);
    assert.throws(() => go(result, false), /ZN-M055: run returned a value: an action returns nothing/);
  }
  assert.deepEqual(go(undefined, true), { ops: [] });
  assert.deepEqual(go(undefined, false), { ops: [] });
});

test("an async or a generator action is refused at definition", () => {
  const define = (action: object): unknown =>
    model("t:order", {
      label: "Order",
      help: "An order",
      fields: { state: f.string("State").help("Where it is").pii(false) },
      actions: { go: { label: "Go", help: "Goes", ai: "never", ...action } as never },
    });
  const refused = /ZN-M047: action go of t:order: (run|batch) is an async or a generator function/;
  assert.throws(() => define({ run: async () => {} }), refused);
  assert.throws(() => define({ async batch() {} }), refused);
  assert.throws(() => define({ *run() {} }), refused);
  assert.throws(() => define({ async *batch() {} }), refused);
  define({ run() {} });
  define({ batch: () => {} });
});

// ── children.remove ──

test("a children list removes only its own rows, each once", () => {
  const gone = (id: string): object => ({ op: "delete", model: "t:line", id });
  assert.deepEqual(
    run(([a]) => {
      const list = a.lines;
      const [first, second] = list;
      list.remove(first);
      list.remove(first);
      a.lines.remove(first);
      a.lines.remove(second);
      assert.equal(a.lines.length, 0);
    }),
    [gone("7"), gone("8")],
  );
  assert.deepEqual(
    run(([a]) => {
      const made = a.lines.add({ note: "x" });
      a.lines.remove(a.lines[2]);
      a.lines.remove(made);
    }),
    [create("t:line", "new1", { note: "x", order: 1 }), { op: "delete", model: "t:line", id: { tmp: "new1" } }],
  );
  const refused = /ZN-M055: lines\.remove\(\): the record is not one of this list; delete another record with ctx\.delete\(model, record\)/;
  assert.throws(() => run(([a, b]) => a.lines.remove(b.lines[0])), refused);
  assert.throws(() => run(([a, b]) => b.lines.remove(a.lines[1])), refused);
  assert.throws(() => run(([a, b]) => a.lines.remove(b.lines.add({}))), refused);
  assert.throws(() => run(([a], ctx) => a.lines.remove(ctx.create("t:line", { order: a }))), refused);
  for (const other of [{ id: 7n }, 7n, null, undefined]) assert.throws(() => run(([a]) => a.lines.remove(other)), refused);
  assert.throws(() => run(([a]) => a.lines.remove(a.customer)), refused);
  assert.throws(() => run(([a]) => a.lines.remove(a.tags[0])), refused);
});

test("a children list its uses does not declare removes what the run added, and nothing else", () => {
  const { lines: _, ...reads } = READS;
  assert.deepEqual(run(([a]) => a.lines.remove(a.lines.add({})), {}, reads).length, 2);
  assert.throws(() => run(([a]) => a.lines.remove(a.spare), {}, reads), /ZN-M052: lines is changed by remove but not declared in uses/);
});
