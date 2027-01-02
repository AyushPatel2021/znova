// Views (decisions 4.2 part 11, 4.4): `views/<name>.vue`, one view or one view patch each, read by the build's
// parent from the real module folder, never by definition code. The build writes each view's root declaration
// into the manifest (its id, kind, model, label, default grouping and kind keys) with its template tree
// (`view-tree.ts`), and each patch (a root `<patch view="...">`) into `view_patches` (`view-patch.ts`). What
// needs the installation (whether a kind exists and takes a key, components, a field's kind and visibility,
// the merge of patches) is `zn check`'s.
//
//   views/<name>.vue    <template> holding one root, at most one <script setup lang="ts">, one <style scoped>;
//                       a patch holds the <template> alone
//   views/<name>.ts     optional, the view's large script (rule 3); never beside a patch
//   views/<name>.css    optional, the view's large style (rule 3); never beside a patch
//
// Codes: ZN-E519 the folder, the file, the blocks, the root, the tree's bounds and the forms rule 3 refuses;
// ZN-E530 and ZN-E533 the template's policy and ids; ZN-E535 a patch file; ZN-E518 the default grouping;
// ZN-E517 a malformed kind key; ZN-E119 a blank label; ZN-M225 an attribute that is no option of the root's kind,
// ZN-M226 an option's value, ZN-M227 (a warning) a retired option (part 12, `view-options.ts`); ZN-M223 the
// target an element picks for an action of this module (4.5 part 3, `view-targets.ts`).

import { lstatSync, readdirSync, type Stats } from "node:fs";
import { join } from "node:path";
import process from "node:process";

import { disabledNames } from "./disabled.ts";
import { BLANK, type BuildWarning, CODES, type Code, DefinitionError, isViewName, MODEL_ID, SNAKE } from "./errors.ts";
import type { GroupTermJson, ManifestJson, OptionScalar, OptionValueJson, ViewJson, ViewPatchJson } from "./manifest.ts";
import { boundedText } from "./template-files.ts";
import { MAX_GROUP_DEFAULT_TERMS, MAX_VIEW_ATTRS, MAX_VIEW_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES, MAX_VIEW_OPTION_TEXT, MAX_VIEW_PAGE, MAX_VIEW_PATCHES, MAX_VIEWS } from "./view-limits.ts";
import { accepts, own, VIEW_OPTIONS, type ViewOption, type ViewOptions } from "./view-options.ts";
import { type ViewAttribute, type ViewElement, type ViewNode, parseView, type ViewParseCaps, ViewParseError } from "./view-parse.ts";
import { patchOf } from "./view-patch.ts";
import { requireDeclaredTargets } from "./view-targets.ts";
import { bounded, treeOf, type TreeScope } from "./view-tree.ts";
import { type Env, VIEW_HEAP_MB, VIEW_MS, wholeSetting } from "./settings.ts";

const FOLDER_FIX = "keep only <name>.vue files in views/, each with an optional <name>.ts and <name>.css beside it, named in snake_case";
const BLOCKS_FIX = 'write one <template> holding the root, at most one <script setup lang="ts"> and at most one <style scoped>, and nothing else';
const ROOT_FIX = 'write the root as <kind-view model="<module>:<entity>">, e.g. <list-view model="sales:order">, or <module-name-view> for a kind a module declares';
const GROUP_FIX = 'write group-by as field names of the view\'s model separated by ",", e.g. group-by="state, salesperson"';
const SIZE_FIX = `write a whole number from 1 to ${MAX_VIEW_PAGE}, without a sign or a leading zero`;
/** `<kind>-view`: a framework kind. */
const FRAMEWORK_ROOT = /^([a-z][a-z0-9]*)-view$/;
/** `<module>-<name>-view`: a kind a module declares; module names hold no `-`, so the first `-` splits. */
const MODULE_ROOT = /^([a-z][a-z0-9_]*)-([a-z][a-z0-9_]*)-view$/;
/** A field name of the view's model: `snake_case` (4 "Names", the manifest schema's `snake`), never a path. */
const FIELD = SNAKE;
/** A group term as written: `field` or `field:bucket`, the field `snake_case`. */
const TERM = /^([a-z][a-z0-9]*(?:_[a-z0-9]+)*)(?::(day|week|month|quarter|year))?$/;
type Bucket = NonNullable<Exclude<GroupTermJson, string>["bucket"]>;
/** A size: a decimal integer with no sign and no leading zero; its range is checked after. */
const SIZE = /^[1-9][0-9]{0,4}$/;
/** An option's whole number: written as a size is, and 0; at most 15 digits, so it is read exactly. Its range is checked after. */
const WHOLE = /^(?:0|[1-9][0-9]{0,14})$/;
/** What a value per device class holds and one plain value never does. */
const BY_CLASS = /[,:]/;
/** The keys that set an element's markup, lowercased and without `-`: refused as a plain attribute and as a binding. */
const MARKUP_KEYS: ReadonlySet<string> = new Set(["innerhtml", "outerhtml"]);
/** The kind keys that are sizes, as written on the root and as the manifest names them. */
const SIZES: Readonly<Record<string, "page" | "columns" | "lanes" | "lane_page" | "rows">> = { page: "page", columns: "columns", lanes: "lanes", "lane-page": "lane_page", rows: "rows" };
/** The attributes a root of any kind may hold, each at most once; any other is an option of its kind. */
export const ROOT_KEYS: ReadonlySet<string> = new Set(["model", "name", "label", "group-by", ...Object.keys(SIZES), "start", "end"]);

function refuse(why: string, fix: string, code: Code): never {
  throw new DefinitionError(why, fix, code);
}

/**
 * The names of the `.vue` files of the module folder `dir`'s `views/`, sorted: [] when there is no
 * `views/`. Checked on the real folder: `views` is a folder, not a link; it holds only regular files, each a
 * `<name>.vue` or the `<name>.ts` or `<name>.css` of one beside it, every name a view's file name
 * (`isViewName`); at most {@link MAX_VIEWS} views and {@link MAX_VIEW_PATCHES} patches, so at most their sum
 * of `.vue` files before any is read (each kind is counted once the files are read, {@link withViews}).
 * Only a missing `views` (ENOENT) is no views: a folder that cannot be read (a parent that is a file, no
 * permission) is refused, never read as empty. Anything else is ZN-E519.
 */
export function viewFolder(dir: string): string[] {
  const root = join(dir, "views");
  let stat: Stats;
  try {
    stat = lstatSync(root);
  } catch (error) {
    if (errorCode(error) === "ENOENT") return [];
    unreadable("views", error);
  }
  if (!stat.isDirectory()) refuse("views is not a folder", FOLDER_FIX, CODES.view);
  let listed: string[];
  try {
    listed = readdirSync(root);
  } catch (error) {
    unreadable("views", error);
  }
  const files = listed.sort();
  const views = files.filter((f) => f.endsWith(".vue")).map((f) => f.slice(0, -".vue".length));
  if (views.length > MAX_VIEWS + MAX_VIEW_PATCHES) {
    refuse(
      `views/ holds ${views.length} .vue files, more than ${MAX_VIEWS + MAX_VIEW_PATCHES} (${MAX_VIEWS} views and ${MAX_VIEW_PATCHES} patches)`,
      `keep at most ${MAX_VIEWS} views and ${MAX_VIEW_PATCHES} patches in one module: move some to a module of their own`,
      CODES.view,
    );
  }
  const names = new Set(views);
  for (const file of files) {
    // A folder that can be listed but not searched (read without execute permission) lists its names, then
    // refuses each lstat.
    let entry: Stats;
    try {
      entry = lstatSync(join(root, file));
    } catch (error) {
      unreadable(`views/${file}`, error);
    }
    if (!entry.isFile()) refuse(`views/${file} is not a regular file`, FOLDER_FIX, CODES.view);
    const dot = file.lastIndexOf(".");
    const name = dot < 0 ? "" : file.slice(0, dot);
    const extension = dot < 0 ? "" : file.slice(dot);
    if (![".vue", ".ts", ".css"].includes(extension) || !isViewName(name)) {
      refuse(`views/${file} is not a <name>.vue, <name>.ts or <name>.css file with a snake_case name of at most 63 bytes`, FOLDER_FIX, CODES.view);
    }
    if (!names.has(name)) refuse(`views/${file} has no views/${name}.vue beside it`, FOLDER_FIX, CODES.view);
  }
  return views;
}

/**
 * The manifest entry of the view `views/<name>.vue` of module `module` in the folder `dir`: read, parsed within
 * `caps` (default {@link viewCaps}) and checked (codes in the header). A patch file is refused here: read it
 * with {@link viewFileOf}.
 */
export function viewOf(dir: string, module: string, name: string, caps: ViewParseCaps = viewCaps()): ViewJson {
  const read = viewFileOf(dir, module, name, caps);
  if ("ops" in read) throw new Error(`views/${name}.vue is a view patch, not a view`);
  return read;
}

/**
 * The terms of a root's `group-by` (decisions 4.2 part 11.2): `terms`, then optionally `|` and the
 * columns' terms; a term is `field` or `field:bucket`; spaces only around `,` and `|` and at the ends. A
 * plain term is its field name, any other the object form, so each term has one form. ZN-E518 for a
 * malformed value, more than {@link MAX_GROUP_DEFAULT_TERMS} terms or one twice, and, until the group route
 * takes them, a bucket (VK2, #601) or a `|` (VK6, #605). `at` names the file and line in a message.
 */
export function groupBy(value: string, at: string): GroupTermJson[] {
  const bad = (why: string, fix: string = GROUP_FIX): never => refuse(`${at}: group-by ${why}`, fix, CODES.viewGroup);
  if (value.trim() === "") return bad("is empty", "leave group-by out for no default grouping");
  const axes = value.split("|");
  if (axes.length > 2) return bad("holds more than one |", 'write at most one "|", between the rows\' terms and the columns\' terms');
  const terms: { readonly field: string; readonly bucket: string | undefined; readonly columns: boolean; readonly text: string }[] = [];
  for (const [i, part] of axes.entries()) {
    const columns = i === 1;
    if (part.trim() === "") {
      if (columns) return bad('has no term after "|"', 'write the columns\' terms after "|", or leave the "|" out');
      continue;
    }
    for (const piece of part.split(",")) {
      const text = piece.trim();
      if (text === "") return bad("has an empty term");
      const match = TERM.exec(text);
      if (match === null || match[1] === undefined) {
        return bad(text.includes(".") ? `term "${text}" is a path; a term names a field of the view's model` : `term "${text}" is not a field name, or a field name and a bucket after ":" with no space`);
      }
      terms.push({ field: match[1], bucket: match[2], columns, text });
    }
  }
  if (terms.length > MAX_GROUP_DEFAULT_TERMS) return bad(`holds ${terms.length} terms, more than ${MAX_GROUP_DEFAULT_TERMS}`, `keep at most ${MAX_GROUP_DEFAULT_TERMS} terms in a default grouping`);
  const seen = new Set<string>();
  for (const t of terms) {
    const key = `${t.field}:${t.bucket ?? ""}`;
    if (seen.has(key)) return bad(`holds "${t.text}" twice`, "write each term once");
    seen.add(key);
  }
  const bucketed = terms.find((t) => t.bucket !== undefined);
  if (bucketed !== undefined) return bad(`term "${bucketed.text}" has a bucket, which the group route does not take yet: lifted by VK2 (#601)`, "group by the field itself until then");
  if (axes.length === 2) return bad('splits rows from columns with "|", which the group route does not take yet: lifted by VK6 (#605)', 'leave the "|" out until then');
  return terms.map((t): GroupTermJson => (t.bucket === undefined && !t.columns ? t.field : { field: t.field, ...(t.bucket === undefined ? {} : { bucket: t.bucket as Bucket }), ...(t.columns ? { axis: "columns" as const } : {}) }));
}

/**
 * `manifest` with `views` and `view_patches`: one entry per `views/<name>.vue` of the real folder `dir` that
 * `module.disabled` leaves on, a view or a patch by its root, each list sorted by id, after `patches` and before
 * `logic`, and no key at all for an empty list, so a module without views writes a byte-identical manifest. Whatever the sandbox put in its place is dropped.
 * Each file is parsed within `caps` (default {@link viewCaps}). A view that sets an option `table` has retired adds
 * a warning to `warnings` (ZN-M227).
 */
export function withViews(dir: string, manifest: ManifestJson, caps: ViewParseCaps = viewCaps(), warnings: BuildWarning[] = [], table: ViewOptions = VIEW_OPTIONS): ManifestJson {
  const module = manifest.module.name;
  const off = disabledNames(manifest.module.disabled ?? [], "views");
  const views: ViewJson[] = [];
  const patches: ViewPatchJson[] = [];
  // A kind is refused as soon as it passes its bound, so no file after the first one too many is parsed.
  for (const name of viewFolder(dir).filter((n) => !off.has(n))) {
    const read = viewFileOf(dir, module, name, caps, warnings, table);
    if ("ops" in read) {
      patches.push(read);
      if (patches.length > MAX_VIEW_PATCHES) refuse(`views/ holds ${patches.length} view patches, more than ${MAX_VIEW_PATCHES}`, `keep at most ${MAX_VIEW_PATCHES} view patches in one module: move some to a module of their own`, CODES.viewPatch);
    } else {
      views.push(read);
      if (views.length > MAX_VIEWS) refuse(`views/ holds ${views.length} views, more than ${MAX_VIEWS}`, `keep at most ${MAX_VIEWS} views in one module: move some to a module of their own`, CODES.view);
    }
  }
  const byView = new Map<string, string>();
  for (const p of patches) {
    const other = byView.get(p.view);
    if (other !== undefined) refuse(`views/${p.id.slice(module.length + 1)}.vue:${p.line}: a second patch of ${p.view}, beside views/${other}.vue`, "write every op of one view in one patch file", CODES.viewPatch);
    byView.set(p.view, p.id.slice(module.length + 1));
  }
  const byId = (a: { readonly id: string }, b: { readonly id: string }): number => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
  views.sort(byId);
  patches.sort(byId);
  const { views: _views, view_patches: _patches, logic, ...rest } = manifest;
  const out: ManifestJson = { ...rest, ...(views.length > 0 ? { views } : {}), ...(patches.length > 0 ? { view_patches: patches } : {}), ...(logic === undefined ? {} : { logic }) };
  requireDeclaredTargets(out);
  return out;
}

/**
 * The manifest entry of `views/<name>.vue` of module `module` in the folder `dir`, a view or a view patch by its
 * root: read, parsed within `caps` (default {@link viewCaps}) and checked (codes in the header); a retired option of
 * `table` adds a warning to `warnings`.
 */
export function viewFileOf(dir: string, module: string, name: string, caps: ViewParseCaps = viewCaps(), warnings: BuildWarning[] = [], table: ViewOptions = VIEW_OPTIONS): ViewJson | ViewPatchJson {
  const file = `views/${name}.vue`;
  const text = boundedText(dir, file, MAX_VIEW_BYTES, CODES.view, "split it: move the large script and style into the view's .ts and .css files");
  let nodes: readonly ViewNode[];
  try {
    nodes = parseView(text, { nodes: MAX_VIEW_NODES, depth: MAX_VIEW_DEPTH }, caps);
  } catch (error) {
    if (!(error instanceof ViewParseError)) throw error;
    const fix =
      error.why === "syntax"
        ? "write the file as a Vue single file component"
        : error.why === "time"
          ? `simplify the view, or raise ${VIEW_MS.name} or ${VIEW_HEAP_MB.name}`
          : "split the view, or move repeated markup into a component";
    // A patch's per-file bounds are the patch's code (decisions 4.4 part 2); the parse tells which root it stopped in.
    const code = error.why !== "syntax" && error.why !== "time" && error.root === "patch" ? CODES.viewPatch : CODES.view;
    return refuse(`${file}:${error.line}: ${error.message}`, fix, code);
  }
  const root = rootOf(file, nodes);
  refuseForms(file, root);
  if (root.tag === "patch") {
    for (const beside of [".ts", ".css"]) {
      if (exists(join(dir, "views", `${name}${beside}`), `views/${name}${beside}`)) refuse(`views/${name}${beside} is beside a view patch`, "a patch brings no script or style: remove the file", CODES.viewPatch);
    }
    return patchOf({ file, bounds: CODES.viewPatch, ids: new Map() }, module, name, root);
  }
  const scope: TreeScope = { file, bounds: CODES.view, ids: new Map() };
  const view = declaration(scope, module, name, root, warnings, table);
  const template = treeOf(scope, root.children, "component");
  return template.length === 0 ? view : { ...view, template };
}

/**
 * The root of a parsed file: its blocks checked, and the one element of its template. A file whose template's
 * first element is `<patch>` is a patch: its blocks are refused with ZN-E535, and it holds no script or style.
 */
function rootOf(file: string, nodes: readonly ViewNode[]): ViewElement {
  const at = (line: number): string => `${file}:${line}`;
  const block = nodes.find((n): n is ViewElement => n.kind === "element" && n.tag === "template");
  const patch = block?.children.find((c) => !(c.kind === "text" && c.blank));
  const isPatch = patch?.kind === "element" && patch.tag === "patch";
  const code = isPatch ? CODES.viewPatch : CODES.view;
  const blocks = isPatch ? '<template> holding the <patch>, and nothing else: a patch brings no script or style' : BLOCKS_FIX;
  let template: ViewElement | undefined;
  let script = false;
  let style = false;
  for (const node of nodes) {
    if (node.kind === "text" && node.blank) continue;
    if (node.kind !== "element") refuse(`${at(node.line)}: text outside a block`, blocks, code);
    const attributes = node.attributes.map((a) => (a.value === undefined ? a.name : `${a.name}=${a.value}`)).sort();
    const exactly = (want: readonly string[]): boolean => node.directives.length === 0 && JSON.stringify(attributes) === JSON.stringify(want);
    if (node.tag === "template") {
      if (template !== undefined) refuse(`${at(node.line)}: a second <template>`, blocks, code);
      if (!exactly([])) refuse(`${at(node.line)}: the <template> holds an attribute`, "write <template> with no attribute: no lang, no src", code);
      template = node;
    } else if (isPatch && (node.tag === "script" || node.tag === "style")) {
      refuse(`${at(node.line)}: a <${node.tag}> in a view patch`, blocks, code);
    } else if (node.tag === "script") {
      if (script) refuse(`${at(node.line)}: a second <script>`, blocks, code);
      if (!exactly(["lang=ts", "setup"])) refuse(`${at(node.line)}: the <script> is not <script setup lang="ts">`, blocks, code);
      script = true;
    } else if (node.tag === "style") {
      if (style) refuse(`${at(node.line)}: a second <style>`, blocks, code);
      if (!exactly(["scoped"])) refuse(`${at(node.line)}: the <style> is not <style scoped>`, blocks, code);
      style = true;
    } else {
      refuse(`${at(node.line)}: a <${node.tag}> block`, blocks, code);
    }
  }
  if (template === undefined) return refuse(`${file}: no <template>`, blocks, code);
  const roots = template.children.filter((c) => !(c.kind === "text" && c.blank));
  const [root] = roots;
  if (roots.length !== 1 || root?.kind !== "element") {
    return refuse(`${at(template.line)}: the <template> holds ${roots.length === 0 ? "nothing" : "more than the root element"}`, "write exactly one root element in the <template>", code);
  }
  return root;
}

/**
 * Refuses, with ZN-E519 and the line, what `tools/guard.sh` refuses in the repository's own `.vue` files, the
 * bindings that could set an `on` key, `innerHTML` or `outerHTML` at run time, a plain attribute named with a
 * binding's prefix (`^`, `.`, `:`, `@`, `#`, `v-`), which the runtime may still read as a binding, a plain
 * `innerHTML` or `outerHTML` attribute (any case, with any `-`), and `v-pre`, which the guard refuses in module
 * views (decisions 4.2 part 11.1).
 */
function refuseForms(file: string, element: ViewElement): void {
  const no = (line: number, what: string, fix: string): never => refuse(`${file}:${line}: ${what}, which rule 3 refuses`, fix, CODES.view);
  const listener = "listen with @ or v-on, e.g. @click";
  for (const a of element.attributes) {
    // A plain attribute with a binding's prefix (one Vue read as text, as under v-pre) is never written as text.
    if (/^([\^.:@#]|v-)/i.test(a.name)) return no(a.line, `the plain attribute ${a.name}, named with a binding's prefix`, "write plain attributes without a prefix, and bindings and listeners outside v-pre");
    if (a.name.toLowerCase() === "style") return no(a.line, "a style attribute", "style through the view's <style scoped> or .css file, with tokens");
    if (/^on[a-z]/i.test(a.name)) return no(a.line, `an ${a.name} attribute`, listener);
    if (MARKUP_KEYS.has(a.name.toLowerCase().replaceAll("-", ""))) return no(a.line, `the plain attribute ${a.name}, an innerHTML or outerHTML attribute`, "show the value with a field or a component");
  }
  for (const d of element.directives) {
    if (d.name === "html") return no(d.line, "v-html", "show the value with a field or a component");
    if (d.name === "pre") return no(d.line, d.raw, "write the markup without v-pre: show literal text through a field or a component");
    if (d.name !== "bind") continue;
    if (d.argument === undefined) return no(d.line, `${d.raw} with no argument`, "bind each attribute by name, e.g. :label");
    if (d.dynamic) return no(d.line, `${d.raw}, a binding with a dynamic argument`, "bind each attribute by name, e.g. :label");
    if (MARKUP_KEYS.has(d.argument.toLowerCase().replaceAll("-", ""))) return no(d.line, `${d.raw}, an innerHTML or outerHTML binding`, "show the value with a field or a component");
    if (/^on[a-z]/i.test(d.argument)) return no(d.line, `${d.raw}, a binding of an on key`, listener);
  }
  for (const child of element.children) if (child.kind === "element") refuseForms(file, child);
}

/** The manifest entry the root declares: its tag the kind, its static attributes the keys and the kind's options. */
function declaration(scope: TreeScope, module: string, name: string, root: ViewElement, warnings: BuildWarning[], table: ViewOptions): ViewJson {
  const at = (line: number): string => `${scope.file}:${line}`;
  const framework = FRAMEWORK_ROOT.exec(root.tag);
  const declared = framework === null ? MODULE_ROOT.exec(root.tag) : null;
  const kind = framework?.[1] ?? (declared === null ? undefined : `${declared[1]}:${declared[2]}`);
  if (kind === undefined) refuse(`${at(root.line)}: the root <${root.tag}> is not a view`, ROOT_FIX, CODES.view);
  const [directive] = root.directives;
  if (directive !== undefined) refuse(`${at(directive.line)}: ${directive.raw} on the root, which takes static attributes only`, 'write each root attribute as name="value"', CODES.view);
  if (root.attributes.length > MAX_VIEW_ATTRS) refuse(`${at(root.line)}: <${cut(root.tag)}> holds ${root.attributes.length} attributes, more than ${MAX_VIEW_ATTRS}`, "write only the root's own attributes and its kind's options", CODES.view);
  const values = new Map<string, { readonly value: string | undefined; readonly line: number }>();
  const options = new Map<string, OptionValueJson>();
  for (const a of root.attributes) {
    bounded(scope, a.line, `the attribute ${cut(a.name)}'s value`, a.value ?? "");
    const option = a.name.replaceAll("-", "_");
    if (values.has(a.name) || options.has(option)) refuse(`${at(a.line)}: the root holds ${cut(a.name)} twice`, "write each attribute once", CODES.view);
    // Until the top-level sizes go (part 12, PR 4), a size with one plain value is the root's own key and only one
    // with a value per device class is the kind's option.
    if (ROOT_KEYS.has(a.name) && !(Object.hasOwn(SIZES, a.name) && BY_CLASS.test(a.value ?? ""))) values.set(a.name, { value: a.value, line: a.line });
    else options.set(option, optionOf(scope.file, kind, a, warnings, table));
  }
  const model = values.get("model");
  if (model === undefined) refuse(`${at(root.line)}: the root has no model`, ROOT_FIX, CODES.view);
  if (model.value === undefined || !MODEL_ID.test(model.value)) refuse(`${at(model.line)}: model ${JSON.stringify(model.value ?? "")} is not a model id`, 'write it as "<module>:<entity>", e.g. "sales:order"', CODES.view);
  const written = values.get("name");
  if (written !== undefined && written.value !== name) {
    refuse(`${at(written.line)}: name ${JSON.stringify(written.value ?? "")} is not the file's name, ${name}`, `write name="${name}", or leave it out: a view's name is its file's`, CODES.view);
  }
  const label = values.get("label");
  if (label !== undefined && (label.value === undefined || BLANK.test(label.value))) refuse(`${at(label.line)}: label is blank`, "write a short label, or leave it out", CODES.blank);
  const group = values.get("group-by");
  const sizes: Partial<Record<"page" | "columns" | "lanes" | "lane_page" | "rows", number>> = {};
  for (const [key, json] of Object.entries(SIZES)) {
    const size = values.get(key);
    if (size === undefined) continue;
    const value = size.value ?? "";
    if (!SIZE.test(value) || Number(value) > MAX_VIEW_PAGE) refuse(`${at(size.line)}: ${key} ${JSON.stringify(value)} is not a size from 1 to ${MAX_VIEW_PAGE}`, SIZE_FIX, CODES.viewKey);
    sizes[json] = Number(value);
  }
  const field = (key: "start" | "end"): string | undefined => {
    const written = values.get(key);
    if (written === undefined) return undefined;
    if (written.value === undefined || !FIELD.test(written.value)) refuse(`${at(written.line)}: ${key} ${JSON.stringify(written.value ?? "")} is not a field name`, `name a date or datetime field of the view's model, e.g. ${key}="quoted_on"`, CODES.viewKey);
    return written.value;
  };
  const start = field("start");
  const end = field("end");
  return {
    id: `${module}:${name}`,
    kind,
    model: model.value,
    ...(label?.value === undefined ? {} : { label: label.value }),
    ...(group === undefined ? {} : { group_by: groupBy(group.value ?? "", at(group.line)) }),
    ...(sizes.page === undefined ? {} : { page: sizes.page }),
    ...(sizes.columns === undefined ? {} : { columns: sizes.columns }),
    ...(sizes.lanes === undefined ? {} : { lanes: sizes.lanes }),
    ...(sizes.lane_page === undefined ? {} : { lane_page: sizes.lane_page }),
    ...(sizes.rows === undefined ? {} : { rows: sizes.rows }),
    ...(start === undefined ? {} : { start }),
    ...(end === undefined ? {} : { end }),
    ...(options.size === 0 ? {} : { options: sorted(options) }),
  };
}

/** The caps of the parse of each view file: `ZN_BUILD_VIEW_MS` and `ZN_BUILD_VIEW_HEAP_MB` of `env`, or their defaults; ZN-M122 out of range. */
export function viewCaps(env: Env = process.env): ViewParseCaps {
  return { ms: wholeSetting(VIEW_MS, undefined, env), heapMb: wholeSetting(VIEW_HEAP_MB, undefined, env) };
}

/**
 * Whether anything is at `path` (not followed if it is a link): only ENOENT is nothing there; any other error
 * is refused as `what` cannot be read (ZN-E519), like the folder itself. No test reaches that refusal: the one
 * caller looks beside a view file it has just read from the same folder, whose names are checked, so the folder
 * is searchable and the name is short; only a change of permissions between the two calls would.
 */
function exists(path: string, what: string): boolean {
  try {
    lstatSync(path);
    return true;
  } catch (error) {
    if (errorCode(error) === "ENOENT") return false;
    return unreadable(what, error);
  }
}

// ── A view folder that cannot be read | #828 ──

/** The `code` of a file system error, or "" for anything else. */
function errorCode(error: unknown): string {
  const code: unknown = typeof error === "object" && error !== null ? Reflect.get(error, "code") : undefined;
  return typeof code === "string" ? code : "";
}

/** Refuse a views path the file system would not read (ZN-E519), with the error's code, never its absolute path. */
function unreadable(what: string, error: unknown): never {
  refuse(`${what} cannot be read (${errorCode(error) || "an unknown error"})`, "make the module's views/ folder readable, or remove it if the module has no views", CODES.view);
}

// ── The options of the root's kind | decisions 4.2 part 12 ──

/**
 * The value the attribute `a` of a `kind` root gives an option (`sticky-columns` is `sticky_columns`): one value for
 * every device, or a value per device class with the general one under `all`. ZN-M225 when `table` has no such option
 * for the kind, whose name is read in its exact written form only; ZN-M226 for a value that does not parse or that the
 * option does not take; a retired option is taken, with ZN-M227 added to `warnings`.
 */
function optionOf(file: string, kind: string, a: ViewAttribute, warnings: BuildWarning[], table: ViewOptions): OptionValueJson {
  const of = own(table.kinds, kind) ?? {};
  const option = a.name.includes("_") ? undefined : own(of, a.name.replaceAll("-", "_"));
  if (option === undefined) {
    const names = Object.entries(of).filter(([, o]) => o.retired === undefined).map(([name]) => name.replaceAll("_", "-"));
    const use = names.length === 0 ? `remove it: a ${cut(kind)} view has no options` : `remove it, or use one of: ${names.join(", ")}`;
    // A size gets here only with a value per device class, so it is no unknown name and no way out of the refusal.
    const size = Object.hasOwn(SIZES, a.name);
    const root = [...ROOT_KEYS].filter((key) => !size || !Object.hasOwn(SIZES, key));
    return refuse(`${file}:${a.line}: a ${cut(kind)} view ${size ? "takes no" : "has no option"} ${cut(a.name)}`, `${use} (beside the root's own ${root.join(", ")})`, CODES.viewAttribute);
  }
  const value = optionValue(`${file}:${a.line}: ${a.name}`, option, a.value, table);
  if (option.retired !== undefined) {
    const by = option.retired.replaceAll("_", "-");
    warnings.push({ code: CODES.viewOptionRetired, file, line: a.line, message: `${a.name} is retired: ${by} replaces it, so set ${by} instead` });
  }
  return value;
}

/**
 * An option's written value: entries separated by `,`, each a general value or `class: value`, the general one at most
 * once and each class once, with spaces only around `,` and `:`. ZN-M226 for anything else; `at` names the file, the
 * line and the attribute in a message.
 */
function optionValue(at: string, option: ViewOption, value: string | undefined, table: ViewOptions): OptionValueJson {
  const takes = describe(option);
  const bad = (why: string, fix: string): never => refuse(`${at} ${why}`, fix, CODES.viewOption);
  if (value === undefined) return bad("has no value", `write ${takes}`);
  if (value.trim() === "") return bad("is empty", `write ${takes}, or leave the attribute out for the default`);
  if (value !== value.trim()) return bad("starts or ends with a space", 'write spaces only around "," and ":"');
  const classes = table.devices.map((d) => d.name);
  const scalar = (text: string, name?: string): OptionScalar => {
    const read = scalarOf(option, text);
    return accepts(option, read) ? read : bad(`${quoted(text)}${name === undefined ? "" : ` for ${name}`} is not ${takes}`, `write ${takes}`);
  };
  let general: OptionScalar | undefined;
  const byClass = new Map<string, OptionScalar>();
  for (const piece of value.split(",")) {
    const entry = piece.trim();
    if (entry === "") return bad("has an empty entry", 'write a value, or <class>: <value>, between the ","');
    const [first = "", second, ...more] = entry.split(":").map((part) => part.trim());
    if (second === undefined) {
      if (general !== undefined) return bad("has two general values", "write one value for every device, and one per device class that differs");
      general = scalar(first);
      continue;
    }
    if (first === "" || second === "" || more.length > 0) return bad(`entry ${quoted(entry)} is not a value or <class>: <value>`, `write it as a value, or as a device class and its value, e.g. ${classes[0] ?? ""}: ${example(option)}`);
    if (!option.devices) return bad("has one value for every device", `write one value, without a device class: ${takes}`);
    if (first === "all") return bad(`has a value for "all", which is no device class`, "write the value for every device alone, without a class");
    if (!classes.includes(first)) return bad(`has a value for ${quoted(first)}, which is no device class`, `use one of: ${classes.join(", ")}`);
    if (byClass.has(first)) return bad(`has two values for ${first}`, "write each device class once");
    byClass.set(first, scalar(second, first));
  }
  if (general === undefined) return sorted(byClass);
  return byClass.size === 0 ? general : sorted(new Map([["all", general], ...byClass]));
}

/** `text` as a value of `option`'s type, before its range; `undefined` when it is not written as one. */
function scalarOf(option: ViewOption, text: string): OptionScalar | undefined {
  switch (option.type.kind) {
    case "int":
    case "size":
      return WHOLE.test(text) ? Number(text) : undefined;
    case "bool":
      return text === "true" ? true : text === "false" ? false : undefined;
    case "enum":
    case "name":
      return text;
  }
}

/** What `option` takes, for a message: `a whole number from 0 to 8, without a sign or a leading zero`. */
function describe(option: ViewOption): string {
  const { type } = option;
  switch (type.kind) {
    case "int":
      return `a whole number from ${type.min} to ${type.max}, without a sign or a leading zero`;
    case "size":
      return `a whole number from 1 to ${MAX_VIEW_PAGE}, without a sign or a leading zero`;
    case "bool":
      return "true or false";
    case "enum":
      return `one of: ${type.values.join(", ")}`;
    case "name":
      return `a name of at most ${type.max} characters: lowercase letters, digits and _, starting with a letter`;
  }
}

/** A value `option` takes, for a message: from its type, since a default the client decides is `null`. */
function example(option: ViewOption): string {
  const { type } = option;
  switch (type.kind) {
    case "int":
      return String(type.min);
    case "size":
      return "1";
    case "bool":
      return "true";
    case "enum":
      return type.values[0] ?? "";
    case "name":
      return "bar";
  }
}

/** `map` as an object with its keys sorted, as zn-engine writes a map. */
function sorted<T>(map: ReadonlyMap<string, T>): Readonly<Record<string, T>> {
  return Object.fromEntries([...map].sort(([a], [b]) => (a < b ? -1 : 1)));
}

/** A written name for a message: at most {@link MAX_VIEW_OPTION_TEXT} characters of it, marked `...` when there are more. */
function cut(text: string, show: (kept: string) => string = String): string {
  const kept = Array.from(text).slice(0, MAX_VIEW_OPTION_TEXT).join("");
  return `${show(kept)}${kept === text ? "" : "..."}`;
}

/** A written value quoted for a message and cut as a name is, as `zn check` shows one. */
function quoted(text: string): string {
  return cut(text, JSON.stringify);
}
