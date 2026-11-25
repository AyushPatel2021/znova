// Turns a module's definitions into the manifest template: `manifest.json` with every `stable_id` set to 0.
// Runs inside the sandbox that evaluates the definitions; the build numbers the template from the lockfile
// outside it (`template.ts`). Keys follow the Rust field order and defaults are left out, exactly as
// `zn-engine` serializes, so the engine reads the result back unchanged.

import { DefinitionError } from "./errors.ts";
import type { FieldDef } from "./fields.ts";
import { principalJson } from "./logic.ts";
import type { CapabilitiesJson, FieldJson, ManifestJson, ModelExtensionJson, ModelJson, RoleJson } from "./manifest.ts";
import { MANIFEST_FORMAT } from "./manifest.ts";
import type { Capabilities, Extension, Fields, Model } from "./model.ts";
import type { Module } from "./module.ts";
import type { Schedule } from "./schedule.ts";
import type { Security } from "./security.ts";

export interface ModuleParts {
  readonly module: Module;
  readonly models: readonly Model[];
  readonly extensions: readonly Extension[];
  readonly security: Security | undefined;
  /** From `schedules.ts`, sorted by name. */
  readonly schedules: readonly Schedule[];
}

/** Checks that span files: ids belong to this module, references stay within `depends`. */
export function validateParts(parts: ModuleParts): void {
  const { name, depends } = parts.module;
  const errors: string[] = [];
  const owner = (id: string): string => id.slice(0, id.indexOf(":"));
  const reachable = (id: string): boolean => owner(id) === name || depends.includes(owner(id));
  const unreachable = (what: string, id: string): void => {
    errors.push(`${what} ${id} belongs to module ${owner(id)}, which ${name} does not depend on (add it to depends)`);
  };
  const seen = new Set<string>();
  for (const model of parts.models) {
    if (owner(model.id) !== name) errors.push(`model ${model.id} must be named ${name}:<entity> in module ${name}`);
    if (seen.has(model.id)) errors.push(`model ${model.id} is defined twice`);
    seen.add(model.id);
    references(model.id, model.fields);
  }
  for (const ext of parts.extensions) {
    if (owner(ext.target) === name) errors.push(`${ext.target} is owned by ${name}: add the fields to its defineModel instead`);
    else if (!reachable(ext.target)) unreachable("extended model", ext.target);
    if (seen.has(ext.target)) errors.push(`${ext.target} is extended twice: keep one file per extended model`);
    seen.add(ext.target);
    references(ext.target, ext.fields);
  }
  for (const role of parts.security?.roles ?? []) {
    if (owner(role.id) !== name) errors.push(`role ${role.id} must be named ${name}:<role> in module ${name}`);
    for (const implied of role.implies) if (!reachable(implied)) unreachable(`role implied by ${role.id}`, implied);
  }
  for (const { json } of [...(parts.security?.access ?? []), ...(parts.security?.rules ?? [])]) {
    if (!reachable(json.model)) unreachable("model", json.model);
    for (const role of "role" in json ? [json.role] : (json.roles ?? [])) if (!reachable(role)) unreachable("role", role);
  }
  for (const model of parts.models) {
    for (const { json } of model.options.actions ?? []) {
      for (const role of json.roles ?? []) if (!reachable(role)) unreachable(`role of action ${model.id}.${json.name}`, role);
      for (const param of json.params ?? []) {
        if (param.type.kind === "ref" && !reachable(param.type.target)) unreachable(`target of argument ${param.name} of action ${model.id}.${json.name}`, param.type.target);
      }
    }
  }
  for (const { json } of parts.schedules) {
    if (!reachable(json.run_as)) unreachable(`role of schedule ${json.name}`, json.run_as);
    if (json.model !== undefined && !reachable(json.model)) unreachable(`model of schedule ${json.name}`, json.model);
  }
  const principals = parts.models.filter((m) => m.options.principal !== undefined).map((m) => m.id);
  if (principals.length > 1) errors.push(`principal is declared on ${principals.join(" and ")}: users live in one model`);
  if (errors.length > 0) {
    throw new DefinitionError(`module ${name} is inconsistent:\n  - ${errors.join("\n  - ")}`);
  }

  function references(model: string, fields: Fields): void {
    for (const [field, def] of Object.entries(fields)) {
      const type = def.type;
      if ((type.kind === "ref" || type.kind === "ref_many" || type.kind === "children") && !reachable(type.target)) {
        unreachable(`target of ${model}.${field}`, type.target);
      }
    }
  }
}

export function emitTemplate(parts: ModuleParts): ManifestJson {
  const { module } = parts;
  const info = {
    name: module.name,
    version: module.version,
    framework: module.framework,
    label: module.label,
    summary: module.summary,
    ...(module.depends.length > 0 ? { depends: [...module.depends] } : {}),
    ...(module.bridge === true ? { bridge: true as const } : {}),
    ...(module.disabled.length > 0 ? { disabled: [...module.disabled] } : {}),
  };
  const models = parts.models.map(modelJson);
  const extensions = parts.extensions.map((e): ModelExtensionJson => ({ target: e.target, fields: fieldsJson(e.fields) }));
  const roles = (parts.security?.roles ?? []).map(
    (r): RoleJson => ({ id: r.id, label: r.label, help: r.help, ...(r.implies.length > 0 ? { implies: [...r.implies] } : {}) }),
  );
  const access = (parts.security?.access ?? []).map((a) => a.json);
  const rules = (parts.security?.rules ?? []).map((r) => r.json);
  const holder = parts.models.find((m) => m.options.principal !== undefined);
  const principal = holder?.options.principal === undefined ? undefined : principalJson(holder.id, holder.fields, holder.options.principal);
  const schedules = parts.schedules.map((s) => s.json);
  return {
    format: MANIFEST_FORMAT,
    module: info,
    ...(models.length > 0 ? { models } : {}),
    ...(extensions.length > 0 ? { extensions } : {}),
    ...(roles.length > 0 ? { roles } : {}),
    ...(access.length > 0 ? { access } : {}),
    ...(rules.length > 0 ? { rules } : {}),
    ...(principal !== undefined ? { principal } : {}),
    ...(schedules.length > 0 ? { schedules } : {}),
  };
}

function modelJson(model: Model): ModelJson {
  const { options } = model;
  const order = (options.order ?? []).map((t) => (t.desc === true ? { field: t.field, desc: true as const } : { field: t.field }));
  const capabilities = capabilitiesJson(options.capabilities ?? {});
  const constraints = (options.constraints ?? []).map((c) => c.json);
  const actions = (options.actions ?? []).map((a) => a.json);
  return {
    id: model.id,
    stable_id: 0,
    label: model.label,
    help: model.help,
    fields: fieldsJson(model.fields),
    ...(order.length > 0 ? { order } : {}),
    ...(options.display !== undefined ? { display: options.display } : {}),
    ...(Object.keys(capabilities).length > 0 ? { capabilities } : {}),
    ...(constraints.length > 0 ? { constraints } : {}),
    ...(actions.length > 0 ? { actions } : {}),
  };
}

function capabilitiesJson(caps: Capabilities<Fields>): CapabilitiesJson {
  return {
    ...(caps.history === true ? { history: true as const } : {}),
    ...(caps.timeline === true ? { timeline: true as const } : {}),
    ...(caps.search !== undefined && caps.search.length > 0 ? { search: [...caps.search] } : {}),
    ...(caps.embed !== undefined && caps.embed.length > 0 ? { embed: [...caps.embed] } : {}),
    ...(caps.files === true ? { files: true as const } : {}),
    ...(caps.analytics === true ? { analytics: true as const } : {}),
    ...(caps.immutableWhen !== undefined ? { immutable_when: caps.immutableWhen.ast } : {}),
  };
}

function fieldsJson(fields: Fields): FieldJson[] {
  return Object.entries(fields).map(([name, def]) => fieldJson(name, def));
}

function fieldJson(name: string, def: FieldDef): FieldJson {
  return {
    name,
    stable_id: 0,
    label: def.label ?? sentence(name),
    help: def.help,
    type: def.type,
    ...(def.required === true ? { required: true as const } : {}),
    ...(def.readonly === true ? { readonly: true as const } : {}),
    ...(def.index === true ? { index: true as const } : {}),
    ...(def.pii !== undefined ? { pii: def.pii } : {}),
    ...(def.secret === true ? { secret: true as const } : {}),
    ...(def.default !== undefined ? { default: def.default } : {}),
    ...(def.compute !== undefined ? { compute: def.compute } : {}),
    ...(def.defaultFunction !== undefined ? { default_function: def.defaultFunction } : {}),
  };
}

/** `closed_on` becomes `Closed on`. */
export function sentence(name: string): string {
  const words = name.replaceAll("_", " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}
