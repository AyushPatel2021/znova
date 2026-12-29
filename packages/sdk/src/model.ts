// Models and extensions.
//
//   export const Lead = defineModel("crm:lead", { label, help, fields: { ... } }, { display, constraints });
//
// The second argument declares the fields; the third uses them (display, order, capabilities,
// constraints, actions and the principal declaration), so field names and filters there are checked
// against the fields just declared.

import { CODES, DefinitionError, requireModelId, requireSnake, requireText } from "./errors.ts";
import { type FieldDef, isSystemColumnName, requireEndAtSystemColumn, SYSTEM_COLUMN_NAMES, type SystemColumnName } from "./fields.ts";
import { declaredAst, type FieldPath, type Filter, type FilterJson } from "./filter.ts";
import { type Action, type PrincipalOptions, principalJson } from "./logic.ts";
import type { ConstraintJson, FieldTypeJson, RetentionJson } from "./manifest.ts";
import { isCondition } from "./condition.ts";
import { plainCopy, sealed } from "./snapshot.ts";

export type Fields = { readonly [name: string]: FieldDef };

/** Columns every table has; field names may not use them. Mirrors `physical::SYSTEM_COLUMNS`. */
export const SYSTEM_COLUMNS: readonly string[] = ["tenant_id", ...SYSTEM_COLUMN_NAMES];

/**
 * Members a record or an action draft has besides its fields and system columns (`records.ts`): the draft's
 * `set()` and the class `constructor`. A field of the same name would take the member's place on the
 * prototype (a draft class could not be built at all), so field names may not use them (ZN-M146).
 * Mirrors `check::fields::RECORD_MEMBERS`; a test reads the prototypes and fails on a member missing here.
 */
export const RECORD_MEMBERS: readonly string[] = ["set", "constructor"];

/** Columns Postgres adds to every table; field names may not use them. Mirrors `check::fields::PG_SYSTEM_COLUMNS`. */
export const PG_SYSTEM_COLUMNS: readonly string[] = ["xmin", "xmax", "cmin", "cmax", "ctid", "tableoid"];

/** The longest field name, in bytes: a Postgres identifier. Mirrors `zn_sql::ident::MAX_IDENT_LEN`. */
export const MAX_FIELD_NAME_BYTES = 63;

export interface ModelDef<F extends Fields> {
  readonly label: string;
  readonly help: string;
  /** In display order. One model per file; the file is named after the entity. */
  readonly fields: F;
}

export interface OrderTerm<F extends Fields> {
  /** A field of the model or a system column (`created_at`, `id`, ...), as the engine sorts on both. */
  readonly field: (keyof F & string) | SystemColumnName;
  readonly desc?: boolean;
}

export interface Capabilities<F extends Fields> {
  /** Field-level change history. */
  readonly history?: boolean;
  /**
   * Messages, notes and threads on each record: `true`, or the roles that post (default: the model's
   * update right) and that see internal notes, as role ids.
   */
  readonly timeline?: boolean | { readonly post?: string; readonly internal?: string };
  /** Fields included in global and full-text search. */
  readonly search?: readonly (keyof F & string)[];
  /** Field paths kept in the semantic index. */
  readonly embed?: readonly FieldPath<F>[];
  /** Records may carry attachments. */
  readonly files?: boolean;
  /** Projected to the analytics store when one is configured. */
  readonly analytics?: boolean;
  /** Rows cannot change once this holds (e.g. posted entries). */
  readonly immutableWhen?: Filter<F>;
  /** On the company model: the `file` field of the logo and the `string` fields of the two colours templates use. */
  readonly brand?: { readonly logo: keyof F & string; readonly color: keyof F & string; readonly accent: keyof F & string };
  /** On the model that holds currencies: the code, decimals and symbol fields (decisions 7.20 part 2). */
  readonly currency?: { readonly code: keyof F & string; readonly decimals: keyof F & string; readonly symbol?: keyof F & string };
}

declare const constraintKey: unique symbol;

export interface Constraint<F extends Fields> {
  readonly json: ConstraintJson;
  readonly [constraintKey]?: (fields: F) => F;
}

export interface ModelOptions<F extends Fields> {
  /** Field that shows a record in references and search results. */
  readonly display?: keyof F & string;
  /** Default sort; the engine sorts by id when there is none. */
  readonly order?: readonly OrderTerm<F>[];
  readonly capabilities?: Capabilities<F>;
  readonly constraints?: readonly Constraint<F>[];
  /** Operations on the model's records, each naming an exported logic function (`action(...)`). */
  readonly actions?: readonly Action<F>[];
  /** This model holds the users: which of its fields are the login, active flag, roles and companies. */
  readonly principal?: PrincipalOptions<F>;
  /** The model represents a person: an erasure starts at one of its records (decisions 7.11). */
  readonly person?: boolean;
  /** Records whose `field` is older than `after` days are deleted or anonymised by `zn maintain`. */
  readonly retention?: Retention<F>;
}

export interface Retention<F extends Fields> {
  /** A stored date or datetime field: the record's end, such as `closed_on`. */
  readonly field: keyof F & string;
  /** Days after `field` when the record goes. */
  readonly after: number;
  readonly action: "delete" | "anonymise";
  /** The least period in days a tenant may set; `after` when left out. */
  readonly min?: number;
}

export interface Model<F extends Fields = Fields> {
  readonly kind: "model";
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly fields: F;
  readonly options: ModelOptions<F>;
}

export interface Extension<F extends Fields = Fields> {
  readonly kind: "extension";
  /** Model id owned by a module this module depends on. */
  readonly target: string;
  readonly fields: F;
}

/**
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `model()`.
 */
export function defineModel<F extends Fields>(id: string, input: ModelDef<F>, optionsInput: NoInfer<ModelOptions<F>> = {}): Model<F> {
  requireModelId("model id", id);
  // Checked and recorded from one plain copy, read without running module code (`snapshot.ts`); a
  // condition the SDK recorded is kept as it is.
  const def = plainCopy(input, `the definition of ${id}`, { functions: "drop", keep: isCondition }) as ModelDef<F>;
  const options = plainCopy(optionsInput, `the options of ${id}`, { functions: "drop", keep: isCondition }) as ModelOptions<F>;
  requireText(`label of ${id}`, def.label);
  requireText(`help of ${id}`, def.help);
  checkFields(id, def.fields, true);
  const names = Object.keys(def.fields);
  const known = (what: string, name: string, system = false): void => {
    if (!names.includes(name)) {
      throw new DefinitionError(`${what} of ${id} names unknown field ${JSON.stringify(name)}`, `use one of ${(system ? [...names, ...SYSTEM_COLUMN_NAMES] : names).join(", ")}`);
    }
  };
  // A sort term, a logic constraint's depends and an action's reads may also name a system column (the
  // engine sorts on one; `zn check` and the runtime read one); a path never continues past one, so it
  // may end at one and never go on from it, and a dotted path starts at a field.
  const knownTerm = (what: string, name: string): void => (isSystemColumnName(name) ? undefined : known(what, name, true));
  const knownPath = (what: string, path: string): void => {
    requireEndAtSystemColumn(`${what} of ${id}`, path);
    if (!isSystemColumnName(path)) known(what, path.split(".")[0] ?? path, true);
  };
  if (options.display !== undefined) known("display", options.display);
  for (const term of options.order ?? []) knownTerm("order", term.field);
  for (const name of options.capabilities?.search ?? []) known("search", name);
  for (const path of options.capabilities?.embed ?? []) {
    requireEndAtSystemColumn(`embed of ${id}`, path);
    known("embed", path.split(".")[0] ?? path);
  }
  const constraintNames = new Set<string>();
  for (const constraint of options.constraints ?? []) {
    if (constraintNames.has(constraint.json.name)) {
      throw new DefinitionError(`${id} declares constraint ${constraint.json.name} twice`);
    }
    constraintNames.add(constraint.json.name);
    if (constraint.json.kind === "unique") {
      for (const name of constraint.json.fields) known(`constraint ${constraint.json.name}`, name);
    }
    if (constraint.json.kind === "logic") {
      for (const path of constraint.json.depends) knownPath(`constraint ${constraint.json.name}`, path);
    }
  }
  const actionNames = new Set<string>();
  for (const { json } of options.actions ?? []) {
    if (actionNames.has(json.name)) {
      throw new DefinitionError(`${id} declares action ${json.name} twice`);
    }
    actionNames.add(json.name);
    for (const path of json.reads ?? []) knownPath(`action ${json.name}`, path);
  }
  checkPrivacy(id, def.fields, options);
  if (options.principal !== undefined) {
    principalJson(id, def.fields, options.principal);
    const login = options.principal.login;
    const unique = (options.constraints ?? []).some((c) => c.json.kind === "unique" && c.json.fields.length === 1 && c.json.fields[0] === login);
    if (!unique) {
      throw new DefinitionError(`principal login ${login} of ${id} has no unique constraint on it alone`, `add unique("${login}_unique", ["${login}"], "...") to the constraints`);
    }
  }
  return sealed({ kind: "model", id, label: def.label, help: def.help, fields: def.fields, options }, `model ${id}`);
}

/**
 * Add fields to a model owned by a module listed in `depends`. File: `models/<module>_<entity>.ts`.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `extend()`.
 */
export function extendModel<F extends Fields>(target: string, input: { readonly fields: F }): Extension<F> {
  requireModelId("extension target", target);
  const def = plainCopy(input, `the extension of ${target}`) as { readonly fields: F };
  checkFields(target, def.fields, false);
  return sealed({ kind: "extension", target, fields: def.fields }, `the extension of ${target}`);
}

/**
 * No two records may share the values of `fields`.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write a `checks` entry `{ unique, message }` of `model()`.
 */
export function unique<F extends Fields>(name: string, fields: readonly NoInfer<keyof F & string>[], message: string): Constraint<F> {
  requireSnake("constraint name", name);
  requireText(`message of constraint ${name}`, message);
  if (fields.length === 0) {
    throw new DefinitionError(`unique constraint ${name} needs at least one field`);
  }
  return { json: { kind: "unique", name, fields: [...fields], message } };
}

/**
 * Every record must satisfy `filter` (fields of the same record only: no dotted paths).
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write a `checks` entry `{ where, message }` of `model()`.
 */
export function check<F extends Fields>(name: string, filter: NoInfer<Filter<F>>, message: string): Constraint<F> {
  requireSnake("constraint name", name);
  requireText(`message of constraint ${name}`, message);
  const dotted = paths(filter.ast).filter((path) => path.includes("."));
  if (dotted.length > 0) {
    throw new DefinitionError(
      `check constraint ${name} reads ${dotted.join(", ")} through a reference`,
      "a check constraint may use fields of the same record only; enforce cross-record rules in logic",
    );
  }
  return { json: { kind: "check", name, filter: declaredAst(filter, `check constraint ${name}`), message } };
}

function checkFields(model: string, fields: Fields, owned: boolean): void {
  const names = Object.keys(fields);
  if (!owned && names.length === 0) {
    throw new DefinitionError(`the extension of ${model} adds no fields`);
  }
  for (const name of names) {
    const type = fields[name]?.type;
    requireColumnName(`field of ${model}`, `field ${model}.${name}`, name, type);
    if (RECORD_MEMBERS.includes(name)) {
      throw new DefinitionError(
        `field ${model}.${name} takes the name of a member every record or action draft has, so the field and the member would collide`,
        `rename it; reserved: ${RECORD_MEMBERS.join(", ")}`,
        CODES.recordMember,
      );
    }
    if (owned && type?.kind === "money" && fields[type.currency]?.type.kind !== "ref") {
      throw new DefinitionError(`money field ${model}.${name} names currency ${JSON.stringify(type.currency)}, which is not a reference field of ${model}`);
    }
  }
}

/** Every field path a filter names. */
function paths(ast: FilterJson): string[] {
  if (Array.isArray(ast)) return [(ast as readonly [string, ...unknown[]])[0]];
  if ("window" in ast) return ast.window.end === undefined ? [ast.window.start] : [ast.window.start, ast.window.end];
  const group = ast as { readonly and?: readonly FilterJson[]; readonly or?: readonly FilterJson[]; readonly not?: FilterJson };
  if (group.not !== undefined) return paths(group.not);
  return (group.and ?? group.or ?? []).flatMap(paths);
}

// ── Names of fields and action arguments ──

/**
 * The rules every field and action argument name follows, as `zn check`'s `name()` applies them to both
 * (`check/fields.rs`, `check/params.rs`): snake_case without `__`, not a system column, not a hidden
 * Postgres column, at most `MAX_FIELD_NAME_BYTES`, and no `_id`/`_ids` suffix (a reference is named by
 * what it holds). `what` names the kind for the snake_case refusal, `label` the one name for the others.
 */
export function requireColumnName(what: string, label: string, name: string, type: FieldTypeJson | undefined): void {
  requireSnake(what, name);
  if (SYSTEM_COLUMNS.includes(name)) {
    throw new DefinitionError(`${label} uses a system column name`, `rename it; reserved: ${SYSTEM_COLUMNS.join(", ")}`);
  }
  if (PG_SYSTEM_COLUMNS.includes(name)) {
    throw new DefinitionError(`${label} uses a hidden column name Postgres adds to every table`, `rename it; reserved: ${PG_SYSTEM_COLUMNS.join(", ")}`);
  }
  // snake_case is ASCII, so its length is its byte length.
  if (name.length > MAX_FIELD_NAME_BYTES) {
    throw new DefinitionError(`${label} is ${String(name.length)} bytes long`, `shorten the name to at most ${String(MAX_FIELD_NAME_BYTES)} characters`);
  }
  const suffix = /_ids?$/.exec(name);
  if (suffix !== null) {
    const held = type !== undefined && "target" in type ? type.target.slice(type.target.indexOf(":") + 1) : undefined;
    const suggestion = held === undefined ? name.slice(0, suffix.index) : type?.kind === "ref" ? held : `${held}s`;
    throw new DefinitionError(`${label} ends in _id or _ids`, `name it by what it holds, e.g. ${suggestion}`);
  }
}

// ── Person models and retention (decisions 7.11) ──

const RETENTION_KEYS: readonly string[] = ["field", "after", "action", "min"];

/** The longest retention period and minimum, in days. Mirrors `zn_engine::manifest::MAX_RETENTION_DAYS`. */
export const MAX_RETENTION_DAYS = 1_000_000;

/** `person` and `retention` of a model, refused here where `zn check` would (`ZN-E267`). */
function checkPrivacy<F extends Fields>(id: string, fields: F, options: ModelOptions<F>): void {
  if (options.person !== undefined && typeof options.person !== "boolean") {
    throw new DefinitionError(`person of ${id} must be true or false`);
  }
  const r = options.retention;
  if (r === undefined) return;
  for (const key of Object.keys(r)) {
    if (!RETENTION_KEYS.includes(key)) throw new DefinitionError(`retention of ${id} has unknown key ${JSON.stringify(key)}`, `use ${RETENTION_KEYS.join(", ")}`);
  }
  const kind = fields[r.field]?.type.kind;
  if (kind !== "date" && kind !== "datetime") {
    throw new DefinitionError(`retention of ${id} counts from ${JSON.stringify(r.field)}, which is not a date or datetime field (zn check ZN-E267)`, "name the date the record ends, such as closed_on");
  }
  const field = fields[r.field];
  if (field?.sensitive === true || (field?.compute !== undefined && field.compute.store !== true)) {
    throw new DefinitionError(`retention of ${id} counts from ${r.field}, which is sensitive or not stored (zn check ZN-E267)`, "count from a stored date that is not sensitive");
  }
  const days = (what: string, value: unknown): void => {
    if (!Number.isSafeInteger(value) || (value as number) < 1 || (value as number) > MAX_RETENTION_DAYS) {
      throw new DefinitionError(`retention ${what} of ${id} must be a whole number of days from 1 to ${String(MAX_RETENTION_DAYS)}, got ${String(value)} (zn check ZN-E267)`);
    }
  };
  days("after", r.after);
  if (r.action !== "delete" && r.action !== "anonymise") {
    throw new DefinitionError(`retention action of ${id} is ${JSON.stringify(r.action)}`, 'use "delete" or "anonymise"');
  }
  if (r.min !== undefined) {
    days("min", r.min);
    if (r.min > r.after) throw new DefinitionError(`retention min of ${id} (${String(r.min)} days) is longer than after (${String(r.after)} days) (zn check ZN-E267)`, "set min to at most after");
  }
}

/** A retention policy as the manifest writes it: keys in the Rust order, `min` only when given. */
export function retentionJson(r: Retention<Fields>): RetentionJson {
  return { field: r.field, after: r.after, action: r.action, ...(r.min === undefined ? {} : { min: r.min }) };
}
