// `schedules.ts`: logic the framework runs on a timetable, each firing a background job run as a
// declared role (docs/decisions.md "Jobs and schedules"). Every `defineSchedule` the file exports is one
// schedule; the manifest lists them sorted by name.
//
//   export const expireQuotations = defineSchedule({
//     name: "expire_quotations", label: "Expire quotations", help: "Cancels quotations older than 30 days",
//     cron: "0 2 * * *", function: "expireQuotations", runAs: Manager,
//     model: Order, filter: and(cond("state", "=", "draft"), cond("quoted_on", "<", date("today-30d"))), reads: ["state"],
//   });
//
// With a `model`, the job reads the records `runAs` may read that match `filter`, a page at a time, and
// calls the function with `id` plus the `reads` paths; without one, it calls the function once with an
// empty batch. The function returns a write set (`{ ops, messages? }`), applied as `runAs`.

import { DefinitionError, requireFunction, requireModelId, requireSnake, requireText } from "./errors.ts";
import { isCondition } from "./condition.ts";
import { DEFINITIONS } from "./shapes.ts";
import { isSealed, plainCopy, sealed } from "./snapshot.ts";
import type { AnyFields } from "./fields.ts";
import { declaredAst, type Filter, type Path } from "./filter.ts";
import type { ScheduleJson } from "./manifest.ts";
import type { ModelRef, Role } from "./security.ts";

export interface ScheduleDef<F extends AnyFields> {
  /** `snake_case`, unique in the module. */
  readonly name: string;
  readonly label: string;
  /** What the schedule does, for administrators, docs and AI tools. */
  readonly help: string;
  /** Five fields, read in UTC: minute hour day-of-month month day-of-week, e.g. `"0 2 * * *"`. */
  readonly cron: string;
  /** Exported logic function: `(batch, params) => ({ ops, messages? })`. */
  readonly function: string;
  /** The role the job runs as; it must read `model`. Jobs never run with more access than a role has. */
  readonly runAs: Role | string;
  /** The model whose records the job reads, a page at a time; without one the batch is empty. */
  readonly model?: ModelRef<F>;
  /** Which records of `model` to read, within what `runAs` may read. */
  readonly filter?: Filter<F>;
  /** Field paths loaded into the batch besides `id`. */
  readonly reads?: readonly Path<F>[];
}

export interface Schedule {
  readonly kind: "schedule";
  readonly json: ScheduleJson;
}

const FIELDS = [
  { name: "minute", min: 0, max: 59 },
  { name: "hour", min: 0, max: 23 },
  { name: "day of month", min: 1, max: 31 },
  { name: "month", min: 1, max: 12 },
  { name: "day of week", min: 0, max: 7 },
] as const;

const NUMBER = /^\d{1,2}$/;

/** Longest schedule name (`zn check` ZN-E188): `<module>:<name>` must fit the job kind (128). */
export const MAX_SCHEDULE_NAME = 64;
const CRON_FIX = 'write five fields in UTC, e.g. "0 2 * * *" for 02:00 every day; each a list of *, n or a-b, optionally /step';

/** The cron grammar of `zn_engine::cron`; `zn check` also refuses an expression that never fires. */
export function requireCron(what: string, cron: string): void {
  const bad = (why: string): never => {
    throw new DefinitionError(`${what} ${JSON.stringify(cron)}: ${why}`, CRON_FIX);
  };
  if (cron.length > 100) bad("longer than 100 characters");
  const parts = cron.split(" ");
  if (parts.length !== 5 || parts.some((p) => p === "")) bad("not five fields separated by single spaces");
  parts.forEach((part, i) => {
    const field = FIELDS[i] ?? FIELDS[0];
    const number = (text: string, min: number): number => {
      const n = NUMBER.test(text) ? Number(text) : Number.NaN;
      return n >= min && n <= field.max ? n : bad(`${JSON.stringify(text)} in the ${field.name} field is not a number from ${min} to ${field.max}`);
    };
    for (const item of part.split(",")) {
      const [range = "", step, extra] = item.split("/");
      if (extra !== undefined) bad(`${JSON.stringify(item)} in the ${field.name} field has two steps`);
      if (step !== undefined) number(step, 1);
      if (range === "*") continue;
      const [from = "", to] = range.split("-");
      if (to === undefined) {
        if (step !== undefined) bad(`${JSON.stringify(item)} in the ${field.name} field: a step follows * or a range a-b`);
        number(from, field.min);
      } else if (number(from, field.min) > number(to, field.min)) {
        bad(`range ${JSON.stringify(range)} in the ${field.name} field runs backwards`);
      }
    }
  });
}

/** Logic the framework runs on a timetable, as a background job under `runAs`. */
export function defineSchedule<F extends AnyFields>(input: ScheduleDef<F>): Schedule {
  // One plain copy (`snapshot.ts`); the model and a recorded condition are the SDK's own, kept as they are.
  const def = plainCopy(input, "a schedule definition", DEFINITIONS.defineSchedule, { functions: "drop", keep: (v) => isSealed(v) || isCondition(v) }) as ScheduleDef<F>;
  requireSnake("schedule name", def.name);
  if (def.name.length > MAX_SCHEDULE_NAME) {
    throw new DefinitionError(`schedule name ${JSON.stringify(def.name)} is ${def.name.length} characters long, more than ${MAX_SCHEDULE_NAME}`, "choose a schedule name of a few words");
  }
  requireText(`label of schedule ${def.name}`, def.label);
  requireText(`help of schedule ${def.name}`, def.help);
  requireCron(`cron of schedule ${def.name}`, def.cron);
  requireFunction(`function of schedule ${def.name}`, def.function);
  const runAs = typeof def.runAs === "string" ? def.runAs : def.runAs.id;
  requireModelId(`runAs of schedule ${def.name}`, runAs);
  const reads = [...(def.reads ?? [])];
  for (const path of reads) requireText(`read of schedule ${def.name}`, path);
  if (def.model === undefined && (def.filter !== undefined || reads.length > 0)) {
    throw new DefinitionError(`schedule ${def.name} has a filter or reads but no model`, "name the model whose records it reads, or remove filter and reads");
  }
  return sealed({
    kind: "schedule",
    json: {
      name: def.name,
      label: def.label,
      help: def.help,
      cron: def.cron,
      function: def.function,
      run_as: runAs,
      ...(def.model !== undefined ? { model: def.model.id } : {}),
      ...(def.filter !== undefined ? { filter: declaredAst(def.filter, `the filter of schedule ${def.name}`) } : {}),
      ...(reads.length > 0 ? { reads } : {}),
    },
  }, `schedule ${def.name}`);
}
