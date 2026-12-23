// The system columns a sort or a path may name (`SYSTEM_COLUMN_CLASSES`) are the engine's: their
// names, order and classes are read from the Rust source here, so a change on either side fails this
// file. The type tests are `system-columns.check.ts`.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { action, defineModel, f, logic, model } from "../src/index.ts";
import { isSystemColumnName, SYSTEM_COLUMN_CLASSES, SYSTEM_COLUMN_NAMES } from "../src/fields.ts";
import { PG_SYSTEM_COLUMNS, SYSTEM_COLUMNS } from "../src/model.ts";
import { REPO } from "./helpers.ts";

/** The body of the Rust array constant `name` in `file`: the text between its `= [` and `];`. */
function rustArray(file: string, name: string): string {
  const text = readFileSync(join(REPO, file), "utf8");
  const match = new RegExp(`const ${name}: \\[[^\\]]+\\] = \\[([^\\]]*)\\];`).exec(text);
  assert.ok(match?.[1] !== undefined, `const ${name} in ${file}`);
  return match[1];
}

/** The string items of a Rust `[&str; N]` constant, in order. */
function rustNames(file: string, name: string): string[] {
  return [...rustArray(file, name).matchAll(/"([^"]*)"/g)].map((m) => m[1] ?? "");
}

test("the SDK's system columns and their classes are zn-engine's filter and order columns, in order", () => {
  const body = rustArray("crates/zn-engine/src/compile/filter.rs", "SYSTEM");
  const engine = [...body.matchAll(/\(\s*"([a-z_]+)",\s*Class::([A-Za-z]+)\s*\)/g)].map((m) => [m[1] ?? "", (m[2] ?? "").toLowerCase()]);
  assert.ok(engine.length > 0, "SYSTEM in compile/filter.rs parsed");
  assert.equal(engine.length, body.split("(").length - 1, "every entry of SYSTEM parsed");
  assert.deepEqual(Object.entries(SYSTEM_COLUMN_CLASSES), engine);
  assert.deepEqual(SYSTEM_COLUMN_NAMES, engine.map(([name]) => name));
});

test("every path end zn check accepts as a system column is one the SDK types", () => {
  assert.deepEqual(rustNames("crates/zn-engine/src/paths.rs", "SYSTEM"), SYSTEM_COLUMN_NAMES);
  // `check::models::walk` accepts every name of `physical::SYSTEM_COLUMNS` but `tenant_id`.
  const physical = rustNames("crates/zn-engine/src/physical.rs", "SYSTEM_COLUMNS");
  assert.deepEqual(physical.filter((name) => name !== "tenant_id"), SYSTEM_COLUMN_NAMES);
  assert.match(readFileSync(join(REPO, "crates/zn-engine/src/check/models.rs"), "utf8"), /SYSTEM_COLUMNS\.contains\(&name\) && name != "tenant_id"/);
});

test("the reserved column names the SDK refuses as field names are zn-engine's", () => {
  assert.deepEqual(SYSTEM_COLUMNS, rustNames("crates/zn-engine/src/physical.rs", "SYSTEM_COLUMNS"));
  assert.deepEqual(PG_SYSTEM_COLUMNS, rustNames("crates/zn-engine/src/check/fields.rs", "PG_SYSTEM_COLUMNS"));
});

test("the integer system columns of formulas are the id and int classes", () => {
  const integers = SYSTEM_COLUMN_NAMES.filter((name) => SYSTEM_COLUMN_CLASSES[name] !== "datetime");
  assert.deepEqual(rustNames("crates/zn-engine/src/compile/formula.rs", "INTEGER_SYSTEM_COLUMNS"), integers);
});

test("isSystemColumnName names the six system columns and nothing else", () => {
  for (const name of SYSTEM_COLUMN_NAMES) assert.equal(isSystemColumnName(name), true, name);
  for (const name of ["tenant_id", "xmin", "created_on", "toString", "__proto__", "constructor", "", "id.x"]) assert.equal(isSystemColumnName(name), false, name);
  assert.ok(Object.isFrozen(SYSTEM_COLUMN_CLASSES));
  assert.ok(Object.isFrozen(SYSTEM_COLUMN_NAMES));
});

const fields = {
  title: f.string({ help: "What the task is", pii: false, required: true }),
  due_on: f.date({ help: "When it is due", pii: false }),
  owner: f.ref({ help: "Who does it", target: "base:user" }),
};
const def = { label: "Task", help: "Something to do", fields };

test("a default order may name a system column, in either direction", () => {
  const task = defineModel("todo:task", def, { order: [{ field: "created_at", desc: true }, { field: "due_on" }, { field: "id" }] });
  assert.deepEqual(task.options.order, [{ field: "created_at", desc: true }, { field: "due_on" }, { field: "id" }]);
  for (const field of SYSTEM_COLUMN_NAMES) defineModel("todo:task", def, { order: [{ field }] });
  const authored = model("todo:task", {
    label: "Task",
    help: "Something to do",
    display: "title",
    order: "updated_at desc, title",
    fields: { title: f.string("Title").help("What the task is").pii(false) },
  });
  assert.deepEqual(authored.options.order, [{ field: "updated_at", desc: true }, { field: "title" }]);
});

test("a default order refuses tenant_id, an unknown name and a path, listing the system columns", () => {
  const refused = (field: string): RegExp => new RegExp(`order of todo:task names unknown field ${JSON.stringify(field).replaceAll(".", "\\.")}`);
  for (const field of ["tenant_id", "created_on", "owner.name", "xmin"]) {
    assert.throws(() => defineModel("todo:task", def, { order: [{ field: field as "title" }] }), refused(field));
  }
  assert.throws(() => defineModel("todo:task", def, { order: [{ field: "tenant_id" as "title" }] }), /fix: use one of title, due_on, owner, id, version, created_at, updated_at, created_by, updated_by$/);
});

test("an action's reads and a logic constraint's depends may name a system column, also at the end of a path", () => {
  const task = defineModel("todo:task", def, {
    constraints: [logic("due_after_creation", { function: "dueAfterCreation", depends: ["due_on", "created_at", "owner.created_at"] }, "A task is due after it was created")],
    actions: [action({ name: "close", label: "Close", help: "Closes the tasks", function: "closeTasks", ai: "confirm", records: "many", reads: ["title", "version", "updated_by", "owner.updated_at"] })],
  });
  assert.deepEqual(task.options.actions?.[0]?.json.reads, ["title", "version", "updated_by", "owner.updated_at"]);
});

test("reads and depends refuse tenant_id and an unknown name at the root", () => {
  for (const path of ["tenant_id", "created_on"]) {
    const head = path.split(".")[0] ?? path;
    assert.throws(
      () => defineModel("todo:task", def, { actions: [action({ name: "close", label: "Close", help: "Closes", function: "closeTasks", ai: "confirm", records: "many", reads: [path as "title"] })] }),
      new RegExp(`action close of todo:task names unknown field "${head}"`),
    );
    assert.throws(
      () => defineModel("todo:task", def, { constraints: [logic("rule", { function: "rule", depends: [path as "title"] }, "A rule")] }),
      new RegExp(`constraint rule of todo:task names unknown field "${head}"`),
    );
  }
});

const THROUGH = ["created_by.name", "id.x", "owner.id.x"] as const;
const ENDS = (path: string): RegExp => new RegExp(`uses ${path.replaceAll(".", "\\.")}: a path ends at a system column`);

test("reads, depends and embed refuse a path through a system column with one message", () => {
  for (const path of THROUGH) {
    assert.throws(() => defineModel("todo:task", def, { actions: [action({ name: "close", label: "Close", help: "Closes", function: "closeTasks", ai: "confirm", records: "many", reads: [path as "title"] })] }), ENDS(path));
    assert.throws(() => defineModel("todo:task", def, { constraints: [logic("rule", { function: "rule", depends: [path as "title"] }, "A rule")] }), ENDS(path));
    assert.throws(() => defineModel("todo:task", def, { capabilities: { embed: [path as "title"] } }), ENDS(path));
  }
});

const authored = (uses: (o: Record<string, never>) => readonly unknown[]): unknown =>
  model("todo:task", {
    label: "Task",
    help: "Something to do",
    fields: { title: f.string("Title").help("What the task is").pii(false), owner: f.ref("base:user", "Owner").help("Who does it") },
    checks: { seen: { uses: uses as never, test: () => true, message: "Seen" } },
  });

test("model() uses takes a system column as a whole path or at the end of one, and refuses going past it", () => {
  const task = authored((o: any) => [o.id, o.version, o.created_at, o.updated_at, o.created_by, o.updated_by, o.owner.created_at]) as { options: { constraints: { json: { depends: string[] } }[] } };
  assert.deepEqual(task.options.constraints[0]?.json.depends, [...SYSTEM_COLUMN_NAMES, "owner.created_at"]);
  assert.throws(() => authored((o: any) => [o.created_by.name]), /ZN-M\d+: check seen of todo:task uses created_by\.name: a path ends at a system column/);
  assert.throws(() => authored((o: any) => [o.owner.id.x]), ENDS("owner.id.x"));
  assert.throws(() => authored((o: any) => [o.tenant_id]), /tenant_id is not a field of the model\n  fix: use one of title, owner, id, version, created_at, updated_at, created_by, updated_by$/);
});

test("embed keeps refusing a system column: it holds no text", () => {
  assert.throws(() => defineModel("todo:task", def, { capabilities: { embed: ["created_at" as "title"] } }), /embed of todo:task names unknown field "created_at"/);
});

test("the SDK checks only a dotted path's head: its tail (owner.tenant_id, owner.nope) is left to zn check (ZN-E137)", () => {
  // The SDK cannot see the target model's fields (`owner` points into another module), so the types
  // take `owner.${string}` and the definition check reads the head only; `zn check` walks the rest.
  for (const path of ["owner.tenant_id", "owner.nope"] as const) {
    const task = defineModel("todo:task", def, {
      constraints: [logic("rule", { function: "rule", depends: [path] }, "A rule")],
      actions: [action({ name: "close", label: "Close", help: "Closes", function: "closeTasks", ai: "confirm", records: "many", reads: [path] })],
    });
    assert.deepEqual(task.options.actions?.[0]?.json.reads, [path]);
  }
});
