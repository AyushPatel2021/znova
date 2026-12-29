// Turns a module's definitions into the manifest template: `manifest.json` with every `stable_id` set to 0.
// Runs inside the sandbox that evaluates the definitions; the build numbers the template from the lockfile
// outside it (`template.ts`). Keys follow the Rust field order and defaults are left out, exactly as
// `zn-engine` serializes, so the engine reads the result back unchanged.

import { DefinitionError } from "./errors.ts";
import type { FieldDef } from "./fields.ts";
import { principalJson } from "./logic.ts";
import type { ActionJson, CapabilitiesJson, FieldJson, ManifestJson, ModelExtensionJson, ModelJson, RoleJson, TimelineJson } from "./manifest.ts";
import { MANIFEST_FORMAT } from "./manifest.ts";
import { type Capabilities, type Extension, type Fields, type Model, retentionJson } from "./model.ts";
import type { Module } from "./module.ts";
import { type Roles, rolesOf } from "./roles.ts";
import type { Schedule } from "./schedule.ts";
import type { Mail } from "./mail.ts";
import type { Mailbox } from "./mailbox.ts";
import type { Report } from "./report.ts";
import type { Role, Security } from "./security.ts";
import type { Authored } from "./define.ts";
import type { Generator } from "./generator.ts";
import type { ModelAccessJson, RecordRuleJson } from "./manifest.ts";
import { declaredAst } from "./filter.ts";

export interface ModuleParts {
  readonly module: Module;
  readonly models: readonly Model[];
  readonly extensions: readonly Extension[];
  readonly security: Security | undefined;
  /** `roles.ts`, when the module has one. */
  readonly roles?: Roles | undefined;
  /** From `schedules.ts`, sorted by name. */
  readonly schedules: readonly Schedule[];
  /** From `mail/<name>/<name>.ts`, sorted by id. */
  readonly mails?: readonly Mail[];
  /** From `mailboxes.ts`, sorted by id. */
  readonly mailboxes?: readonly Mailbox[];
  /** From `reports/<name>/<name>.ts`, sorted by id. */
  readonly reports?: readonly Report[];
  /** From `generators/*.ts`, in file order: never in the template, `zn-build` writes them to `dist/generators.json`. */
  readonly generators?: readonly Generator[];
}

/** What a model file written with `model()` / `extend()` adds (`define.ts`). */
function authored(def: Model | Extension): Authored | undefined {
  return (def as { readonly authored?: Authored }).authored;
}

/** Every role of the module: `security.ts` and `roles.ts`. */
function allRoles(parts: ModuleParts): Role[] {
  return [...(parts.security?.roles ?? []), ...(parts.roles === undefined ? [] : rolesOf(parts.module.name, parts.roles))];
}

/** Model access entries and record rules: `security.ts` first, then each model file in load order. */
function allAccess(parts: ModuleParts): { access: ModelAccessJson[]; rules: RecordRuleJson[] } {
  const files = [...parts.models, ...parts.extensions].map(authored).filter((a): a is Authored => a !== undefined);
  return {
    access: [...(parts.security?.access ?? []).map((a) => a.json), ...files.flatMap((a) => a.access)],
    rules: [...(parts.security?.rules ?? []).map((r) => r.json), ...files.flatMap((a) => a.rules)],
  };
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
  const roleIds = new Set<string>();
  for (const role of allRoles(parts)) {
    if (owner(role.id) !== name) errors.push(`role ${role.id} must be named ${name}:<role> in module ${name}`);
    if (roleIds.has(role.id)) errors.push(`role ${role.id} is declared twice (security.ts and roles.ts declare roles; keep one)`);
    roleIds.add(role.id);
    for (const implied of role.implies) if (!reachable(implied)) unreachable(`role implied by ${role.id}`, implied);
  }
  const { access, rules } = allAccess(parts);
  const ruleNames = new Set<string>();
  for (const rule of rules) {
    if (ruleNames.has(rule.name)) errors.push(`rule ${rule.name} is declared twice; rule names are unique within the module`);
    ruleNames.add(rule.name);
  }
  const grants = new Set<string>();
  for (const entry of access) {
    const key = `${entry.model} for ${entry.role}`;
    if (grants.has(key)) errors.push(`access entry ${key} is declared twice`);
    grants.add(key);
  }
  for (const json of [...access, ...rules]) {
    if (!reachable(json.model)) unreachable("model", json.model);
    for (const role of "role" in json ? [json.role] : (json.roles ?? [])) if (!reachable(role)) unreachable("role", role);
  }
  const actionHolders = [
    ...parts.models.map((m) => ({ id: m.id, actions: (m.options.actions ?? []).map((a) => a.json) })),
    ...parts.extensions.map((e) => ({ id: e.target, actions: extensionActions(e) })),
  ];
  for (const { id, actions } of actionHolders) {
    for (const json of actions) {
      for (const role of json.roles ?? []) if (!reachable(role)) unreachable(`role of action ${id}.${json.name}`, role);
      for (const param of json.params ?? []) {
        if (param.type.kind === "ref" && !reachable(param.type.target)) unreachable(`target of argument ${param.name} of action ${id}.${json.name}`, param.type.target);
      }
    }
  }
  for (const { json } of parts.schedules) {
    if (!reachable(json.run_as)) unreachable(`role of schedule ${json.name}`, json.run_as);
    if (json.model !== undefined && !reachable(json.model)) unreachable(`model of schedule ${json.name}`, json.model);
  }
  for (const { json } of [...(parts.mails ?? []), ...(parts.mailboxes ?? []), ...(parts.reports ?? [])]) {
    if (owner(json.id) !== name) errors.push(`${json.id} must be named ${name}:<name> in module ${name}`);
    if (!reachable(json.model)) unreachable(`model of ${json.id}`, json.model);
    for (const role of [
      ...("roles" in json ? json.roles : []),
      ...("extra" in json ? (json.extra ?? []) : []),
      ...("customize" in json ? (json.customize ?? []) : []),
      ...("role" in json ? [json.role] : []),
    ]) {
      if (!reachable(role)) unreachable(`role of ${json.id}`, role);
    }
    if ("acknowledge" in json && json.acknowledge !== undefined && !reachable(json.acknowledge)) unreachable(`acknowledgement of ${json.id}`, json.acknowledge);
  }
  const principals = parts.models.filter((m) => m.options.principal !== undefined).map((m) => m.id);
  if (principals.length > 1) errors.push(`principal is declared on ${principals.join(" and ")}: users live in one model`);
  const holders = parts.models.filter((m) => m.options.capabilities?.currency !== undefined).map((m) => m.id);
  if (holders.length > 1) errors.push(`capabilities.currency is declared on ${holders.join(" and ")}: currencies live in one model`);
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
    ...(module.language === undefined ? {} : { language: module.language }),
  };
  const models = parts.models.map(modelJson);
  const extensions = parts.extensions.map((e): ModelExtensionJson => {
    const disable = [...((e as { readonly disable?: readonly string[] }).disable ?? [])].sort();
    const actions = extensionActions(e);
    return { target: e.target, fields: fieldsJson(e.fields), ...(disable.length > 0 ? { disable } : {}), ...(actions.length > 0 ? { actions: [...actions] } : {}) };
  });
  const roles = allRoles(parts).map((r): RoleJson => ({ id: r.id, label: r.label, help: r.help, ...(r.implies.length > 0 ? { implies: [...r.implies] } : {}) }));
  const { access, rules } = allAccess(parts);
  const holder = parts.models.find((m) => m.options.principal !== undefined);
  const principal = holder?.options.principal === undefined ? undefined : principalJson(holder.id, holder.fields, holder.options.principal);
  const schedules = parts.schedules.map((s) => s.json);
  // The template files' texts are the build's to add (`template-files.ts`): empty here.
  const mails = [...(parts.mails ?? [])].map((m) => ({ ...m.json, html: "", css: "" })).sort((a, b) => (a.id < b.id ? -1 : 1));
  const reports = [...(parts.reports ?? [])].map((r) => ({ ...r.json, layout: "" })).sort((a, b) => (a.id < b.id ? -1 : 1));
  const mailboxes = [...(parts.mailboxes ?? [])].map((b) => b.json).sort((a, b) => (a.id < b.id ? -1 : 1));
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
    ...(mails.length > 0 ? { mails } : {}),
    ...(mailboxes.length > 0 ? { mailboxes } : {}),
    ...(reports.length > 0 ? { reports } : {}),
  };
}

function modelJson(model: Model): ModelJson {
  const { options } = model;
  const order = (options.order ?? []).map((t) => (t.desc === true ? { field: t.field, desc: true as const } : { field: t.field }));
  const capabilities = capabilitiesJson(options.capabilities ?? {});
  const constraints = (options.constraints ?? []).map((c) => c.json);
  const actions = (options.actions ?? []).map((a) => a.json);
  const follow = (model as { readonly follow?: string }).follow;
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
    ...(follow === undefined ? {} : { follow }),
    ...(options.person === true ? { person: true as const } : {}),
    ...(options.retention === undefined ? {} : { retention: retentionJson(options.retention) }),
  };
}

function capabilitiesJson(caps: Capabilities<Fields>): CapabilitiesJson {
  return {
    ...(caps.history === true ? { history: true as const } : {}),
    ...(caps.timeline === undefined || caps.timeline === false ? {} : { timeline: timelineJson(caps.timeline) }),
    ...(caps.search !== undefined && caps.search.length > 0 ? { search: [...caps.search] } : {}),
    ...(caps.embed !== undefined && caps.embed.length > 0 ? { embed: [...caps.embed] } : {}),
    ...(caps.files === true ? { files: true as const } : {}),
    ...(caps.analytics === true ? { analytics: true as const } : {}),
    ...(caps.immutableWhen !== undefined ? { immutable_when: declaredAst(caps.immutableWhen, "immutable_when") } : {}),
    ...(caps.brand === undefined ? {} : { brand: { logo: caps.brand.logo, color: caps.brand.color, accent: caps.brand.accent } }),
    ...(caps.currency === undefined ? {} : { currency: { code: caps.currency.code, decimals: caps.currency.decimals, ...(caps.currency.symbol === undefined ? {} : { symbol: caps.currency.symbol }) } }),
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
    ...(def.sensitive === true ? { sensitive: true as const } : {}),
    ...(def.lookup === true ? { lookup: true as const } : {}),
    ...(def.erase !== undefined ? { erase: def.erase } : {}),
    ...(def.ai === true ? { ai: true as const } : {}),
    ...(def.untrusted === true ? { untrusted: true as const } : {}),
    ...(def.subject !== undefined ? { subject: def.subject } : {}),
    ...(def.default !== undefined ? { default: def.default } : {}),
    ...(def.compute !== undefined ? { compute: def.compute } : {}),
    ...(def.defaultFunction !== undefined ? { default_function: def.defaultFunction } : {}),
    ...(def.sequence !== undefined ? { sequence: def.sequence } : {}),
  };
}

/** `closed_on` becomes `Closed on`. */
export function sentence(name: string): string {
  const words = name.replaceAll("_", " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** `capabilities.timeline` as the engine writes it: an object, `post` before `internal`. */
function timelineJson(timeline: true | { readonly post?: string; readonly internal?: string }): TimelineJson {
  if (timeline === true) return {};
  return { ...(timeline.post === undefined ? {} : { post: timeline.post }), ...(timeline.internal === undefined ? {} : { internal: timeline.internal }) };
}

/** The actions an `extend()` file adds to its target (`define.ts`); none for any other extension. */
function extensionActions(def: Extension): readonly ActionJson[] {
  return (def as { readonly actions?: readonly ActionJson[] }).actions ?? [];
}
