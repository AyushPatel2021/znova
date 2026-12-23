// Compile-time tests for the system columns in sorts and paths: `tsc -p packages/sdk` fails if a line
// marked @ts-expect-error compiles, or if a valid line does not. Never executed (`system-columns.test.ts`
// runs the same definitions and pins the SDK's classes to the engine's).

import { action, cond, defineModel, defineSchedule, f, type FieldPath, type Filter, logic, type LooseFields, type OrderTerm, type Path, type PathRef, type Paths, type SystemColumnName, type SystemColumns } from "../src/index.ts";
import type { SYSTEM_COLUMN_CLASSES } from "../src/fields.ts";
import type { Where } from "../src/condition.ts";

const fields = {
  title: f.string({ help: "What the task is", pii: false, required: true }),
  due_on: f.date({ help: "When it is due", pii: false }),
  owner: f.ref({ help: "Who does it", target: "base:user" }),
};
type TaskFields = typeof fields;

// Sorts: every system column, alone or after a field, either way.
export const Task = defineModel(
  "todo:task",
  { label: "Task", help: "Something to do", fields },
  {
    display: "title",
    order: [{ field: "created_at", desc: true }, { field: "due_on" }, { field: "id" }],
    capabilities: { embed: ["title", "owner.name"] },
    constraints: [logic("due_after_creation", { function: "dueAfterCreation", depends: ["due_on", "created_at", "owner.created_at"] }, "A task is due after it was created")],
    actions: [action({ name: "close", label: "Close", help: "Closes the tasks", function: "closeTasks", ai: "confirm", records: "many", reads: ["title", "version", "updated_by", "owner.updated_at"] })],
  },
);

export const sorts: readonly OrderTerm<TaskFields>[] = [
  { field: "id" },
  { field: "version", desc: true },
  { field: "created_at" },
  { field: "updated_at" },
  { field: "created_by" },
  { field: "updated_by" },
  { field: "title" },
];

export const badSorts: readonly OrderTerm<TaskFields>[] = [
  // @ts-expect-error tenant_id is structural, never named
  { field: "tenant_id" },
  // @ts-expect-error not a field or a system column
  { field: "created_on" },
  // @ts-expect-error a sort names a field of this model, never a path
  { field: "owner.name" },
];

// Paths for logic reads and a logic constraint's depends: system columns at the root and at the end of a
// path through a reference.
export const paths: readonly Path<TaskFields>[] = ["title", "owner.name", "id", "version", "created_at", "updated_at", "created_by", "updated_by", "owner.created_at"];

// @ts-expect-error tenant_id is never a path
export const tenantPath: Path<TaskFields> = "tenant_id";
// @ts-expect-error not a field or a system column
export const unknownPath: Path<TaskFields> = "created_on";
// @ts-expect-error a path continues only through a reference (`title` is text)
export const throughText: Path<TaskFields> = "title.length";

// A `uses` lambda of `model()` names them too, at the root and after a reference, and never goes past one.
export const usesPaths = (o: Paths<TaskFields>): readonly PathRef[] => [o.id, o.version, o.created_at, o.updated_at, o.created_by, o.updated_by, o.title];
// @ts-expect-error tenant_id is structural, never named
export const usesTenant = (o: Paths<TaskFields>): readonly PathRef[] => [o.tenant_id];
// @ts-expect-error a path ends at a system column
export const usesPast = (o: Paths<TaskFields>): readonly PathRef[] => [o.created_by.name];
// @ts-expect-error a path ends at a system column
export const usesPastId = (o: Paths<TaskFields>): readonly PathRef[] => [o.id.x];

// `embed` keeps text, which no system column holds: a field path only.
export const embedded: readonly FieldPath<TaskFields>[] = ["title", "owner.name"];
// @ts-expect-error a system column is no embed path
export const embedSystem: FieldPath<TaskFields> = "created_at";

defineModel(
  "todo:note",
  { label: "Note", help: "A remark", fields: { body: f.text({ help: "What it says", pii: false }) } },
  // @ts-expect-error embed refuses a system column
  { capabilities: { embed: ["updated_at"] } },
);

defineModel(
  "todo:remark",
  { label: "Remark", help: "A remark", fields: { body: f.text({ help: "What it says", pii: false }) } },
  // @ts-expect-error a sort never names tenant_id
  { order: [{ field: "tenant_id" }] },
);

defineSchedule({
  name: "sweep",
  label: "Sweep",
  help: "Looks at old tasks",
  cron: "0 3 * * *",
  function: "sweep",
  runAs: "todo:user",
  model: Task,
  filter: cond("created_at", "<", "2026-01-01T00:00:00Z"),
  reads: ["title", "created_at", "updated_by", "owner.created_at"],
});

defineSchedule({
  name: "sweep_bad",
  label: "Sweep",
  help: "Looks at old tasks",
  cron: "0 3 * * *",
  function: "sweep",
  runAs: "todo:user",
  model: Task,
  // @ts-expect-error tenant_id is never read
  reads: ["tenant_id"],
});

// A model of another module (`modelRef`): any path, as before.
export const loosePath: Path<LooseFields> = "anything.at_all";

// The classes: `SystemColumns` and the condition lambdas' `Where` follow `SYSTEM_COLUMN_CLASSES`, so the
// value list the pinning test reads is the one the types use.
type Same<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false;
type ClassOf<K extends SystemColumnName> = (typeof SYSTEM_COLUMN_CLASSES)[K];
export const names: Same<SystemColumnName, "id" | "version" | "created_at" | "updated_at" | "created_by" | "updated_by"> = true;
export const filterNames: Same<keyof SystemColumns, SystemColumnName> = true;
export const whereNames: Same<Exclude<keyof Where<TaskFields>, keyof TaskFields>, SystemColumnName> = true;
export const idClass: Same<ClassOf<"id" | "created_by" | "updated_by">, "id"> = true;
export const intClass: Same<ClassOf<"version">, "int"> = true;
export const datetimeClass: Same<ClassOf<"created_at" | "updated_at">, "datetime"> = true;
// Same class, same filter traits.
export const idTraits: Same<SystemColumns["created_by"], SystemColumns["id"]> = true;
export const dateTraits: Same<SystemColumns["updated_at"], SystemColumns["created_at"]> = true;
// @ts-expect-error an id and a datetime filter differently
export const mixed: Same<SystemColumns["id"], SystemColumns["created_at"]> = true;
export const whereIds: Same<Where<TaskFields>["created_by"], Where<TaskFields>["id"]> = true;
// @ts-expect-error a version is ordered, an id is not
export const whereMixed: Same<Where<TaskFields>["version"], Where<TaskFields>["id"]> = true;

// Filters keep every system column, by its class.
export const filters: readonly Filter<TaskFields>[] = [
  cond("version", ">=", 2),
  cond("created_by", "in", [1, 2]),
  cond("updated_at", ">", "2026-01-01T00:00:00Z"),
  // @ts-expect-error an id has no order
  cond("created_by", ">", 1),
  // @ts-expect-error a version is a number
  cond("version", "=", "two"),
];
