// The manifest template comes out of the sandbox, so it is untrusted data: check the parts the build
// relies on, then set every `stable_id` from the lockfile. The engine's `zn check` validates the rest.

import { fileURLToPath } from "node:url";

import { disabledNames, disabledOf } from "./disabled.ts";
import { CODES, DefinitionError, FUNCTION_NAME, MODEL_ID, SNAKE } from "./errors.ts";
import { SchemaSet } from "./json-schema.ts";
import { type Current, type Lockfile, own } from "./lock.ts";
import type { LogicFileJson, ManifestJson } from "./manifest.ts";

interface Holder {
  stable_id?: number;
  readonly fields: { readonly name: string; stable_id: number }[];
}

/** A checked template: what the build numbers, with the names reconcile needs. */
export interface Template {
  readonly json: ManifestJson;
  readonly name: string;
  readonly depends: readonly string[];
  readonly models: readonly (Holder & { readonly id: string })[];
  readonly extensions: readonly (Holder & { readonly target: string })[];
  /** `module.disabled`, checked and sorted. */
  readonly disabled: readonly string[];
}

export function readTemplate(value: unknown): Template {
  const bad = (why: string): never => {
    throw new DefinitionError(`the definitions produced a malformed manifest: ${why}`, undefined, CODES.evaluation);
  };
  const obj = (v: unknown, where: string): Record<string, unknown> =>
    typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : bad(`${where} must be an object`);
  const list = (v: unknown, where: string): unknown[] => (v === undefined ? [] : Array.isArray(v) ? v : bad(`${where} must be a list`));
  const text = (v: unknown, pattern: RegExp, where: string): string =>
    typeof v === "string" && pattern.test(v) ? v : bad(`${where} is ${JSON.stringify(v)}`);

  const forbidden = forbiddenKey(value, "");
  if (forbidden !== undefined) bad(`key "__proto__" at ${forbidden}`);
  const root = obj(value, "the manifest");
  if (root["format"] !== 1) bad("format must be 1");
  const module = obj(root["module"], "module");
  const name = text(module["name"], SNAKE, "module.name");
  const depends = list(module["depends"], "module.depends").map((d, i) => text(d, SNAKE, `module.depends/${i}`));
  if (depends.includes(name) || new Set(depends).size !== depends.length) bad(`module ${name} depends on itself or lists a module twice`);
  const disabled = disabledOf(root);
  if (JSON.stringify(disabled) !== JSON.stringify(module["disabled"] ?? [])) bad("module.disabled is not sorted");
  const owner = (id: string): string => id.slice(0, id.indexOf(":"));
  // Every model and role id the manifest names must belong to the module or a module it depends on.
  const reachable = (v: unknown, where: string): string => {
    const id = text(v, MODEL_ID, where);
    if (owner(id) !== name && !depends.includes(owner(id))) bad(`${where} ${id} is outside ${name} and its dependencies`);
    return id;
  };
  const seen = new Set<string>();
  const holder = (v: unknown, key: "id" | "target", where: string): Holder & Record<"id" | "target", string> => {
    const h = obj(v, where);
    const id = text(h[key], MODEL_ID, `${where}.${key}`);
    if (seen.has(id)) bad(`${id} appears twice`);
    seen.add(id);
    if (key === "id" ? owner(id) !== name : !depends.includes(owner(id))) bad(`${where}.${key} ${id} is outside ${name} and its dependencies`);
    const names = new Set<string>();
    const fields = list(h["fields"], `${where}.fields`).map((f, i) => {
      const field = obj(f, `${where}.fields/${i}`);
      const fieldName = text(field["name"], SNAKE, `${where}.fields/${i}.name`);
      if (names.has(fieldName)) bad(`${id}.${fieldName} appears twice`);
      names.add(fieldName);
      const type = obj(field["type"], `${where}.fields/${i}.type`);
      if (type["kind"] === "ref" || type["kind"] === "ref_many" || type["kind"] === "children") {
        reachable(type["target"], `${where}.fields/${i}.type.target`);
      }
      return field as { name: string; stable_id: number };
    });
    return Object.assign(h, { fields }) as unknown as Holder & Record<"id" | "target", string>;
  };
  const models = list(root["models"], "models").map((m, i) => holder(m, "id", `models/${i}`));
  const extensions = list(root["extensions"], "extensions").map((e, i) => holder(e, "target", `extensions/${i}`));
  const off = disabledNames(disabled, "models");
  for (const model of models) if (off.has(model.id.slice(name.length + 1))) bad(`${model.id} comes from a disabled file`);
  for (const ext of extensions) if (off.has(ext.target.replace(":", "_"))) bad(`the extension of ${ext.target} comes from a disabled file`);
  // The parent is the trust boundary: repeat the cross-file checks the sandbox already ran, because
  // definition code could have tampered with what the sandbox reported.
  list(root["roles"], "roles").forEach((r, i) => {
    const role = obj(r, `roles/${i}`);
    const id = text(role["id"], MODEL_ID, `roles/${i}.id`);
    if (owner(id) !== name) bad(`roles/${i}.id ${id} must be named ${name}:<role>`);
    list(role["implies"], `roles/${i}.implies`).forEach((implied, j) => reachable(implied, `roles/${i}.implies/${j}`));
  });
  list(root["access"], "access").forEach((a, i) => {
    const access = obj(a, `access/${i}`);
    reachable(access["model"], `access/${i}.model`);
    reachable(access["role"], `access/${i}.role`);
  });
  list(root["rules"], "rules").forEach((r, i) => {
    const rule = obj(r, `rules/${i}`);
    reachable(rule["model"], `rules/${i}.model`);
    list(rule["roles"], `rules/${i}.roles`).forEach((role, j) => reachable(role, `rules/${i}.roles/${j}`));
  });
  // The actions of models and of extensions (decisions 2.2 "Actions an extension adds") alike.
  const holders: [string, unknown][] = [
    ...list(root["models"], "models").map((m, i): [string, unknown] => [`models/${i}`, m]),
    ...list(root["extensions"], "extensions").map((e, i): [string, unknown] => [`extensions/${i}`, e]),
  ];
  holders.forEach(([at, h]) => {
    list(obj(h, at)["actions"], `${at}.actions`).forEach((a, k) => {
      const where = `${at}.actions/${k}`;
      list(obj(a, where)["roles"], `${where}.roles`).forEach((role, j) => reachable(role, `${where}.roles/${j}`));
      list(obj(a, where)["params"], `${where}.params`).forEach((p, j) => {
        const type = obj(obj(p, `${where}.params/${j}`)["type"], `${where}.params/${j}.type`);
        if (type["kind"] === "ref") reachable(type["target"], `${where}.params/${j}.type.target`);
      });
    });
  });
  list(root["schedules"], "schedules").forEach((s, i) => {
    const schedule = obj(s, `schedules/${i}`);
    reachable(schedule["run_as"], `schedules/${i}.run_as`);
    if (schedule["model"] !== undefined) reachable(schedule["model"], `schedules/${i}.model`);
  });
  // Mail, mailbox and report ids are the module's own; the models, roles and mails they name are reachable.
  for (const key of ["mails", "mailboxes", "reports"] as const) {
    const ids = new Set<string>();
    list(root[key], key).forEach((d, i) => {
      const def = obj(d, `${key}/${i}`);
      const id = text(def["id"], MODEL_ID, `${key}/${i}.id`);
      if (owner(id) !== name) bad(`${key}/${i}.id ${id} must be named ${name}:<name>`);
      if (ids.has(id)) bad(`${id} appears twice in ${key}`);
      ids.add(id);
      reachable(def["model"], `${key}/${i}.model`);
      for (const roleKey of ["roles", "extra", "customize"]) list(def[roleKey], `${key}/${i}.${roleKey}`).forEach((role, j) => reachable(role, `${key}/${i}.${roleKey}/${j}`));
      if (def["role"] !== undefined) reachable(def["role"], `${key}/${i}.role`);
      if (def["acknowledge"] !== undefined) reachable(def["acknowledge"], `${key}/${i}.acknowledge`);
    });
  }
  // Partials, patches and views are files the build reads itself (`template-files.ts`, `views/` per decisions 4.2
  // part 11.3), never definitions: a view written by definition code would skip the build's parse.
  for (const key of ["partials", "patches", "views"]) if (root[key] !== undefined) bad(`${key} is written by the build, not by definitions`);
  list(root["models"], "models").forEach((m, i) => {
    const caps = obj(m, `models/${i}`)["capabilities"];
    const timeline = caps === undefined ? undefined : obj(caps, `models/${i}.capabilities`)["timeline"];
    if (timeline !== undefined) {
      const t = obj(timeline, `models/${i}.capabilities.timeline`);
      for (const roleKey of ["post", "internal"]) if (t[roleKey] !== undefined) reachable(t[roleKey], `models/${i}.capabilities.timeline.${roleKey}`);
    }
  });
  holders.forEach(([at, h]) => {
    list(obj(h, at)["actions"], `${at}.actions`).forEach((a, k) => {
      list(obj(a, `${at}.actions/${k}`)["sends"], `${at}.actions/${k}.sends`).forEach((mail, j) => reachable(mail, `${at}.actions/${k}.sends/${j}`));
    });
  });
  if (Object.hasOwn(root, "logic")) bad("logic is written by the build from logic/*.ts, never by definitions");
  if (root["principal"] !== undefined) {
    const model = text(obj(root["principal"], "principal")["model"], MODEL_ID, "principal.model");
    if (owner(model) !== name) bad(`principal.model ${model} must be a model of ${name}`);
  }
  return { json: root as unknown as ManifestJson, name, depends, models, extensions, disabled };
}

/** The names reconcile has to number; `owners` maps each extended model id to its owner's key. */
export function currentOf(template: Template, owners: ReadonlyMap<string, { readonly module: string; readonly model: number }>): Current {
  return {
    models: template.models.map((m) => ({ id: m.id, fields: m.fields.map((f) => f.name) })),
    extensions: template.extensions.map((e) => {
      const key = owners.get(e.target);
      if (key === undefined) throw new DefinitionError(`no owner key for ${e.target}`, undefined, CODES.ownerUnknown);
      return { ...key, target: e.target, fields: e.fields.map((f) => f.name) };
    }),
  };
}

/** Set every `stable_id` of the template from `lock`, in place, and return the finished manifest. */
export function numberTemplate(template: Template, lock: Lockfile, owners: ReadonlyMap<string, { readonly module: string; readonly model: number }>): ManifestJson {
  const missing = (what: string): never => {
    throw new DefinitionError(`${what} has no stable id in schema.lock.json`, "run the build without --frozen to update the lockfile", CODES.lockStale);
  };
  for (const model of template.models) {
    const entry = own(lock.models, model.id) ?? missing(model.id);
    model.stable_id = entry.id;
    for (const field of model.fields) field.stable_id = own(entry.fields, field.name) ?? missing(`${model.id}.${field.name}`);
  }
  for (const ext of template.extensions) {
    const key = owners.get(ext.target);
    const entry = lock.extensions.find((e) => e.module === key?.module && e.model === key.model) ?? missing(ext.target);
    for (const field of ext.fields) field.stable_id = own(entry.fields, field.name) ?? missing(`${ext.target}.${field.name}`);
  }
  return template.json;
}

/** JSON pointer of the first `__proto__` key anywhere in `value`, if any. */
function forbiddenKey(value: unknown, at: string): string | undefined {
  if (Array.isArray(value)) {
    for (const [i, item] of value.entries()) {
      const found = forbiddenKey(item, `${at}/${i}`);
      if (found !== undefined) return found;
    }
  } else if (typeof value === "object" && value !== null) {
    for (const key of Object.keys(value)) {
      if (key === "__proto__") return `${at}/${key}`;
      const found = forbiddenKey((value as Record<string, unknown>)[key], `${at}/${key}`);
      if (found !== undefined) return found;
    }
  }
  return undefined;
}

/**
 * The SDK's own `schema/` folder: the JSON schemas the finished manifest is checked against (`stamp.ts` hashes them),
 * copies of the repository's `spec/*.schema.json` that ship with the package, so a build reads nothing outside it.
 * `test/schema-copies.test.ts` and `tools/check_repo.py` fail when a copy differs from its source.
 */
export const SCHEMAS = fileURLToPath(new URL("../schema/", import.meta.url));
const schemas = new SchemaSet(SCHEMAS);

/** The finished manifest must match `spec/manifest.schema.json` exactly: no unknown keys, right types. */
export function checkManifest(manifest: ManifestJson): void {
  const errors = schemas.validate("manifest.schema.json", manifest);
  if (errors.length > 0) {
    throw new DefinitionError(
      `the definitions produced a manifest that does not match @znova/sdk/manifest.schema.json:\n  - ${errors.slice(0, 20).join("\n  - ")}`,
      undefined,
      CODES.evaluation,
    );
  }
}

/** The evaluated logic bundle as the sandbox reported it, checked. */
export interface LogicResult {
  readonly text: string;
  readonly files: readonly LogicFileJson[];
  readonly exports: readonly string[];
}

/** A logic file, or an SDK library the bundle inlines (`libraries.ts`). */
const LOGIC_PATH = /^(?:(?:logic|models|lib)\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts|lib\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.server\.ts|@znova\/sdk\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*)$/;

/** Check the logic bundle the sandbox reported (untrusted, like the template); `undefined`: no logic. */
export function readLogic(value: unknown): LogicResult | undefined {
  if (value === undefined) return undefined;
  const bad = (why: string): never => {
    throw new DefinitionError(`the sandbox reported a malformed logic bundle: ${why}`, undefined, CODES.evaluation);
  };
  const root = typeof value === "object" && value !== null ? (value as Record<string, unknown>) : bad("not an object");
  const text = typeof root["text"] === "string" ? root["text"] : bad("text is not a string");
  const files = Array.isArray(root["files"]) ? (root["files"] as unknown[]) : bad("files is not a list");
  const exports = Array.isArray(root["exports"]) ? (root["exports"] as unknown[]) : bad("exports is not a list");
  if (files.length === 0) bad("files is empty");
  const checkedFiles = files.map((f, i): LogicFileJson => {
    const file = typeof f === "object" && f !== null ? (f as Record<string, unknown>) : bad(`files/${i} is not an object`);
    const path = typeof file["path"] === "string" && LOGIC_PATH.test(file["path"]) ? file["path"] : bad(`files/${i}.path`);
    const line = Number.isSafeInteger(file["line"]) ? (file["line"] as number) : bad(`files/${i}.line`);
    return { path, line };
  });
  checkedFiles.forEach((f, i) => {
    const previous = checkedFiles[i - 1];
    if (previous === undefined ? f.line !== 1 : f.line <= previous.line) bad(`files/${i} starts on line ${f.line}`);
  });
  const checkedExports = exports.map((e, i) => (typeof e === "string" && FUNCTION_NAME.test(e) ? e : bad(`exports/${i}`)));
  checkedExports.forEach((e, i) => {
    const previous = checkedExports[i - 1];
    if (previous !== undefined && previous >= e) bad(`exports/${i} ${e} is out of order or repeated`);
  });
  return { text, files: checkedFiles, exports: checkedExports };
}

/** Every logic function the manifest names, with where it is named. */
export function functionReferences(manifest: ManifestJson): { readonly name: string; readonly where: string }[] {
  const found: { name: string; where: string }[] = [];
  const holders = [...(manifest.models ?? []).map((m) => ({ id: m.id, fields: m.fields })), ...(manifest.extensions ?? []).map((e) => ({ id: e.target, fields: e.fields }))];
  for (const { id, fields } of holders) {
    for (const field of fields) {
      if (field.compute !== undefined) found.push({ name: field.compute.function, where: `compute of ${id}.${field.name}` });
      if (field.default_function !== undefined) found.push({ name: field.default_function, where: `defaultFunction of ${id}.${field.name}` });
    }
  }
  for (const model of manifest.models ?? []) {
    for (const constraint of model.constraints ?? []) {
      if (constraint.kind === "logic") found.push({ name: constraint.function, where: `constraint ${constraint.name} of ${model.id}` });
    }
    for (const action of model.actions ?? []) found.push({ name: action.function, where: `action ${action.name} of ${model.id}` });
  }
  for (const ext of manifest.extensions ?? []) {
    for (const action of ext.actions ?? []) found.push({ name: action.function, where: `action ${action.name} of ${ext.target}` });
  }
  for (const schedule of manifest.schedules ?? []) found.push({ name: schedule.function, where: `schedule ${schedule.name}` });
  for (const mail of manifest.mails ?? []) if (mail.data !== undefined) found.push({ name: mail.data, where: `data of mail ${mail.id}` });
  for (const report of manifest.reports ?? []) if (report.data !== undefined) found.push({ name: report.data, where: `data of report ${report.id}` });
  for (const mailbox of manifest.mailboxes ?? []) {
    found.push({ name: mailbox.create, where: `create of mailbox ${mailbox.id}` });
    if (mailbox.reply !== undefined) found.push({ name: mailbox.reply, where: `reply of mailbox ${mailbox.id}` });
  }
  return found;
}
