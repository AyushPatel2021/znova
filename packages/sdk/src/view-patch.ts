// View patches (decisions 4.4 part 6): a `views/<name>.vue` whose root is `<patch view="<module>:<name>">`,
// written into the manifest's `view_patches`. The build checks what the file alone shows: the root and its one
// attribute, the op elements directly under it (`add`, `swap`, `remove`, `set`, `move`, `wrap`), each op's
// attributes, the target grammar, the place and index literals, the op count, the keys a `set` writes and
// unsets, and a wrap's one element; each op's content is a tree checked as a view's (`view-tree.ts`). Whether
// the view exists, the targets resolve and patches of different modules agree is `zn check`'s (the merge).
//
//   <patch view="sales:order_form">
//     <add target="customer" place="below"><field name="invoice" /></add>
//     <set target="quoted_on" readonly />
//   </patch>
//
// Codes: ZN-E535 the file, the ops and their attributes; ZN-E530 and ZN-E533 in the content as in a view.

import { CODES, DefinitionError, isViewName, SNAKE } from "./errors.ts";
import type { ViewAttribute, ViewElement, ViewNode } from "./view-parse.ts";
import { hyphenate } from "./view-parse.ts";
import type { ViewElementJson, ViewNodeJson, ViewOpJson, ViewPatchJson, ViewPlaceJson } from "./manifest.ts";
import { MAX_PATCH_OPS, MAX_TARGET_STEPS, MAX_VIEW_ATTRS } from "./view-limits.ts";
import { POLICY } from "./view-policy.ts";
import { bounded, grammar, keysOf, treeOf, type TreeScope } from "./view-tree.ts";

const PATCH_FIX = 'write the patch as <patch view="<module>:<view>"> holding only op elements: add, swap, remove, set, move and wrap';
const TARGET_FIX = 'write a target as an id, or steps separated by " > ", each an id or <tag>:<id>, e.g. target="main > customer"';
const PLACES: ReadonlySet<string> = new Set(["above", "below", "start", "end", "index"]);
/** An op's structural attributes, by op: what it takes beside the keys a `set` writes. */
const TAKES: Readonly<Record<string, readonly string[]>> = {
  add: ["target", "place", "index"],
  swap: ["target"],
  remove: ["target"],
  set: ["target", "unset"],
  move: ["target", "to", "place", "index"],
  wrap: ["target"],
};
/** A step's element: an id (a naming value, or a repeated one `name@2`), or a positional id (`group@2`, `action-button@1`). */
const STEP = /^(?:([a-z][a-z0-9]*(?:-[a-z0-9]+)*):)?((?:[a-z][a-z0-9_]*|[a-z][a-z0-9]*(?:-[a-z0-9]+)+)(?:@[1-9][0-9]*)?)$/;
/** An `index`: a decimal with no sign and no leading zero, of at most nine digits. */
const INDEX = /^(?:0|[1-9][0-9]{0,8})$/;
const SET_REFUSED: ReadonlySet<string> = new Set(POLICY.set_refused);
const ARGUMENT = grammar(POLICY.grammars.argument);
const EVENT = grammar(POLICY.grammars.event);

function refuse(why: string, fix: string): never {
  throw new DefinitionError(why, fix, CODES.viewPatch);
}

/**
 * The manifest entry of the patch file `file` (`views/<name>.vue` of module `module`) whose template root is
 * `root`, a `<patch>`: checked as the header says. `scope` holds the file's explicit ids.
 */
export function patchOf(scope: TreeScope, module: string, name: string, root: ViewElement): ViewPatchJson {
  const at = (line: number): string => `${scope.file}:${line}`;
  const [directive] = root.directives;
  if (directive !== undefined) refuse(`${at(directive.line)}: ${directive.raw} on <patch>, which takes view="..." only`, PATCH_FIX);
  let view: string | undefined;
  // Every value is bounded before any grammar reads it; an attribute's refusal names its element's line, the one
  // the manifest keeps.
  for (const a of root.attributes) {
    bounded(scope, root.line, `<patch>'s ${a.name}`, a.value ?? "");
    if (a.name !== "view") refuse(`${at(root.line)}: <patch> holds the attribute ${a.name}`, PATCH_FIX);
    view = a.value ?? "";
  }
  if (view === undefined) return refuse(`${at(root.line)}: <patch> names no view`, PATCH_FIX);
  const [owner, viewName, extra] = view.split(":");
  if (owner === undefined || viewName === undefined || extra !== undefined || !SNAKE.test(owner) || !isViewName(viewName)) {
    refuse(`${at(root.line)}: view ${JSON.stringify(view)} is not a view id`, 'write it as "<module>:<view>", e.g. view="sales:order_form"');
  }
  const ops: ViewOpJson[] = [];
  for (const child of root.children) {
    if (child.kind === "text" && child.blank) continue;
    if (child.kind !== "element") return refuse(`${at(child.line)}: text in <patch>, outside an op`, PATCH_FIX);
    if (!Object.hasOwn(TAKES, child.tag)) return refuse(`${at(child.line)}: <${child.tag}> in <patch>, which is not an op`, PATCH_FIX);
    if (ops.length === MAX_PATCH_OPS) refuse(`${at(child.line)}: the patch holds more than ${MAX_PATCH_OPS} ops`, `keep at most ${MAX_PATCH_OPS} ops in one patch: move some to a patch of another module, or write the view anew`);
    ops.push(opOf(scope, child));
  }
  if (ops.length === 0) refuse(`${at(root.line)}: the patch holds no op`, PATCH_FIX);
  return { id: `${module}:${name}`, view, line: root.line, ops };
}

/** One op element, checked and written. */
function opOf(scope: TreeScope, el: ViewElement): ViewOpJson {
  const at = (line: number): string => `${scope.file}:${line}`;
  const op = el.tag;
  const takes = TAKES[op] ?? [];
  const values = new Map<string, ViewAttribute>();
  const keys: ViewAttribute[] = [];
  for (const a of el.attributes) {
    if (takes.includes(a.name)) {
      // An op's own value (target, to, place, index, unset) is bounded before its grammar reads it.
      bounded(scope, el.line, `<${op}>'s ${a.name}`, a.value ?? "");
      values.set(a.name, a);
    } else if (op === "set") keys.push(a);
    else refuse(`${at(el.line)}: <${op}> holds the attribute ${a.name}`, `write only ${takes.join(", ")} on <${op}>`);
  }
  if (op !== "set" && el.directives.length > 0) {
    const [d] = el.directives;
    if (d !== undefined) refuse(`${at(d.line)}: ${d.raw} on <${op}>, which takes static attributes only`, `write only ${takes.join(", ")} on <${op}>`);
  }
  const text = (key: string): string | undefined => {
    const a = values.get(key);
    return a === undefined ? undefined : (a.value ?? "");
  };
  const target = targetOf(at(el.line), "target", text("target"));
  const content = el.children.filter((c) => !(c.kind === "text" && c.blank));
  const leaf = (): void => {
    const [first] = content;
    if (first !== undefined) refuse(`${at(first.line)}: <${op}> holds content`, `write <${op} ... /> with no content`);
  };
  const filled = (): ViewNodeJson[] => {
    if (content.length === 0) refuse(`${at(el.line)}: <${op}> holds no content`, op === "swap" ? "write the content that takes the element's place, or use <remove>" : "write the content to add inside it");
    return treeOf(scope, el.children, "unknown");
  };
  switch (op) {
    case "add": {
      const { place, index } = placeOf(at(el.line), text("place"), text("index"));
      return { op, target, place, ...(index === undefined ? {} : { index }), content: filled(), line: el.line };
    }
    case "swap":
      return { op, target, content: filled(), line: el.line };
    case "remove":
      leaf();
      return { op, target, line: el.line };
    case "move": {
      leaf();
      const to = targetOf(at(el.line), "to", text("to"));
      const { place, index } = placeOf(at(el.line), text("place"), text("index"));
      return { op, target, to, place, ...(index === undefined ? {} : { index }), line: el.line };
    }
    case "wrap":
      return { op, target, with: wrapperOf(scope, el, content), line: el.line };
    default: {
      leaf();
      return setOf(scope, el, target, keys, values.get("unset"));
    }
  }
}

/** A `target` or `to` value, checked against the target grammar: at most {@link MAX_TARGET_STEPS} steps. */
function targetOf(at: string, key: string, value: string | undefined): string {
  if (value === undefined) return refuse(`${at}: the op has no ${key}`, TARGET_FIX);
  const steps = value.split(" > ");
  if (steps.length > MAX_TARGET_STEPS) refuse(`${at}: ${key} ${JSON.stringify(value)} has ${steps.length} steps, more than ${MAX_TARGET_STEPS}`, "target the element by its id alone, or through fewer ancestors");
  for (const step of steps) if (!STEP.test(step)) refuse(`${at}: ${key} ${JSON.stringify(value)} is not a target`, TARGET_FIX);
  return value;
}

/** An op's `place` and `index`: a place of five, and an index exactly with `place="index"`. */
function placeOf(at: string, place: string | undefined, index: string | undefined): { readonly place: ViewPlaceJson; readonly index: number | undefined } {
  if (place === undefined || !PLACES.has(place)) return refuse(`${at}: place ${JSON.stringify(place ?? "")} is not above, below, start, end or index`, 'write place="above", "below", "start", "end", or "index" with index="<n>"');
  if (place !== "index") {
    if (index !== undefined) refuse(`${at}: index beside place="${place}"`, 'leave index out, or write place="index"');
    return { place: place as ViewPlaceJson, index: undefined };
  }
  if (index === undefined || !INDEX.test(index)) return refuse(`${at}: index ${JSON.stringify(index ?? "")} is not a whole number from 0`, 'write index="<n>", counted from 0, without a sign or a leading zero');
  return { place: "index", index: Number(index) };
}

/** A wrap's one element: an element with an explicit id and no children, checked as content. */
function wrapperOf(scope: TreeScope, el: ViewElement, content: readonly ViewNode[]): ViewElementJson {
  const fix = '<wrap target="..."> holds exactly one element with an id and no content, e.g. <group id="totals" />';
  const [only, second] = content;
  if (only === undefined || second !== undefined || only.kind !== "element") return refuse(`${scope.file}:${el.line}: <wrap> does not hold exactly one element`, fix);
  if (!only.attributes.some((a) => a.name === "id")) refuse(`${scope.file}:${only.line}: the wrapping <${only.tag}> has no id`, fix);
  if (only.children.some((c) => !(c.kind === "text" && c.blank))) refuse(`${scope.file}:${only.line}: the wrapping <${only.tag}> holds content`, fix);
  const [node] = treeOf(scope, [only], "unknown");
  return node as ViewElementJson;
}

/** A `set` op: its keys (static attributes and directives, each already in its normal form), checked as an element's, and its `unset`. */
function setOf(scope: TreeScope, el: ViewElement, target: string, keys: readonly ViewAttribute[], unset: ViewAttribute | undefined): ViewOpJson {
  const at = (line: number): string => `${scope.file}:${line}`;
  // A set's keys are what the manifest holds: its attributes, directives and unset keys, the target apart; `zn check`
  // counts the same, so a set the build takes at the edge passes the check at it.
  const count = keys.length + el.directives.length + (unset === undefined ? 0 : (unset.value ?? "").split(",").length);
  if (count > MAX_VIEW_ATTRS) refuse(`${at(el.line)}: the set writes ${count} keys, more than ${MAX_VIEW_ATTRS}`, "split the keys between a set and a swap of the element");
  const written = new Set<string>();
  const normal = (line: number, raw: string, key: string, want: string): void => {
    if (key !== want) refuse(`${at(line)}: the set key ${raw} is not in its normal form`, `write it as ${want}`);
  };
  for (const a of keys) {
    if (SET_REFUSED.has(a.name)) refuse(`${at(el.line)}: a set writes ${a.name}`, a.name === "id" ? "swap the element to give it another id" : "write that in a swap");
    normal(el.line, a.name, a.name, hyphenate(a.name));
    written.add(a.name);
  }
  for (const d of el.directives) {
    if (SET_REFUSED.has(d.name) || (d.name === "bind" && d.argument !== undefined && SET_REFUSED.has(d.argument))) refuse(`${at(d.line)}: a set writes ${d.raw}`, "write that in a swap");
    if ((d.name === "bind" || d.name === "on") && d.argument !== undefined) normal(d.line, d.raw, d.argument, hyphenate(d.argument));
    written.add(d.name === "bind" ? (d.argument ?? "") : d.name === "on" ? `@${d.argument ?? ""}` : d.name);
  }
  const { attributes, directives } = keysOf(scope, "set", "set", el.line, keys, el.directives);
  const dropped = unset === undefined ? undefined : unsetOf(at(el.line), unset.value ?? "", written);
  if (attributes === undefined && directives === undefined && dropped === undefined) refuse(`${at(el.line)}: the set writes nothing`, 'write the keys to set, or unset="<key>, ..."');
  return {
    op: "set",
    target,
    ...(attributes === undefined ? {} : { attributes }),
    ...(directives === undefined ? {} : { directives }),
    ...(dropped === undefined ? {} : { unset: dropped }),
    line: el.line,
  };
}

/** The keys of `unset`, separated by `,` with spaces around: each a name or `@event` in its normal form, once, and not one the set writes. */
function unsetOf(at: string, value: string, written: ReadonlySet<string>): readonly string[] {
  const fix = 'write unset="<key>, ...", each key a name in kebab-case or @<event>, e.g. unset="widget, @click"';
  if (value.trim() === "") return refuse(`${at}: unset is empty`, fix);
  const out: string[] = [];
  const seen = new Set<string>();
  for (const piece of value.split(",")) {
    const key = piece.trim();
    const event = key.startsWith("@");
    const name = event ? key.slice(1) : key;
    if (!(event ? EVENT : ARGUMENT).test(name) || hyphenate(name) !== name) refuse(`${at}: unset holds ${JSON.stringify(key)}, which is not a key in its normal form`, fix);
    if (SET_REFUSED.has(name)) refuse(`${at}: unset holds ${key}`, "swap the element instead");
    if (seen.has(key)) refuse(`${at}: unset holds ${key} twice`, "write each key once");
    if (written.has(key)) refuse(`${at}: the set writes ${key} and unsets it`, "write the key, or unset it");
    seen.add(key);
    out.push(key);
  }
  return out;
}
