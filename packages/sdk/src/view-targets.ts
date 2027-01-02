// The target a view's element picks for its action (decisions 4.5 part 3): one the action declares, written
// plainly. The build judges the actions this module declares, on its own models and the ones it extends, in the
// views it writes; any other action, a patch's place in another module's view and the merge are `zn check`'s
// (ZN-E566). A bound target is refused wherever it is written, since nothing can see its value.
//
// Code: ZN-M223.

import { CODES, DefinitionError } from "./errors.ts";
import type { ActionJson, FieldTypeJson, ManifestJson, ViewElementJson, ViewNodeJson } from "./manifest.ts";
import { DEFAULT_TARGET, isTarget } from "./targets.ts";
import { hyphenate } from "./view-parse.ts";

/**
 * The components that run an action and may pick its target, each with the props that name the two. Mirrored
 * from zn-engine's components registry (`crates/zn-engine/src/view_components.rs`), which is the contract; a
 * zn-engine test reads this line and {@link SCOPE_COMPONENTS} and fails when they differ.
 */
export const TARGET_COMPONENTS: Readonly<Record<string, { readonly action: string; readonly target: string }>> = { "action-button": { action: "action", target: "target" } };

/** The components whose children read the target of the relation their prop names, when it is a `children` or `ref_many` field. */
export const SCOPE_COMPONENTS: Readonly<Record<string, string>> = { field: "name" };

/** What this module declares of one model: its actions' targets and its fields' types, by name. */
interface Declared {
  readonly actions: Map<string, readonly string[]>;
  readonly fields: Map<string, FieldTypeJson>;
}

/** Refuses (ZN-M223) a target `manifest`'s views pick that their action does not declare, and every bound one. */
export function requireDeclaredTargets(manifest: ManifestJson): void {
  const views = manifest.views ?? [];
  const patches = manifest.view_patches ?? [];
  if (views.length + patches.length === 0) return;
  const models = new Map<string, Declared>();
  const declare = (model: string, fields: readonly { readonly name: string; readonly type: FieldTypeJson }[], actions: readonly ActionJson[] = []): void => {
    let declared = models.get(model);
    if (declared === undefined) models.set(model, (declared = { actions: new Map(), fields: new Map() }));
    for (const f of fields) declared.fields.set(f.name, f.type);
    for (const a of actions) declared.actions.set(a.name, a.targets ?? [DEFAULT_TARGET]);
  };
  for (const m of manifest.models ?? []) declare(m.id, m.fields, m.actions);
  for (const e of manifest.extensions ?? []) declare(e.target, e.fields, e.actions);
  const file = (id: string): string => `views/${id.slice(manifest.module.name.length + 1)}.vue`;
  for (const v of views) walk(file(v.id), v.template ?? [], v.model, models);
  // What a patch adds sits where the merge puts it, so the model it reads is not known here.
  for (const p of patches) for (const op of p.ops) walk(file(p.id), [...(op.content ?? []), ...(op.with === undefined ? [] : [op.with])], undefined, models);
}

/** The elements of `nodes` and below, which read `model` (undefined when the build cannot tell). */
function walk(file: string, nodes: readonly ViewNodeJson[], model: string | undefined, models: ReadonlyMap<string, Declared>): void {
  for (const n of nodes) {
    if (!("tag" in n)) continue;
    const declared = model === undefined ? undefined : models.get(model);
    picked(file, n, declared);
    walk(file, n.children ?? [], scopeOf(n, model, declared), models);
  }
}

/** Checks the target `el` picks, when it is a component that may pick one. */
function picked(file: string, el: ViewElementJson, declared: Declared | undefined): void {
  const props = Object.hasOwn(TARGET_COMPONENTS, el.tag) ? TARGET_COMPONENTS[el.tag] : undefined;
  if (props === undefined) return;
  // `v-model:target` binds the prop too.
  const bound = el.directives?.find((d) => (d.name === "bind" || d.name === "model") && d.argument !== undefined && hyphenate(d.argument) === props.target);
  if (bound !== undefined) {
    throw new DefinitionError(`${file}:${bound.line}: <${el.tag}> binds its ${props.target}, which the build cannot see`, `write ${props.target}="..." as a static value, one of the action's targets`, CODES.viewTarget);
  }
  const target = staticProp(el, props.target);
  const action = staticProp(el, props.action);
  const targets = action === undefined ? undefined : declared?.actions.get(action);
  if (target === undefined || targets === undefined || targets.includes(target)) return;
  const why = isTarget(target) ? `the action ${String(action)} does not declare the target ${target}` : `${JSON.stringify(target)} is not a target`;
  throw new DefinitionError(`${file}:${el.line}: ${why}`, `use one the action declares: ${targets.join(", ")}${isTarget(target) ? `; or add ${JSON.stringify(target)} to its target list` : ""}`, CODES.viewTarget);
}

/** The model `el`'s children read: a scoping component's relation leads to its target; undefined when this module does not declare the field. */
function scopeOf(el: ViewElementJson, model: string | undefined, declared: Declared | undefined): string | undefined {
  const prop = Object.hasOwn(SCOPE_COMPONENTS, el.tag) ? SCOPE_COMPONENTS[el.tag] : undefined;
  if (prop === undefined) return model;
  const name = staticProp(el, prop);
  const type = name === undefined ? undefined : declared?.fields.get(name);
  if (type === undefined) return undefined;
  return type.kind === "children" || type.kind === "ref_many" ? type.target : model;
}

/** The static value of the prop `name`, in either of a prop's two forms. */
function staticProp(el: ViewElementJson, name: string): string | undefined {
  return Object.entries(el.attributes ?? {}).find(([key]) => hyphenate(key) === name)?.[1];
}
